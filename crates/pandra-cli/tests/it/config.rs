//! Black-box tests of the `config` commands: their grammar, human lines, JSON, and exit codes.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::process::{Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::common;

use common::{Sandbox, assert_valid, json, printed_step, text};
use pandra_test_support::{FakeTool, ToolAnswer, ToolScenario};

use crate::runs;

#[test]
fn config_commands_end_to_end() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(dir, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        out
    };

    let out = pandra(&["config", "secret", "set", "k", "--env", "K"]);
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("registered secret k, read from K\n"),
        "{stderr}"
    );
    assert!(stderr.contains("warning"), "{stderr}");

    // `--secret` names only the credential's secret; any other variable has its own command.
    let out = sandbox.pandra(
        dir,
        [
            "config",
            "target",
            "set",
            "w",
            "--harness",
            "claude-code",
            "--secret",
            "env.ANTHROPIC_API_KEY=k",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "error: --secret names the credential's secret, which goes with --login\n  \
         To set the target's other keys (1 of 2):\n    \
         pandra config target set w --harness claude-code\n  \
         To set ANTHROPIC_API_KEY to the secret (2 of 2):\n    \
         pandra config set --target w env.ANTHROPIC_API_KEY --secret k\n"
    );
    // The two steps, as printed.
    let out = pandra(&["config", "target", "set", "w", "--harness", "claude-code"]);
    assert_eq!(text(&out.stderr), "target w created\n");
    let out = pandra(&[
        "config",
        "set",
        "--target",
        "w",
        "env.ANTHROPIC_API_KEY",
        "--secret",
        "k",
    ]);
    assert_eq!(
        text(&out.stderr),
        "set targets.w.env.ANTHROPIC_API_KEY = { secret = \"k\" }\n"
    );
    let out = pandra(&["config", "target", "use", "w"]);
    assert_eq!(text(&out.stderr), "defaults.target = \"w\"\n");
    let out = pandra(&["config", "set", "--target", "w", "env.GW", "g"]);
    assert_eq!(text(&out.stderr), "set targets.w.env.GW = \"g\"\n");

    let out = pandra(&["config", "show"]);
    runs::assert_snapshot("config-show.txt", &text(&out.stdout));
    let out = pandra(&["config", "show", "--json"]);
    let document = json(&out);
    assert_valid("config-show.schema.json", &document);

    // A part still used is not removed, and each reference is named with its line.
    let out = sandbox.pandra(dir, ["config", "target", "remove", "w"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: target \"w\" is still used, so it was not removed\n  config.toml:4: \"defaults.target\" names target \"w\"\n  \
         To remove it and every key that names it:\n    \
         pandra config target remove w --force\n"
    );
    let refusal = text(&out.stderr);

    let out = pandra(&["config", "unset", "nested.max-depth"]);
    assert_eq!(text(&out.stderr), "nested.max-depth unchanged\n");

    let out = pandra(&[
        "config",
        "target",
        "set",
        "work",
        "--harness",
        "claude-code",
        "--login",
        "api-key",
        "--secret",
        "k",
    ]);
    assert_eq!(
        text(&out.stderr),
        "wrote env.ANTHROPIC_API_KEY = { secret = \"k\" } to targets.work (anthropic api-key)\n"
    );

    let out = sandbox.pandra(dir, ["config", "target", "set", "w", "--secret", "x"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("--secret needs --login; claude-code has: "),
        "{}",
        text(&out.stderr)
    );

    // The refusal's step, as printed, removes the target.
    let step = printed_step(&refusal, "To remove it and every key that names it:");
    let out = sandbox.pandra(dir, &step, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// The refusal of a part in use on a file other than the default gives its step on that file, and
/// the step, run as printed, changes that file only.
#[test]
fn a_refusal_on_another_file_gives_its_step_on_that_file() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let default = dir.join("config/pandra/config.toml");
    fs::create_dir_all(default.parent().expect("a directory")).expect("mkdir");
    fs::write(&default, "[targets.w]\nharness = \"claude-code\"\n")
        .expect("write the default file");
    let before = fs::read_to_string(&default).expect("read the default file");
    let other = dir.join("other config.toml");
    fs::write(
        &other,
        "[targets.w]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"w\"\n",
    )
    .expect("write the other file");
    let other_arg = other.to_str().expect("UTF-8");
    let out = sandbox.pandra(
        dir,
        [
            "--config-file",
            other_arg,
            "config",
            "target",
            "remove",
            "w",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let step = printed_step(
        &text(&out.stderr),
        "To remove it and every key that names it:",
    );
    assert_eq!(
        step,
        [
            "--config-file",
            other_arg,
            "config",
            "target",
            "remove",
            "w",
            "--force"
        ]
    );
    let out = sandbox.pandra(dir, &step, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(fs::read_to_string(&other).expect("read the other file"), "");
    assert_eq!(
        fs::read_to_string(&default).expect("read the default file"),
        before
    );
}

/// A token's key set without the token's table is refused without a line past the end of the
/// file, and its step, run as printed once its placeholder is filled in, creates the table; so do
/// the steps of `config add` on a token's table itself.
#[test]
fn a_tokens_key_alone_gives_a_step_that_creates_the_table() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");
    fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
    fs::write(&file, "[secrets.gh]\nenv = \"GH_TOKEN\"\n").expect("write the file");
    let create = "To create the token's table with every required key:";
    // Runs `args`, which fail with exit 1 or 2, and then the step after `intro`, with its
    // placeholder, when it has one, replaced by a value.
    let run_step = |args: &[&str], (code, intro): (i32, &str), filled: Option<(&str, &str)>| {
        let out = sandbox.pandra(dir, args, &[]);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let stderr = text(&out.stderr);
        let step: Vec<String> = printed_step(&stderr, intro)
            .into_iter()
            .map(|word| match filled {
                Some((placeholder, value)) => word.replace(placeholder, value),
                None => word,
            })
            .collect();
        let out = sandbox.pandra(dir, &step, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{step:?}: {}",
            text(&out.stderr)
        );
        stderr
    };

    let stderr = run_step(
        &["config", "set", "vm.tokens.github.secret", "gh"],
        (1, create),
        Some(("HOST", "github.com")),
    );
    assert_eq!(
        stderr,
        "error: \"vm.tokens.github.hosts\" is required\n  To create the token's table with every required key:\n    pandra config set vm.tokens.github '{ secret = \"gh\", hosts = [\"HOST\"] }'\n"
    );
    run_step(
        &["config", "add", "vm.tokens.github", "api.github.com"],
        (2, "To add the token's hosts:"),
        None,
    );
    run_step(
        &["config", "add", "vm.tokens.other", "a.test"],
        (2, create),
        Some(("SECRET", "gh")),
    );
    assert_eq!(
        fs::read_to_string(&file).expect("read the file"),
        "[secrets.gh]\nenv = \"GH_TOKEN\"\n\n[vm]\ntokens.github = { secret = \"gh\", hosts = [\"github.com\", \"api.github.com\"] }\ntokens.other = { secret = \"gh\", hosts = [\"a.test\"] }\n"
    );
}

#[test]
fn remove_force_lists_the_keys_it_removes() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(dir, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        out
    };
    pandra(&["config", "secret", "set", "k", "--env", "K"]);
    pandra(&["config", "target", "set", "w", "--harness", "claude-code"]);
    pandra(&["config", "target", "use", "w"]);
    pandra(&[
        "config",
        "target",
        "set",
        "work",
        "--harness",
        "claude-code",
        "--login",
        "api-key",
        "--secret",
        "k",
    ]);

    // --force removes a part in use with each key that names it, and lists the keys as
    // `config unset` writes them, the quotes around an agent's identity kept.
    let project = dir.join("project");
    fs::create_dir_all(&project).expect("mkdir");
    let project_arg = project.to_str().expect("UTF-8");
    let agent = fs::canonicalize(&project).expect("canonicalize");
    let agent = agent.to_str().expect("UTF-8");
    pandra(&["config", "target", "use", "w", "--agent", project_arg]);
    let out = pandra(&["config", "target", "remove", "w", "-f"]);
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        format!("removed target w\nunset defaults.target\nunset agents.\"{agent}\".target\n")
    );
    pandra(&["config", "target", "set", "w2", "--harness", "claude-code"]);
    pandra(&["config", "target", "use", "w2"]);
    let document = json(&pandra(&[
        "config", "target", "remove", "w2", "--force", "--json",
    ]));
    assert_valid("target-remove.schema.json", &document);
    assert_eq!(document["unset"], serde_json::json!(["defaults.target"]));

    let out = pandra(&["config", "secret", "remove", "k", "-f"]);
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "removed secret k\nunset targets.work.env.ANTHROPIC_API_KEY\n"
    );
    pandra(&["config", "secret", "set", "k2", "--env", "K2"]);
    pandra(&[
        "config",
        "target",
        "set",
        "w4",
        "--harness",
        "claude-code",
        "--login",
        "api-key",
        "--secret",
        "k2",
    ]);
    let document = json(&pandra(&[
        "config", "secret", "remove", "k2", "--force", "--json",
    ]));
    assert_valid("secret-remove.schema.json", &document);
    assert_eq!(
        document["unset"],
        serde_json::json!(["targets.w4.env.ANTHROPIC_API_KEY"])
    );

    let file = dir.join("config/pandra/config.toml");
    let assign = |name: &str, server: &str| {
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .expect("open the configuration");
        write!(
            config,
            "\n[mcp.{name}]\n\n[agents.\"{agent}\".mcp]\n{server} = \"{name}\"\n"
        )
        .expect("append");
    };
    assign("m", "s");
    let out = pandra(&["config", "mcp", "remove", "m", "-f"]);
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        format!("removed MCP configuration m\nunset agents.\"{agent}\".mcp.s\n")
    );
    assign("m2", "s2");
    let document = json(&pandra(&[
        "config", "mcp", "remove", "m2", "--force", "--json",
    ]));
    assert_valid("mcp-remove.schema.json", &document);
    assert_eq!(
        document["unset"],
        serde_json::json!([format!("agents.\"{agent}\".mcp.s2")])
    );
}

#[test]
fn quiet_lists_print_names() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.root.path().join("config/pandra")).expect("mkdir");
    fs::write(
        sandbox.root.path().join("config/pandra/config.toml"),
        include_str!("../../../pandra-config/tests/example.toml"),
    )
    .expect("write the configuration");
    let rows: [(&[&str], &str); 3] = [
        (
            &["config", "secret", "list"],
            "claude-work-token\nslack-token\n",
        ),
        (&["config", "target", "list"], "claude\nclaude-work\n"),
        (&["config", "mcp", "list"], "corp-slack\nslack-work\n"),
    ];
    for (args, names) in rows {
        let out = sandbox.pandra(
            sandbox.root.path(),
            std::iter::once("-q").chain(args.iter().copied()),
            &[],
        );

        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stdout), names, "{args:?}");
    }
}

