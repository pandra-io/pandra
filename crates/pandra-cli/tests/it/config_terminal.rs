//! Black-box tests of the `config` commands on a terminal, and of the steps they print there.

use std::fs;
use std::io::Write as _;
use std::process::Stdio;

use crate::common;

use common::{Sandbox, text};

use crate::runs;

/// A row of a command on a terminal: its name, the arguments, and the variables.
type TerminalRow<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);

#[test]
fn secret_set_without_a_store_on_a_terminal_that_may_not_ask_lists_the_flags() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let config = dir.join("config/pandra/config.toml");
    // Each row, on a terminal: what keeps the command from asking.
    let rows: [TerminalRow<'_>; 3] = [
        ("--json", &["config", "secret", "set", "tok", "--json"], &[]),
        (
            "--no-interactive",
            &["--no-interactive", "config", "secret", "set", "tok"],
            &[],
        ),
        (
            "PANDRA_NO_INTERACTIVE",
            &["config", "secret", "set", "tok"],
            &[("PANDRA_NO_INTERACTIVE", "1")],
        ),
    ];
    for (row, args, extra) in rows {
        let (code, terminal, stdout) = on_terminal(&sandbox, dir, (args, extra), &[]);
        assert_eq!(code, Some(2), "{row}: {terminal}");
        let shown = format!("{terminal}{stdout}");
        assert!(
            shown.contains("--keychain") && shown.contains("--command"),
            "{row}: {shown}"
        );
        assert!(!config.exists(), "{row}");
    }
}

#[test]
fn secret_set_without_a_store_off_a_terminal_lists_the_flags() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let config = dir.join("config/pandra/config.toml");
    let out = sandbox.pandra(dir, ["config", "secret", "set", "tok"], &[]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    for flag in [
        "--keychain",
        "--aws-secrets-manager",
        "--1password",
        "--bitwarden",
        "--env",
        "--file",
        "--command",
    ] {
        assert!(stderr.contains(flag), "{flag}: {stderr}");
    }
    assert!(!config.exists(), "{}", config.display());
}

