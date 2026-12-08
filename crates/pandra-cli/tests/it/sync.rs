//! `pandra sync` through the binary: one case per form, the usage error, and the `sync` document,
//! with downloads from a fake release bucket (`PANDRA_TEST_HARNESS_RELEASES`, read only by builds
//! with failure points).

use std::fs;

use pandra_test_support::{FakeOciRegistry, LayerEntry, PlainServer, tar_layer};

use crate::common::{Home, assert_valid, json, printed_step, text};

/// A [`Home`] whose project `pandra init` made.
fn home() -> Home {
    let home = Home::new();
    let out = home.pandra(["init"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    home
}

#[test]
fn a_project_sync_prints_what_it_prepared() {
    let h = home();

    let out = h.pandra(["sync", "--harness", "claude-code"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{stdout}");
    assert_eq!(
        lines[..3],
        [
            "Installed claude-code 2.1.311",
            "Prepared project 0.1.0",
            "  Harness:  claude-code 2.1.311"
        ],
        "{stdout}"
    );
    assert!(is_digest_row(lines[3], "  Digest:   "), "{stdout}");
    assert!(
        h.data()
            .join("harnesses/claude-code/2.1.311/claude")
            .is_file()
    );
}

#[test]
fn a_stored_reference_prints_the_document() {
    let h = home();
    let out = h.pandra(["build", "--name", "r"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = h.pandra(["sync", "r", "--harness", "claude-code", "--json"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("sync.schema.json", &document);
    assert_eq!(
        (
            document["project"].is_null(),
            document["reference"]
                .as_str()
                .is_some_and(|reference| reference.starts_with("r@sha256:")),
            document["harness"]["installed"].as_bool(),
            document["environment"]["environment_id"].is_string(),
        ),
        (true, true, Some(true), true),
        "{document}"
    );

    let out = h.pandra(["sync", "r", "--harness", "claude-code"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{stdout}");
    assert_eq!(
        lines[..2],
        [
            "Prepared project 0.1.0",
            "  Harness:    claude-code 2.1.311"
        ],
        "{stdout}"
    );
    assert!(
        lines[2]
            .strip_prefix("  Reference:  r@")
            .is_some_and(|digest| is_digest_row(digest, "")),
        "{stdout}"
    );
    assert!(is_digest_row(lines[3], "  Digest:     "), "{stdout}");
}

/// Whether `line` is `label` followed by a whole `sha256:` digest.
fn is_digest_row(line: &str, label: &str) -> bool {
    line.strip_prefix(label)
        .and_then(|rest| rest.strip_prefix("sha256:"))
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

#[test]
fn no_install_project_prepares_nothing() {
    let h = home();

    let out = h.pandra(["sync", "--no-install-project", "--harness", "claude-code"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Installed claude-code 2.1.311\n");
    assert!(!h.data().join("environments").exists());
}

#[test]
fn ref_with_no_install_project_is_a_usage_error() {
    let h = home();

    let out = h.pandra(["sync", "r", "--no-install-project"]);

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn offline_from_the_environment_is_left_in_every_step() {
    let h = home();

    let out = h.pandra_with(
        ["sync", "--harness", "claude-code"],
        &[("PANDRA_OFFLINE", "1")],
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("    env PANDRA_OFFLINE=0 pandra harness install claude-code\n")
            && !stderr.contains("pandra sync"),
        "{stderr}"
    );

    // A run's install step downloads too, and `--offline` is not inherited; running it again
    // unchanged is no step.
    let out = h.pandra_with(
        ["run", ".", "--harness", "claude-code", "--prompt", "Hi"],
        &[("PANDRA_OFFLINE", "1")],
    );
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("    env PANDRA_OFFLINE=0 pandra harness install claude-code\n")
            && !stderr.contains("\n    pandra run . "),
        "{stderr}"
    );
    let out = h.pandra([
        "run",
        ".",
        "--harness",
        "claude-code",
        "--prompt",
        "Hi",
        "--offline",
    ]);
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("\n    pandra harness install claude-code\n"),
        "{stderr}"
    );
}

#[test]
fn a_failing_sync_prints_its_warnings_on_stderr() {
    let h = home();
    let definition = h.root.path().join("project/pandra.toml");
    let mut text_of = fs::read_to_string(&definition).expect("read the definition");
    text_of.push_str("\n[env.API_TOKEN]\nrequired = true\n");
    fs::write(&definition, text_of).expect("write the definition");

    let out = h.pandra(["--offline", "sync", "--harness", "claude-code"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let warning = stderr
        .find("warning: the agent requires API_TOKEN")
        .expect("the warning");
    let error = stderr.find("error: 1 item is missing").expect("the error");
    assert!(warning < error, "{stderr}");

    let out = h.pandra(["--offline", "sync", "--harness", "claude-code", "--json"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    assert!(
        text(&out.stderr).contains("API_TOKEN"),
        "{}",
        text(&out.stderr)
    );
}

/// The step a sync without a harness prints repeats `--backend`, and works as printed once the
/// harness is chosen.
#[test]
fn a_printed_step_keeps_the_backend() {
    let h = home();

    let out = h.pandra(["sync", "--backend", "host"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let step = stderr
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pandra sync "))
        .unwrap_or_else(|| panic!("a sync step: {stderr}"));
    assert_eq!(step, "pandra sync --harness HARNESS --backend host");
    let args: Vec<&str> = step
        .split(' ')
        .skip(1)
        .map(|word| {
            if word == "HARNESS" {
                "claude-code"
            } else {
                word
            }
        })
        .collect();
    let out = h.pandra(args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// A [`home`] whose configuration names a VM image in a registry of the test's own, local files
/// for the kernel and the guest, and `extra` after them; the registry's server, which the caller
/// keeps alive, and the test guest's directory.
fn vm_home(extra: &str) -> (Home, PlainServer, String) {
    let h = home();
    let registry = FakeOciRegistry::new();
    let server = PlainServer::start(registry.handler());
    let host = server.url("").trim_start_matches("http://").to_owned();
    registry.put_image(
        "acme/dev",
        "1",
        &[tar_layer(&[LayerEntry::file(
            "etc/os-release",
            b"ID=debian\n",
        )])],
        serde_json::json!({"config": {"Labels": {"io.pandra.vm-base": "1"}}}),
    );
    let parts = h.root.path().join("parts");
    fs::create_dir(&parts).expect("the parts' directory");
    fs::write(parts.join("kernel"), "a kernel").expect("write the kernel");
    fs::write(parts.join("guest"), "a guest").expect("write the guest");
    let config = h.home().join(".config/pandra");
    fs::create_dir_all(&config).expect("the configuration directory");
    fs::write(
        config.join("config.toml"),
        format!(
            "[vm]\nimage = \"{host}/acme/dev:1\"\nkernel = \"{}\"\nguest = \"{}\"\n[harnesses.claude-code]\nversion = \"2.1.311\"\n{extra}",
            parts.join("kernel").display(),
            parts.join("guest").display()
        ),
    )
    .expect("write the configuration");
    let guest = h.root.path().join("guest");
    let guest = guest.to_str().expect("UTF-8").to_owned();
    (h, server, guest)
}

/// A VM run's step that downloads what the VM needs leaves the offline mode the variable turned
/// on, and is the plain `sync` under `--offline`; each, run as printed where the run printed it,
/// prepares the run, after which it plans offline.
#[test]
fn vm_sync_step_online() {
    let run = ["run", ".", "--backend", "vm", "--prompt", "Hi"];
    let sync = "pandra sync . --harness claude-code --backend vm";
    let rows: [StepRow; 2] = [
        (
            "PANDRA_OFFLINE",
            &[],
            &[("PANDRA_OFFLINE", "1")],
            format!("env PANDRA_OFFLINE=0 {sync}"),
        ),
        ("--offline", &["--offline"], &[], sync.to_owned()),
    ];
    for (name, flags, offline, expected) in rows {
        let (h, _server, guest) = vm_home("");
        let mut extra = offline.to_vec();
        extra.push(("PANDRA_TEST_GUEST", guest.as_str()));
        let args = [flags, &run[..]].concat();

        let out = h.pandra_with(&args, &extra);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{name}: {stderr}");
        let step = step_after(&stderr, "while online:");
        assert_eq!(step, expected, "{name}");

        let out = in_shell(&h, &step, &extra);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        let dry = [&args[..], &["--dry-run"][..]].concat();
        let out = h.pandra_with(&dry, &extra);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
    }
}

/// A row of [`vm_sync_step_online`]: its name, the flags before `run`, the environment that turns
/// offline mode on, and the step the run prints.
type StepRow = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
    String,
);

/// The command on the line after the one that ends with `intro` in `stderr`, as printed.
fn step_after(stderr: &str, intro: &str) -> String {
    let mut lines = stderr.lines();
    lines
        .find(|line| line.trim_end().ends_with(intro))
        .unwrap_or_else(|| panic!("no {intro:?} in: {stderr}"));
    lines.next().expect("the step's command").trim().to_owned()
}

/// Runs `line` with `sh` in the project, in the environment [`Home::pandra_with`] gives `pandra`
/// with `extra`, where `pandra` and `env` are the only programs on `PATH`.
#[expect(
    clippy::disallowed_methods,
    reason = "the step runs as a user's shell runs it, with Home's environment, which no sandbox builder gives sh"
)]
fn in_shell(h: &Home, line: &str, extra: &[(&str, &str)]) -> std::process::Output {
    let bin = h.root.path().join("bin");
    for (name, program) in [
        (
            "pandra",
            std::path::PathBuf::from(env!("CARGO_BIN_EXE_pandra")),
        ),
        ("env", std::path::PathBuf::from("/usr/bin/env")),
    ] {
        let linked = bin.join(name);
        if !linked.exists() {
            std::os::unix::fs::symlink(program, linked).expect("link the program");
        }
    }
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(line)
        .current_dir(h.root.path().join("project"))
        .env_clear()
        .env("HOME", h.home())
        .env("PATH", &bin)
        .env("SSL_CERT_FILE", h.server.ca_file())
        .env("PANDRA_TEST_HARNESS_RELEASES", h.server.base_url())
        .env("GIT_CEILING_DIRECTORIES", h.root.path())
        .envs(extra.iter().copied())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run sh")
}

/// Where the machine cannot run a VM, `sync --backend vm` fails before it installs anything, and
/// its step prepares for the host.
#[cfg(target_os = "linux")]
#[test]
fn a_vm_sync_this_machine_cannot_run_offers_the_host() {
    let h = home();

    let out = h.pandra(["sync", "--harness", "claude-code", "--backend", "vm"]);

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(!h.data().join("harnesses").exists(), "nothing installed");
    let out = h.pandra(printed_step(&stderr, "on the host:"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// With manual downloads, `sync --backend vm` lists the harness's Linux build with the install
/// that fetches it, and completes once that step ran as printed.
#[test]
fn a_manual_harness_step_completes_the_sync() {
    let (h, _server, guest) = vm_home("[harnesses]\ndownloads = \"manual\"\n");
    let test_guest = ("PANDRA_TEST_GUEST", guest.as_str());
    let sync = ["sync", "--harness", "claude-code", "--backend", "vm"];

    let out = h.pandra_with(sync, &[test_guest]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");

    let out = h.pandra_with(printed_step(&stderr, "for the VM:"), &[test_guest]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = h.pandra_with(sync, &[test_guest]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}