#[test]
fn secret_options_go_with_their_source() {
    let rows: [(&str, &[&str], &str); 5] = [
        ("--account", &["--account", "work"], "--1password"),
        (
            "--json-key",
            &["--json-key", "token"],
            "--aws-secrets-manager",
        ),
        (
            "--region",
            &["--region", "eu-west-1"],
            "--aws-secrets-manager",
        ),
        ("--profile", &["--profile", "dev"], "--aws-secrets-manager"),
        ("--replace", &["--replace"], "--keychain"),
    ];
    for (row, option, source) in rows {
        let sandbox = Sandbox::new();
        let mut args = vec!["config", "secret", "set", "s", "--env", "FOO"];
        args.extend_from_slice(option);

        let out = sandbox.pandra(sandbox.root.path(), args, &[]);

        assert_eq!(out.status.code(), Some(2), "{row}: {}", text(&out.stderr));
        assert!(
            text(&out.stderr).contains(&format!("{row} goes with {source}")),
            "{row}: {}",
            text(&out.stderr)
        );
        assert!(
            !sandbox
                .root
                .path()
                .join("config/pandra/config.toml")
                .exists(),
            "{row}: nothing is written"
        );
    }
}

/// Runs `config secret set s` with `source` and `extra` on `stdin`, and fails instead of hanging
/// when the command waits for standard input that never ends.
fn secret_set_on(sandbox: &Sandbox, source: [&str; 2], extra: &[&str], stdin: Stdio) -> Output {
    let mut args = vec!["config", "secret", "set", "s"];
    args.extend(source);
    args.extend_from_slice(extra);
    let mut child = sandbox
        .command(sandbox.root.path(), args, &[])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().expect("poll pandra").is_none() {
        if Instant::now() > deadline {
            child.kill().expect("stop pandra");
            panic!("pandra still waits for standard input");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().expect("wait")
}

#[test]
fn secret_set_refuses_a_value_on_stdin_for_a_store_pandra_does_not_write() {
    let sandbox = Sandbox::new();
    let token = sandbox.root.path().join("token.txt");
    fs::write(&token, "v").expect("write the value");
    // A producer that keeps the pipe open after the value: what it already holds is refused.
    let (held, mut producer) = io::pipe().expect("pipe");
    producer.write_all(b"v").expect("write the value");
    let rows = [
        ("a pipe that holds a value", Stdio::from(held)),
        ("a file", Stdio::from(File::open(&token).expect("open"))),
    ];
    for (row, stdin) in rows {
        let out = secret_set_on(&sandbox, ["--env", "FOO"], &["--json"], stdin);
        assert_eq!(out.status.code(), Some(1), "{row}: {}", text(&out.stderr));
        assert_eq!(
            json(&out)["error"]["code"],
            "secret_store_read_only",
            "{row}"
        );
    }
    drop(producer);
    // The message is not repeated as an issue, and a step without a command is its description.
    let out = secret_set_on(
        &sandbox,
        ["--1password", "op://a/b/c"],
        &[],
        Stdio::from(File::open(&token).expect("open")),
    );
    assert_eq!(
        text(&out.stderr),
        "error: Pandra does not write to 1Password\n  save the token in 1Password first, then run this command without input\n"
    );
}

#[test]
fn secret_set_does_not_wait_for_an_open_stdin_that_holds_nothing() {
    let sandbox = Sandbox::new();
    // As an agent's shell, `ssh`, or CI leave it: open, and nothing ever written.
    let (empty, _open) = io::pipe().expect("pipe");
    let out = secret_set_on(
        &sandbox,
        ["--env", "FOO"],
        &["--no-interactive"],
        Stdio::from(empty),
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).starts_with("registered secret s, read from FOO\n"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn global_no_config_flags() {
    let sandbox = Sandbox::new();
    let out = sandbox.pandra(
        sandbox.root.path(),
        ["--no-config", "--config-file", "x.toml", "ps"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("--no-config cannot be combined with --config-file"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_bad_login_method_is_named_escaped() {
    let sandbox = Sandbox::new();
    let out = sandbox.pandra(
        sandbox.root.path(),
        ["config", "target", "set", "w", "--login", "\u{1b}[31m"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    let stderr = text(&out.stderr);
    assert!(stderr.contains(r"'\u{1b}[31m'"), "{stderr}");
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
}

#[test]
fn secret_file_under_home_is_written_absolute() {
    let sandbox = Sandbox::new();
    let home = sandbox.root.path().join("home");
    std::fs::create_dir_all(&home).expect("mkdir");
    std::fs::write(home.join("key"), "dummy").expect("write");
    // The working directory is not the home directory, so a literal `~/key` would be missed.
    let out = sandbox.pandra(
        sandbox.root.path(),
        ["config", "secret", "set", "f", "--file", "~/key"],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        !text(&out.stderr).contains("warning"),
        "{}",
        text(&out.stderr)
    );
    let file = std::fs::read_to_string(sandbox.root.path().join("config/pandra/config.toml"))
        .expect("the file");
    assert!(
        file.contains(&format!("file = \"{}\"", home.join("key").display())),
        "{file}"
    );
}

#[test]
fn target_list_marks_the_default_and_names_what_the_harness_chooses() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.root.path().join("config/pandra")).expect("mkdir");
    fs::write(
        sandbox.root.path().join("config/pandra/config.toml"),
        "[defaults]\ntarget = \"cc\"\n\n\
         [targets.cc]\nharness = \"claude-code\"\n\n\
         [targets.codex]\nharness = \"codex\"\nmodel = \"gpt-5.5\"\neffort = \"high\"\n\n\
         [targets.gw]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"gh-token\" }\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n\n\
         [targets.pi]\nharness = \"pi\"\n\n\
         [targets.pi-openai]\nharness = \"pi\"\nprovider = \"openai\"\nmodel = \"gpt-5.5\"\n\n\
         [targets.pi-router]\nharness = \"pi\"\nmodel = \"openai/gpt-5.5\"\nenv.OPENROUTER_API_KEY = { secret = \"router-key\" }\n\n\
         [secrets.gh-token]\nenv = \"GW\"\n\n\
         [secrets.router-key]\nenv = \"ROUTER\"\n",
    )
    .expect("write the configuration");

    let out = sandbox.pandra(sandbox.root.path(), ["config", "target", "list"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "TARGET     HARNESS      PROVIDER    MODEL           EFFORT     CREDENTIAL          USED BY\n\
         cc *       claude-code  anthropic   (harness)       (harness)  -                   default\n\
         codex      codex        openai      gpt-5.5         high       -                   -\n\
         gw         claude-code  anthropic   (harness)       (harness)  gateway gh-token    -\n\
         pi         pi           (harness)   (harness)       (harness)  -                   -\n\
         pi-openai  pi           openai      gpt-5.5         (harness)  -                   -\n\
         pi-router  pi           openrouter  openai/gpt-5.5  (harness)  api-key router-key  -\n"
    );

    let out = sandbox.pandra(
        sandbox.root.path(),
        ["config", "target", "list", "--json"],
        &[],
    );
    let document = json(&out);
    assert_valid("target-list.schema.json", &document);
    let targets = document["targets"].as_array().expect("targets");
    let fields: Vec<_> = targets
        .iter()
        .map(|target| {
            (
                target["name"].clone(),
                target["default"].clone(),
                target["provider"].clone(),
                target["model"].clone(),
                target["effort"].clone(),
            )
        })
        .collect();
    let null = serde_json::Value::Null;
    assert_eq!(
        fields,
        [
            (
                "cc".into(),
                true.into(),
                null.clone(),
                null.clone(),
                null.clone()
            ),
            (
                "codex".into(),
                false.into(),
                null.clone(),
                "gpt-5.5".into(),
                "high".into()
            ),
            (
                "gw".into(),
                false.into(),
                null.clone(),
                null.clone(),
                null.clone()
            ),
            (
                "pi".into(),
                false.into(),
                null.clone(),
                null.clone(),
                null.clone()
            ),
            (
                "pi-openai".into(),
                false.into(),
                "openai".into(),
                "gpt-5.5".into(),
                null.clone()
            ),
            (
                "pi-router".into(),
                false.into(),
                null.clone(),
                "openai/gpt-5.5".into(),
                null
            ),
        ]
    );
}

#[test]
fn secret_remove_says_what_became_of_the_keychain_value() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let security = FakeTool::install(
        dir,
        "security",
        &ToolScenario::new([
            ToolAnswer::ok(
                &["delete-generic-password", "-s", "pandra", "-a", "gone"],
                "",
            ),
            ToolAnswer::ok(
                &["delete-generic-password", "-s", "pandra", "-a", "shared"],
                "",
            ),
            ToolAnswer::fail(&["delete-generic-password"], "security: denied\n", 51),
        ]),
    );
    let program = security.path.to_string_lossy().into_owned();
    let config = dir.join("config/pandra/config.toml");
    fs::create_dir_all(config.parent().expect("a directory")).expect("mkdir");
    let item = |name: &str, account: &str| {
        format!(
            "[secrets.{name}]\nkeychain = {{ service = \"pandra\", account = \"{account}\" }}\n\n"
        )
    };
    fs::write(
        &config,
        [
            item("gone", "gone"),
            item("x", "shared"),
            item("y", "shared"),
            item("broken", "broken"),
            item("broken2", "broken2"),
            "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"gone\" }\n".to_owned(),
        ]
        .concat(),
    )
    .expect("write the configuration");
    let remove = |args: &[&str]| {
        let mut all = vec!["config", "secret", "remove"];
        all.extend_from_slice(args);
        let out = sandbox.pandra(dir, &all, &[("PANDRA_TEST_KEYCHAIN_PROGRAM", &program)]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        out
    };

    let rows: [(&[&str], &str); 3] = [
        (
            &["x"],
            "removed secret x (its value in the OS keychain stays for secret y)\n",
        ),
        (
            &["gone", "--force"],
            "removed secret gone and its value in the OS keychain\nunset targets.work.env.ANTHROPIC_API_KEY\n",
        ),
        (
            &["y"],
            "removed secret y and its value in the OS keychain\n",
        ),
    ];
    for (args, expected) in rows {
        assert_eq!(text(&remove(args).stderr), expected, "{args:?}");
    }

    // A deletion that fails follows the first line as a warning, and is one of the JSON
    // document's warnings, which gains no field.
    let stderr = text(&remove(&["broken2"]).stderr);
    assert!(
        stderr.starts_with("removed secret broken2\nwarning: "),
        "{stderr}"
    );
    let document = json(&remove(&["broken", "--json"]));
    assert_valid("secret-remove.schema.json", &document);
    assert_eq!(
        document
            .as_object()
            .expect("an object")
            .keys()
            .collect::<Vec<_>>(),
        ["removed", "schema_version", "unset", "warnings"]
    );
    assert_eq!(document["warnings"][0]["code"], "secret_unreadable");
}

#[test]
fn secret_commands_print_what_they_did() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let token = dir.join("token");
    std::fs::write(&token, "dummy-file-value\n").expect("write");
    let missing = dir.join("nope");
    let config = dir.join("config/pandra/config.toml");
    let stderr_of = |args: &[&str]| {
        let out = sandbox.pandra(dir, args, &[]);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stderr)
    };
    let token_arg = token.to_string_lossy();
    let missing_arg = missing.to_string_lossy();

    assert_eq!(
        stderr_of(&[
            "config",
            "secret",
            "set",
            "greeter-file",
            "--file",
            &token_arg
        ]),
        "registered secret greeter-file\n"
    );
    assert_eq!(
        stderr_of(&[
            "config",
            "secret",
            "set",
            "later-file",
            "--file",
            &missing_arg
        ]),
        format!(
            "registered secret later-file\nwarning: {} does not exist here; the secret can be read where it does\n",
            missing.display()
        )
    );
    assert_eq!(
        stderr_of(&[
            "config",
            "secret",
            "set",
            "greeter-cmd",
            "--command",
            "printf abc"
        ]),
        "ran `printf abc` (3 characters); registered secret greeter-cmd\n"
    );
    assert_eq!(
        stderr_of(&["config", "secret", "set", "one", "--command", "printf a"]),
        "ran `printf a` (1 character); registered secret one\n"
    );
    stderr_of(&["config", "secret", "remove", "one"]);
    assert_eq!(
        stderr_of(&["config", "secret", "set", "ci-token", "--env", "CI_TOKEN"]),
        "registered secret ci-token, read from CI_TOKEN\n\
         warning: CI_TOKEN is not set here; the secret can be read where it is\n"
    );
    assert_eq!(
        stderr_of(&["config", "secret", "remove", "greeter-file"]),
        "removed secret greeter-file\n"
    );
    stderr_of(&["config", "secret", "remove", "later-file"]);

    // Sorted by name, not in the order they were registered, with the override's variable set
    // for one of them.
    let out = sandbox.pandra(
        dir,
        ["config", "secret", "list"],
        &[("PANDRA_SECRET_GREETER_CMD", "x")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "SECRET       STORE    REFERENCE   OVERRIDE  USED BY\n\
         ci-token     env      CI_TOKEN    -         -\n\
         greeter-cmd  command  printf abc  set       -\n"
    );

    // A name that breaks the rule and a value on the command line are usage errors that write
    // nothing.
    let before = std::fs::read_to_string(&config).expect("the file");
    let rows: [(&str, &[&str], &str); 2] = [
        (
            "a bad name",
            &["config", "secret", "set", "Bad_Name", "--env", "X"],
            "error: invalid value 'Bad_Name' for '<NAME>': a secret name is 1 to 64 characters of a-z, 0-9, and -, starting with a letter or digit",
        ),
        (
            "a value argument",
            &["config", "secret", "set", "s", "v", "--env", "X"],
            "error: unexpected argument 'v' found",
        ),
    ];
    for (case, args, first_line) in rows {
        let out = sandbox.pandra(dir, args, &[]);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{case}: {stderr}");
        assert_eq!(stderr.lines().next(), Some(first_line), "{case}");
    }
    assert_eq!(std::fs::read_to_string(&config).expect("the file"), before);
}

#[test]
fn a_failing_command_secret_shows_its_stderr_under_the_error() {
    let sandbox = Sandbox::new();
    let out = sandbox.pandra(
        sandbox.root.path(),
        [
            "config",
            "secret",
            "set",
            "bad-cmd",
            "--command",
            "echo 'gh: no oauth token for github.com' >&2; exit 1",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stderr),
        "error: `echo 'gh: no oauth token for github.com' >&2; exit 1` failed (exit 1), so secret \"bad-cmd\" could not be read\n  \
         gh: no oauth token for github.com\n"
    );
}

#[test]
fn list_tables_show_used_by() {
    let write = |sandbox: &Sandbox, text: &str| {
        fs::create_dir_all(sandbox.root.path().join("config/pandra")).expect("mkdir");
        fs::write(sandbox.root.path().join("config/pandra/config.toml"), text)
            .expect("write the configuration");
    };
    let secrets = Sandbox::new();
    write(
        &secrets,
        "[secrets.tok]\nenv = \"TOK\"\n\n[secrets.free]\nenv = \"FREE\"\n\n\
         [targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n\
         [mcp.slack]\ninputs.a = { secret = \"tok\" }\ninputs.b = { secret = \"tok\" }\n\n\
         [agents.\"ghcr.io/acme/n\"]\nenv.X = { secret = \"tok\" }\n",
    );
    let out = secrets.pandra(secrets.root.path(), ["config", "secret", "list"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "SECRET  STORE  REFERENCE  OVERRIDE  USED BY\n\
         free    env    FREE       -         -\n\
         tok     env    TOK        -         mcp slack, target work, agent ghcr.io/acme/n\n"
    );

    let targets = Sandbox::new();
    write(
        &targets,
        "[defaults]\ntarget = \"a\"\n\n[targets.a]\nharness = \"claude-code\"\n\n\
         [targets.b]\nharness = \"claude-code\"\n\n[agents.z]\ntarget = \"b\"\n\n\
         [agents.x]\ntarget = \"a\"\n\n[agents.y]\ntarget = \"b\"\n",
    );
    let out = targets.pandra(targets.root.path(), ["config", "target", "list"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "TARGET  HARNESS      PROVIDER   MODEL      EFFORT     CREDENTIAL  USED BY\n\
         a *     claude-code  anthropic  (harness)  (harness)  -           default, x\n\
         b       claude-code  anthropic  (harness)  (harness)  -           y, z\n"
    );

    // Only the listings carry it: a target's summary in another document does not.
    let out = targets.pandra(
        targets.root.path(),
        ["config", "target", "set", "a", "--model", "m", "--json"],
        &[],
    );
    let document = json(&out);
    assert_eq!(document["target"].get("used_by"), None, "{document}");
}

#[test]
fn secret_check_prints_one_line_without_the_value() {
    const CANARY: &str = "chk-cli-0123456789abcdef";
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    fs::create_dir_all(dir.join("config/pandra")).expect("mkdir");
    fs::write(
        dir.join("config/pandra/config.toml"),
        "[secrets.tok]\nenv = \"TOK\"\n",
    )
    .expect("write the configuration");

    let out = sandbox.pandra(
        dir,
        ["config", "secret", "check", "tok"],
        &[("TOK", CANARY)],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "secret tok resolves (env TOK)\n");
    assert!(!text(&out.stdout).contains(CANARY) && !text(&out.stderr).contains(CANARY));

    let out = sandbox.pandra(
        dir,
        ["config", "secret", "check", "tok", "--json"],
        &[("TOK", CANARY)],
    );
    let document = json(&out);
    assert_valid("config-secret-check.schema.json", &document);
    let keys: Vec<&str> = document
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["resolves", "schema_version", "secret"]);
    assert!(!text(&out.stdout).contains(CANARY) && !text(&out.stderr).contains(CANARY));
}