/// Runs `pandra` with `args` in `dir`, with `extra` in its environment and a new pseudo-terminal
/// as its standard input and standard error, as a shell on a terminal starts it, and types each
/// step's keys once the terminal shows the step's text after the previous step's. Returns its exit
/// code, what the terminal showed, and its standard output.
pub(crate) fn on_terminal(
    sandbox: &Sandbox,
    dir: &std::path::Path,
    (args, extra): (&[&str], &[(&str, &str)]),
    steps: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    use std::io::Read as _;
    use std::sync::mpsc;
    use std::time::Instant;

    let (emulator, own_end, _) = crate::detach::terminal::open_terminal();
    rustix::termios::tcsetwinsize(
        &own_end,
        rustix::termios::Winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .expect("the terminal's size");
    let mut child = sandbox
        .command(dir, args, extra)
        .stdin(own_end.try_clone().expect("a copy of the terminal"))
        .stderr(own_end)
        .stdout(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let mut stdout = child.stdout.take().expect("the pipe");
    let output = std::thread::spawn(move || {
        let mut text = String::new();
        stdout
            .read_to_string(&mut text)
            .expect("read standard output");
        text
    });
    let mut keys = fs::File::from(emulator.try_clone().expect("a copy of the emulator"));
    let (sender, shown) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut emulator = fs::File::from(emulator);
        let mut buffer = [0; 4096];
        // The read fails once every program has closed the terminal.
        while let Ok(read @ 1..) = emulator.read(&mut buffer) {
            if sender.send(buffer[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + runs::PATIENCE;
    let mut terminal = Vec::new();
    let mut from = 0;
    for (wait, typed) in steps {
        loop {
            let seen = String::from_utf8_lossy(&terminal[from..]);
            if let Some(at) = seen.find(wait) {
                from += at + wait.len();
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(chunk) = shown.recv_timeout(left) else {
                let _ = child.kill();
                panic!(
                    "never shown: {wait}\n{}",
                    String::from_utf8_lossy(&terminal)
                );
            };
            terminal.extend(chunk);
        }
        keys.write_all(typed.as_bytes()).expect("type");
    }
    // Bounded too: a command that asks one more question than the steps answer would wait.
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for pandra") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("pandra did not end\n{}", String::from_utf8_lossy(&terminal));
        }
        if let Ok(chunk) = shown.recv_timeout(std::time::Duration::from_millis(50)) {
            terminal.extend(chunk);
        }
    };
    drop(keys);
    while let Ok(chunk) = shown.recv_timeout(std::time::Duration::from_millis(200)) {
        terminal.extend(chunk);
    }
    drop(shown);
    drop(reader);
    let stdout = output.join().expect("the output's reader");
    (
        status.code(),
        String::from_utf8_lossy(&terminal).into_owned(),
        stdout,
    )
}

#[test]
fn the_undefined_secret_step_runs() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let failed = [
        "config",
        "target",
        "set",
        "work",
        "--harness",
        "claude-code",
        "--login",
        "api-key",
        "--secret",
        "anthropic-work",
    ];
    let out = sandbox.pandra(dir, failed, &[]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let step = stderr.lines().last().expect("a step").trim();
    assert_eq!(step, "pandra config secret set anthropic-work", "{stderr}");

    // The step as printed, on a terminal.
    let args: Vec<&str> = step.split(' ').skip(1).collect();
    let (code, terminal, _) = on_terminal(
        &sandbox,
        dir,
        (&args, &[]),
        &[
            ("How do you want to provide it?", "\r"),
            ("Where is the value?", "\x1b[B\x1b[B\x1b[B\x1b[B\r"),
            ("Environment variable (e.g. ANTHROPIC_API_KEY)", "TOK\r"),
        ],
    );
    assert_eq!(code, Some(0), "{terminal}");

    let out = sandbox.pandra(dir, failed, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn setup_prints_the_steps_of_a_new_target() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("plain");
    let out = sandbox.pandra(&project, ["init"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // Downloads come from the fake bucket, never the vendor's.
    let server = pandra_test_support::FakeReleaseServer::start(
        "2.1.317",
        vec![pandra_test_support::FakeRelease::everywhere(
            "2.1.317",
            pandra_test_support::FakeReleaseServer::script_binary("2.1.317"),
        )],
    );
    let ca = server.ca_file();
    let base = server.base_url();
    let env = [
        ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
        ("PANDRA_TEST_HARNESS_RELEASES", base.as_str()),
    ];

    let (code, terminal, stdout) = on_terminal(
        &sandbox,
        &project,
        (&["config", "setup", "."], &env),
        &[
            ("Which target runs", "\x1b[B\r"),
            ("Which harness does it use?", "\r"),
            ("after the setup?", "n"),
            ("How does it log in?", "\r"),
            ("Model", "\r"),
            ("Effort", "\r"),
            ("Target name", "\r"),
        ],
    );

    assert_eq!(code, Some(0), "{terminal}");
    assert!(
        stdout.ends_with(
            "\nTo use claude-code for every agent:\n  pandra config target use claude-code\n\nTo install it:\n  pandra harness install claude-code\n"
        ),
        "{stdout}"
    );
    // Each step as printed.
    for step in stdout
        .lines()
        .filter_map(|line| line.strip_prefix("  pandra "))
    {
        let args: Vec<&str> = step.split(' ').collect();
        let out = sandbox.pandra(&project, &args, &env);
        assert!(out.status.success(), "{step}: {}", text(&out.stderr));
    }
}

#[test]
fn secret_check_steps_copy_from_the_terminal_output() {
    use std::os::unix::fs::PermissionsExt as _;
    let sandbox = Sandbox::new();
    let root = sandbox.root.path();
    // A configuration directory whose path holds a space, with a script beside the file.
    let config_dir = root.join("my config");
    fs::create_dir_all(&config_dir).expect("mkdir");
    let marker = root.join("ran");
    let script = config_dir.join("fail.sh");
    fs::write(&script, "#!/bin/sh\necho broken >&2\nexit 1\n").expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
    let config = config_dir.join("config.toml");
    fs::write(
        &config,
        format!(
            // Commands after a `;`, which mark each run, so a step that went on after a failed
            // `cd` would mark one more.
            "[secrets.one]\ncommand = \"./fail.sh; echo ran >> \\\"{}\\\"; exit 1\"\n\n\
             [secrets.two]\ncommand = \"./fail.sh\\nexit 1\"\n",
            marker.display()
        ),
    )
    .expect("write the configuration");
    let config = config.to_str().expect("UTF-8");

    let out = sandbox.pandra(
        root,
        ["--config-file", config, "config", "secret", "check", "one"],
        &[],
    );
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let step = stderr.lines().last().expect("a step").trim();
    assert!(step.starts_with("/bin/sh -c "), "{stderr}");
    // As copied from the output, from another directory.
    let status = std::process::Command::new("sh")
        .args(["-c", step])
        .current_dir(sandbox.project("elsewhere"))
        .stderr(Stdio::null())
        .status()
        .expect("run the step");
    assert_eq!(status.code(), Some(1));
    let runs = || {
        fs::read_to_string(&marker)
            .expect("the marker")
            .lines()
            .count()
    };
    assert_eq!(runs(), 2, "the check, then the step");
    // With the directory gone, the step runs no part of the command.
    fs::rename(&config_dir, root.join("moved")).expect("move the directory");
    let status = std::process::Command::new("sh")
        .args(["-c", step])
        .current_dir(root.join("elsewhere"))
        .stderr(Stdio::null())
        .status()
        .expect("run the step");
    assert_ne!(status.code(), Some(0));
    assert_eq!(runs(), 2, "the step ran part of the command");
    fs::rename(root.join("moved"), &config_dir).expect("move the directory back");

    // A command of two lines cannot be copied as one: the step says what to run.
    let out = sandbox.pandra(
        root,
        ["--config-file", config, "config", "secret", "check", "two"],
        &[],
    );
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("  Run the command of [secrets.two] in "),
        "{stderr}"
    );
    assert!(!stderr.contains("/bin/sh"), "{stderr}");
}

#[test]
fn setup_erases_a_source_that_fails_and_asks_again_with_the_reason_under_it() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("plain");
    let out = sandbox.pandra(&project, ["init"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let definition = project.join("pandra.toml");
    let mut definition_text = fs::read_to_string(&definition).expect("read pandra.toml");
    definition_text.push_str(
        "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n\
         [mcp-servers.slack.inputs.token]\nsecret = true\nrequired = true\n",
    );
    fs::write(&definition, definition_text).expect("write pandra.toml");

    let (code, terminal, _) = on_terminal(
        &sandbox,
        &project,
        (&["config", "setup", "."], &[]),
        &[
            ("New values", "\r"),
            ("How do you want to provide it?", "\r"),
            ("Where is the value?", "\x1b[B\x1b[B\x1b[B\r"),
            // A command whose reason has more lines than the terminal's 30 rows.
            ("Command that prints the value", "seq 40 >&2; false\r"),
            // The answer's `✓` line, then the text that erases it before the question is asked again.
            ("\u{2713}", ""),
            ("api-key): seq 40 >&2; false\r", ""),
            ("\r\x1b[1A\x1b[J", ""),
            // The reason, under the field asked again, cut short so that the field stays in view.
            ("api-key): seq 40 >&2; false", ""),
            ("so secret \"plain-slack-token\" could not be read", ""),
            ("\n...\x1b[29A", "\x03"),
        ],
    );

    assert_eq!(code, Some(130), "{terminal}");
}

#[test]
fn a_narrowed_model_list_keeps_the_type_row() {
    use pandra_test_support::{HarnessFixture, Scenario, Step};
    use serde_json::json;

    let sandbox = Sandbox::new();
    let project = sandbox.project("plain");
    let out = sandbox.pandra(&project, ["init"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // A Codex on `PATH` that lists 11 models, so typing narrows the list.
    let bin = sandbox.root.path().join("tools");
    fs::create_dir(&bin).expect("create the tools");
    let models: Vec<serde_json::Value> = (1..=11)
        .map(|n| json!({"id": format!("gpt-{n}"), "model": format!("gpt-{n}"), "description": ""}))
        .collect();
    let _codex = HarnessFixture::install_as(
        &bin,
        "codex",
        &Scenario {
            version: "codex-cli 0.169.0".to_owned(),
            steps: vec![
                Step::expect(json!({"method": "initialize"})),
                Step::Emit(json!({"id": 1, "result": {}})),
                Step::expect(json!({"method": "initialized"})),
                Step::expect(json!({"method": "model/list"})),
                Step::Emit(json!({"id": 2, "result": {"data": models}})),
                Step::WaitEof,
            ],
        },
    );
    let path = format!("{}:/usr/bin:/bin", bin.display());

    let (code, terminal, _) = on_terminal(
        &sandbox,
        &project,
        (&["config", "setup", "."], &[("PATH", &path)]),
        &[
            ("Which target runs", "\x1b[B\r"),
            ("Which harness does it use?", "\x1b[B\r"),
            ("How does it log in?", "\r"),
            // Nothing matches, and the type row stays, which Enter chooses.
            ("+ Type a model name", "zzz"),
            ("zzz", "\r"),
            ("Model name", "\x03"),
        ],
    );

    assert_eq!(code, Some(130), "{terminal}");
}
