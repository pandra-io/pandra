//! `pandra harness` and `--harness-version` through the binary, with downloads from a fake
//! release bucket (`PANDRA_TEST_HARNESS_RELEASES`, read only by builds with failure points).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use pandra_ops::testing::version_fixture;
use pandra_test_support::{FakeRelease, FakeReleaseServer, Scenario};

use crate::common;
use crate::runs;

use common::{Home, assert_valid, json, printed_step, release_server, text};
use runs::{RunFixture, assert_snapshot};

/// The configuration files of a [`Home`].
impl Home {
    fn config(&self, text: &str) {
        let dir = self.home().join(".config/pandra");
        fs::create_dir_all(&dir).expect("create the configuration directory");
        fs::write(dir.join("config.toml"), text).expect("write the configuration");
    }

    fn read_config(&self) -> String {
        fs::read_to_string(self.home().join(".config/pandra/config.toml")).unwrap_or_default()
    }
}

/// A [`Home`] whose release bucket serves Claude Code 2.1.311 as a version fixture.
fn fixture_home() -> Home {
    Home::with_server(FakeReleaseServer::start(
        "2.1.311",
        vec![FakeRelease::everywhere(
            "2.1.311",
            version_fixture("2.1.311 (Claude Code)\n"),
        )],
    ))
}

/// A program `claude` in `dir` that prints `version (Claude Code)` for `--version`.
fn script(dir: &Path, version: &str) {
    let path = dir.join("claude");
    fs::write(&path, FakeReleaseServer::script_binary(version)).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A hand-made managed harness of `version` under `data`.
fn managed(data: &Path, version: &str) {
    let dir = data.join("harnesses/claude-code").join(version);
    fs::create_dir_all(&dir).expect("create");
    script(&dir, version);
}

/// A version fixture of `version` at `dir/claude`, executable so that a lookup takes it for the
/// program, which `PANDRA_TEST_HARNESS_VERSION_PROBE_FILES` has the probe read instead of run.
fn fixture(dir: &Path, version: &str) {
    let path = dir.join("claude");
    fs::write(
        &path,
        version_fixture(&format!("{version} (Claude Code)\n")),
    )
    .expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A hand-made managed harness of `version` under `data`, as a version fixture.
fn managed_fixture(data: &Path, version: &str) {
    let dir = data.join("harnesses/claude-code").join(version);
    fs::create_dir_all(&dir).expect("create");
    fixture(&dir, version);
}

/// The arguments of a printed step after `pandra`, as a shell reads the line.
fn step_words(line: &str) -> Vec<String> {
    let mut words = shlex::split(line).expect("the step reads as shell words");
    assert_eq!(words.remove(0), "pandra", "{line}");
    words
}

#[test]
fn install_prints_what_runs_use() {
    let h = fixture_home();
    fixture(&h.root.path().join("bin"), "2.1.285");
    // Version fixtures, on PATH and downloaded, read in place of programs a busy machine starts
    // too late.
    let probe_files = &[("PANDRA_TEST_HARNESS_VERSION_PROBE_FILES", "1")];
    let out = h.pandra_with(["harness", "install", "claude-code"], probe_files);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert_eq!(
        stdout,
        "Installed claude-code 2.1.311\n  In use: claude-code 2.1.285 on PATH\n  To use 2.1.311 in every run:\n    pandra harness use claude-code@2.1.311\n"
    );
    assert!(
        h.data()
            .join("harnesses/claude-code/2.1.311/claude")
            .is_file()
    );
    let step = stdout.lines().last().expect("the step");
    let out = h.pandra(step_words(step));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let pinned = "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[harnesses.claude-code]\nversion = \"2.1.311\"\n";
    assert_eq!(h.read_config(), pinned);

    // The step edits the file the command used, quoted where its path has a space.
    let dir = h.root.path().join("my config");
    fs::create_dir(&dir).expect("create");
    let file = dir.join("work.toml");
    fs::write(&file, "").expect("write");
    let file_arg = file.to_str().expect("UTF-8");
    let out = h.pandra_with(
        [
            "--config-file",
            file_arg,
            "harness",
            "install",
            "claude-code",
        ],
        probe_files,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let step = stdout.lines().last().expect("the step");
    assert_eq!(
        step,
        format!("    pandra --config-file '{file_arg}' harness use claude-code@2.1.311")
    );
    let out = h.pandra(step_words(step));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "[harnesses.claude-code]\nversion = \"2.1.311\"\n"
    );
    assert_eq!(h.read_config(), pinned, "the default file is left alone");
}

/// The step that installs while online is the command run online, so it is said once.
#[test]
fn an_offline_install_names_the_online_command_once() {
    let h = Home::new();
    let out = h.pandra(["--offline", "harness", "install", "claude-code@2.1.311"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let error = text(&out.stderr);
    assert_eq!(
        error
            .matches("pandra harness install claude-code@2.1.311")
            .count(),
        1,
        "{error}"
    );
    assert!(error.contains("To install it while online:"), "{error}");
}

/// The offline step of an install for the VM's platform, run as printed, installs that
/// platform's build, with an exact version and with the newest release, whose step names a
/// placeholder.
#[test]
fn offline_steps_for_linux_arm64_install_it() {
    let rows = [
        ("claude-code@2.1.311", "To install it while online:"),
        (
            "claude-code",
            "To install an exact version once it is downloaded elsewhere:",
        ),
    ];
    for (target, intro) in rows {
        let h = Home::new();
        let out = h.pandra([
            "--offline",
            "harness",
            "install",
            target,
            "--platform",
            "linux-arm64",
        ]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{target}: {}",
            text(&out.stderr)
        );
        let args: Vec<String> = printed_step(&text(&out.stderr), intro)
            .into_iter()
            .map(|arg| arg.replace("@VERSION", "@2.1.311"))
            .collect();

        let out = h.pandra(&args);

        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {args:?}: {}",
            text(&out.stderr)
        );
        let harnesses = h.data().join("harnesses/claude-code");
        assert!(
            harnesses.join("2.1.311-linux-arm64/claude").is_file(),
            "{target}: {args:?}"
        );
        assert!(
            !harnesses.join("2.1.311").exists(),
            "{target}: not the host's build"
        );
    }
}

/// With `PANDRA_OFFLINE` the one step leaves the offline mode, since the command would be refused
/// again otherwise.
#[test]
fn an_offline_install_from_the_environment_leaves_offline_mode_in_its_one_step() {
    let h = Home::new();
    let out = h.pandra_with(
        ["harness", "install", "claude-code@2.1.311"],
        &[("PANDRA_OFFLINE", "1")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let error = text(&out.stderr);
    assert!(
        error.ends_with(
            "To install it while online:\n    env PANDRA_OFFLINE=0 pandra harness install claude-code@2.1.311\n"
        ),
        "{error}"
    );
}

#[test]
fn install_names_another_missing_pin_with_both_fixes() {
    let h = Home::new();
    h.config("[harnesses.claude-code]\nversion = \"2.1.299\"\n");
    let out = h.pandra(["harness", "install", "claude-code@2.1.311"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert_eq!(
        stderr,
        "warning: ~/.config/pandra/config.toml:2 pins claude-code 2.1.299, which is not installed; the next run downloads it\n  To install it:\n    pandra harness install claude-code@2.1.299\n  To stop pinning it:\n    pandra harness unuse claude-code\n"
    );
    let out = h.pandra(step_words(stderr.lines().last().expect("the step")));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(h.read_config(), "");
}

#[test]
fn use_and_unuse_print_what_they_changed() {
    let h = Home::new();
    let out = h.pandra(["harness", "use", "claude-code@2.1.311"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    // Not installed: the pin is written, and the warning gives the install command on its own line.
    assert_eq!(
        text(&out.stderr),
        "warning: claude-code 2.1.311 is not installed; the next run downloads it\n  To install it now:\n    pandra harness install claude-code@2.1.311\n"
    );
    assert_eq!(
        h.read_config(),
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[harnesses.claude-code]\nversion = \"2.1.311\"\n"
    );
    let out = h.pandra(["harness", "unuse", "claude-code"]);
    assert_eq!(
        (out.status.code(), text(&out.stdout)),
        (
            Some(0),
            "Removed the pin of claude-code (2.1.311)\n".to_owned()
        )
    );

    // `--path` is made absolute against the current directory.
    let out = h.pandra(["harness", "use", "claude-code", "--path", "bin/claude"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    // The binary resolves the current directory, so a temporary directory under a link (macOS
    // `/var`) is compared resolved.
    let program = fs::canonicalize(h.root.path())
        .expect("resolve the temporary directory")
        .join("project/bin/claude");
    assert_eq!(
        h.read_config(),
        format!(
            "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[harnesses.claude-code]\npath = \"{}\"\n",
            program.display()
        )
    );
    let out = h.pandra(["harness", "unuse", "claude-code"]);
    assert_eq!(
        (out.status.code(), text(&out.stdout)),
        (
            Some(0),
            format!("Removed the pin of claude-code ({})\n", program.display())
        )
    );
    let out = h.pandra(["harness", "unuse", "claude-code"]);
    assert_eq!(
        (out.status.code(), text(&out.stdout)),
        (Some(0), "claude-code has no pin\n".to_owned())
    );
}

#[test]
fn use_and_unuse_print_their_documents() {
    let h = Home::new();
    let out = h.pandra(["harness", "use", "claude-code@2.1.311", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("harness-use.schema.json", &document);
    assert_eq!(
        (
            document["pin"]["version"].as_str(),
            document["pin"].get("path"),
            document["warnings"][0]["code"].as_str(),
            document.get("removed"),
        ),
        (
            Some("2.1.311"),
            Some(&serde_json::Value::Null),
            Some("harness_version_not_installed"),
            None
        )
    );

    let out = h.pandra(["harness", "unuse", "claude-code", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("harness-unuse.schema.json", &document);
    assert_eq!(
        (
            document["removed"]["version"].as_str(),
            &document["warnings"],
            document.get("pin"),
        ),
        (Some("2.1.311"), &serde_json::json!([]), None)
    );

    let out = h.pandra(["harness", "unuse", "claude-code", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(json(&out).get("removed"), Some(&serde_json::Value::Null));
}

#[test]
fn ls_prints_the_table() {
    let h = Home::new();
    managed_fixture(&h.data(), "2.1.311");
    // An installation for the VM backend's guest, listed after the host's of its version.
    let linux = h.data().join("harnesses/claude-code/2.1.311-linux-arm64");
    fs::create_dir_all(&linux).expect("create");
    fixture(&linux, "2.1.311");
    fixture(&h.root.path().join("bin"), "2.1.285");
    h.config("[harnesses.claude-code]\nversion = \"2.1.311\"\n");
    // Version fixtures, read in place of programs a busy machine starts too late.
    let probe_files = &[("PANDRA_TEST_HARNESS_VERSION_PROBE_FILES", "1")];
    let out = h.pandra_with(["harness", "list"], probe_files);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_snapshot("harness-ls.txt", &text(&out.stdout));

    let out = h.pandra_with(["harness", "list", "--json"], probe_files);
    let document = json(&out);
    assert_valid("harness-list.schema.json", &document);
    assert_eq!(document["harnesses"].as_array().map(Vec::len), Some(3));
    assert_eq!(
        document["harnesses"][0]["platform"],
        serde_json::Value::Null
    );
    assert_eq!(document["harnesses"][1]["platform"], "linux-arm64");

    // Quiet, each line is what `harness remove` takes.
    let out = h.pandra_with(["-q", "harness", "list"], probe_files);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "claude-code@2.1.311\nclaude-code@2.1.311 --platform linux-arm64\nclaude-code@2.1.285\n"
    );

    // A pinned file that runs refuse gets the step that removes the pin, on the file used.
    let pinned = h.root.path().join("pinned");
    fs::create_dir(&pinned).expect("create");
    fixture(&pinned, "2.1.100");
    let file = h.root.path().join("other.toml");
    let path = pinned.join("claude");
    fs::write(
        &file,
        format!("[harnesses.claude-code]\npath = \"{}\"\n", path.display()),
    )
    .expect("write");
    let out = h.pandra_with(
        [
            "--config-file",
            file.to_str().expect("UTF-8"),
            "harness",
            "list",
        ],
        probe_files,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let footer = format!(
        "claude-code 2.1.100 at {} is not supported: replace the file, or remove the pin:\n  pandra --config-file {} harness unuse claude-code\n",
        path.display(),
        file.display()
    );
    assert!(stdout.ends_with(&footer), "{stdout}");
    let out = h.pandra(step_words(stdout.lines().last().expect("the step")));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(fs::read_to_string(&file).expect("read"), "");
}

#[test]
fn rm_warns_on_stderr() {
    let h = Home::new();
    managed(&h.data(), "2.1.311");
    h.config("[harnesses.claude-code]\nversion = \"2.1.311\"\n");
    let out = h.pandra(["harness", "remove", "claude-code@2.1.311"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Removed claude-code 2.1.311\n");
    let stderr = text(&out.stderr);
    assert_eq!(
        stderr,
        "warning: ~/.config/pandra/config.toml:2 still pins claude-code 2.1.311; the next run downloads it again\n  To stop pinning it:\n    pandra harness unuse claude-code\n"
    );
    let out = h.pandra(step_words(stderr.lines().last().expect("the step")));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(h.read_config(), "");
}

/// The step of a `path` that is not an executable file sets another path, and the run then starts.
#[test]
fn a_missing_path_step_sets_another_path() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let config = fixture
        .sandbox
        .root
        .path()
        .join("config/pandra/config.toml");
    fs::create_dir_all(config.parent().expect("a parent")).expect("create");
    fs::write(
        &config,
        "[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n",
    )
    .expect("write");
    let run = ["run", ".", "--prompt", "hi", "--no-interactive"];
    let out = fixture.pandra(run);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    let step = stderr
        .lines()
        .find(|line| line.contains("--path PATH"))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(step, "    pandra harness use claude-code --path PATH");
    let program = fixture.harness.path_dir().join("claude");
    let program = program.to_str().expect("UTF-8");
    let words: Vec<String> = step_words(step)
        .into_iter()
        .map(|word| {
            if word == "PATH" {
                program.to_owned()
            } else {
                word
            }
        })
        .collect();
    let out = fixture.pandra(&words);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        fs::read_to_string(&config).expect("read"),
        format!("[harnesses.claude-code]\npath = \"{program}\"\n")
    );
    let out = fixture.pandra(run);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// `--yes` answers the install question of the harness `--harness` selects; with none selected, it
/// does not choose one.
#[test]
fn run_with_yes_installs() {
    let h = Home::new();
    let out = h.pandra(["init"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = h.pandra([
        "run",
        ".",
        "--harness",
        "claude-code",
        "--prompt",
        "hi",
        "--yes",
        "--json",
    ]);
    assert!(
        h.data()
            .join("harnesses/claude-code/2.1.311/claude")
            .is_file(),
        "{}",
        text(&out.stderr)
    );
    // The fake release's binary only answers `--version`, so the run fails at its start.
    let stdout = text(&out.stdout);
    assert!(!stdout.contains("preflight_failed"), "{stdout}");
}

/// Plans of a run and a resume with `--harness-version 2.1.311` over a pin of 2.1.317.
#[test]
fn harness_version_flag_selects_the_installation() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    // A regression that downloads asks the fake bucket, never the vendor's.
    let server = release_server();
    let ca = server.ca_file();
    let base = server.base_url();
    let env = [
        ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
        ("PANDRA_TEST_HARNESS_RELEASES", base.as_str()),
    ];
    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();
    fs::remove_file(fixture.harness.path_dir().join("claude")).expect("take claude off PATH");
    let root = fixture.sandbox.root.path();
    let data = root.join("data/pandra");
    managed(&data, "2.1.311");
    managed(&data, "2.1.317");
    let config_dir = root.join("config/pandra");
    fs::create_dir_all(&config_dir).expect("create");
    fs::write(
        config_dir.join("config.toml"),
        "[harnesses.claude-code]\nversion = \"2.1.317\"\n",
    )
    .expect("write the configuration");

    let flag = ["--harness-version", "2.1.311", "--dry-run"];
    let plans: [Vec<&str>; 2] = [
        ["run", ".", "--prompt", "hi"]
            .into_iter()
            .chain(flag)
            .collect(),
        ["resume", session.as_str(), "--prompt", "again"]
            .into_iter()
            .chain(flag)
            .collect(),
    ];
    for args in plans {
        let mut json_args = args.clone();
        json_args.push("--json");
        let out = fixture.pandra_with(&json_args, &env);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        let harness = &json(&out)["plan"]["harness"];
        assert_eq!(
            (
                harness["version"].as_str(),
                harness["installation"]["version"].as_str(),
                harness["origin"]["kind"].as_str(),
                harness["origin"]["key"].as_str(),
                harness["origin"]["file"].as_str(),
            ),
            (
                Some("2.1.311"),
                Some("2.1.311"),
                Some("flag"),
                Some("--harness-version"),
                None
            ),
            "{args:?}"
        );

        let out = fixture.pandra_with(&args, &env);
        let shown = text(&out.stdout);
        let row = shown
            .lines()
            .find(|line| line.starts_with("Harness"))
            .unwrap_or_else(|| panic!("{args:?}: {shown}"));
        assert!(
            row.contains("2.1.311")
                && row.contains("--harness-version")
                && !row.contains("2.1.317"),
            "{args:?}: {row}"
        );
    }
    assert_eq!(server.requests(), Vec::<String>::new());
}

#[test]
fn usage_errors() {
    let h = Home::new();
    let rows: [(&[&str], &str); 14] = [
        (
            &["harness", "install", "claude-code@2.1"],
            "`harness install` needs an exact version, such as claude-code@2.1.317",
        ),
        (
            &["harness", "install", "claude-code@2.1.311-beta.1"],
            "`harness install` takes a release version such as claude-code@2.1.317, not a pre-release or build",
        ),
        (
            &["harness", "use", "claude-code@2.1"],
            "`harness use` needs an exact version, such as claude-code@2.1.317",
        ),
        (
            &["run", ".", "--prompt", "hi", "--harness-version", "2.1"],
            "--harness-version needs an exact version, such as 2.1.317",
        ),
        (
            &[
                "run",
                ".",
                "--prompt",
                "hi",
                "--harness-version",
                "2.1.311-beta.1",
            ],
            "--harness-version takes a release version such as 2.1.317, not a pre-release or build",
        ),
        (
            &["harness", "remove", "claude-code"],
            "`harness remove` needs NAME@VERSION",
        ),
        (
            &["harness", "install", "opencode"],
            "claude-code, codex, pi, antigravity",
        ),
        (
            &["harness", "use", "claude-code@2.1", "--path", "bin/claude"],
            "`harness use` takes NAME@VERSION, or NAME with --path",
        ),
        (
            &["harness", "use", "claude-code"],
            "`harness use` takes NAME@VERSION, or NAME with --path",
        ),
        (
            &["harness", "unuse", "claude-code@2.1.311"],
            "`harness unuse` takes NAME, such as claude-code",
        ),
        (
            &["harness", "unuse", "claude-code@2.1"],
            "`harness unuse` takes NAME, such as claude-code",
        ),
        (
            &["harness", "unuse", "opencode"],
            "claude-code, codex, pi, antigravity",
        ),
        (
            &[
                "harness",
                "install",
                "claude-code@2.1.327",
                "--platform",
                "windows",
            ],
            "invalid value 'windows' for '--platform <PLATFORM>': the only platform is linux-arm64",
        ),
        (
            &["harness", "install", "--platform", "linux-arm64"],
            "required",
        ),
    ];
    for (args, message) in rows {
        let out = h.pandra(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert!(
            text(&out.stderr).contains(message),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(h.read_config(), "", "nothing written");
    assert_eq!(h.server.requests(), Vec::<String>::new());
}

/// A sign-in of the fake `claude` that plays `steps`.
fn sign_in(steps: Vec<pandra_test_support::Step>) -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps,
    }
}

/// The fake's starts other than its `--version` probe, each as its arguments after the program.
fn sign_ins(fixture: &RunFixture) -> Vec<Vec<String>> {
    fixture
        .harness
        .invocations()
        .into_iter()
        .map(|invocation| invocation.argv[1..].to_vec())
        .filter(|args| args != &["--version"])
        .collect()
}

#[test]
fn login_has_no_json_output() {
    let fixture = RunFixture::new(&sign_in(vec![pandra_test_support::Step::Exit(0)]));

    let out = fixture.pandra(["--json", "harness", "login", "claude-code"]);

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(
        json(&out)["error"]["code"],
        "usage_error",
        "{}",
        text(&out.stdout)
    );
    assert_eq!(fixture.harness.invocations().len(), 0);
}

#[test]
fn login_prints_its_preamble_and_exits_as_the_harness_did() {
    let fixture = RunFixture::new(&sign_in(vec![pandra_test_support::Step::Exit(3)]));

    let out = fixture.pandra(["harness", "login", "claude-code", "--", "--sso"]);

    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    let program = fixture.harness.path_dir().join("claude");
    assert_eq!(
        text(&out.stderr),
        format!(
            "Signing in with claude-code 2.1.285 on PATH\n  {} auth login --sso\n",
            program.display()
        )
    );
    assert_eq!(sign_ins(&fixture), [["auth", "login", "--sso"]]);
}

#[test]
fn standard_input_reaches_the_harness() {
    let fixture = RunFixture::new(&sign_in(vec![
        pandra_test_support::Step::expect(serde_json::json!({ "key": "verify" })),
        pandra_test_support::Step::Exit(0),
    ]));
    let rows = [
        ("the line it expects", "{\"key\":\"verify\"}\n", 0),
        ("another line", "{\"key\":\"other\"}\n", 97),
    ];
    for (row, line, code) in rows {
        let mut child = fixture
            .command(["harness", "login", "claude-code", "--", "--with-api-key"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start pandra");
        {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().expect("its standard input");
            stdin.write_all(line.as_bytes()).expect("write the key");
        }
        let out = child.wait_with_output().expect("wait for pandra");

        assert_eq!(
            out.status.code(),
            Some(code),
            "{row}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn ctrl_c_reaches_the_harness_and_pandra_waits_for_it() {
    use rustix::process::{Pid, Signal};
    use std::os::unix::process::CommandExt as _;

    let fixture = RunFixture::new(&sign_in(vec![
        pandra_test_support::Step::WriteFile {
            path: "signing-in".to_owned(),
            contents: String::new(),
        },
        pandra_test_support::Step::WaitSignal,
        pandra_test_support::Step::Exit(1),
    ]));
    let marker = fixture.project.join("signing-in");
    // Pandra leads its own group, which a terminal's Ctrl-C reaches whole.
    let child = fixture
        .command(["harness", "login", "claude-code"])
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start pandra");
    let deadline = std::time::Instant::now() + runs::PATIENCE;
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the sign-in never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let group = Pid::from_raw(i32::try_from(child.id()).expect("a pid")).expect("a pid");
    rustix::process::kill_process_group(group, Signal::INT).expect("send the signal");
    let out = child.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let tmp = fixture.sandbox.root.path().join("data/pandra/tmp");
    let left: Vec<String> = fs::read_dir(&tmp)
        .map_or_default(|entries| {
            entries
                .map(|entry| {
                    entry
                        .expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        })
        .into_iter()
        .filter(|name| name.starts_with("harness-login-"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
}

#[test]
fn the_printed_sign_in_step_signs_in() {
    let fixture = RunFixture::new(&Scenario::logged_out());
    let file = fixture.sandbox.root.path().join("config.toml");
    fs::write(&file, "").expect("write the configuration");
    let file = file.to_str().expect("a UTF-8 temporary directory");

    let refused = fixture.pandra(["--config-file", file, "run", ".", "--prompt", "x", "--json"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let error = runs::stream(&refused.stdout)
        .into_iter()
        .find(|event| event["type"] == "error")
        .unwrap_or_else(|| panic!("no error: {}", text(&refused.stdout)));
    let step = error["remediation"][0]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("no step: {error}"));
    fixture.play(&sign_in(vec![pandra_test_support::Step::Exit(0)]));
    let out = fixture.pandra(step_words(step));

    assert_eq!(out.status.code(), Some(0), "{step}: {}", text(&out.stderr));
    assert_eq!(
        sign_ins(&fixture).last().map(Vec::as_slice),
        Some(["auth".to_owned(), "login".to_owned()].as_slice())
    );
}

/// Runs `pandra` with `args` in the project of `fixture` on a new terminal without colors, typing
/// each step's keys once the terminal shows its text; its exit code and what the terminal showed.
fn on_terminal(
    fixture: &RunFixture,
    args: &[&str],
    steps: &[(&str, &str)],
) -> (Option<i32>, String) {
    let bin = fixture.harness.path_dir();
    let path = bin.to_str().expect("a UTF-8 temporary directory");
    let (code, terminal, _) = crate::config_terminal::on_terminal(
        &fixture.sandbox,
        &fixture.project,
        (args, &[("PATH", path), ("NO_COLOR", "1")]),
        steps,
    );
    (code, terminal)
}

/// The end of the line that asks how to sign in, once the question is drawn whole.
const LOGIN_HINT: &str = "q cancels)";

#[test]
fn on_a_terminal_login_asks_how_and_signs_in_the_way_chosen() {
    let fixture = RunFixture::new(&sign_in(vec![pandra_test_support::Step::Exit(0)]));

    // The arrow down, then enter: the second way.
    let (code, terminal) = on_terminal(
        &fixture,
        &["harness", "login", "claude-code"],
        &[(LOGIN_HINT, "\u{1b}[B\r")],
    );

    assert_eq!(code, Some(0), "{terminal}");
    for shown in [
        "? How do you sign in to claude-code? (arrows move, enter chooses, q cancels)",
        "Claude subscription",
        "Anthropic Console account (API usage billing)",
    ] {
        assert!(terminal.contains(shown), "{shown}: {terminal:?}");
    }
    assert_eq!(sign_ins(&fixture), [["auth", "login", "--console"]]);
}

#[test]
fn escape_at_the_login_question_cancels() {
    let fixture = RunFixture::new(&sign_in(vec![pandra_test_support::Step::Exit(0)]));

    let (code, terminal) = on_terminal(
        &fixture,
        &["harness", "login", "claude-code"],
        &[(LOGIN_HINT, "\u{1b}")],
    );

    assert_eq!(code, Some(130), "{terminal}");
    assert!(
        terminal.contains("error: cancelled; nothing was started"),
        "{terminal:?}"
    );
}

/// A run never offers to sign in: on a terminal that could answer, it ends without a key typed,
/// where a question would wait until the test's deadline.
#[test]
fn on_a_terminal_a_headless_run_without_a_login_fails_without_asking() {
    let fixture = RunFixture::new(&Scenario::logged_out());

    let (code, terminal) = on_terminal(&fixture, &["run", ".", "--headless", "--prompt", "x"], &[]);

    assert_eq!(code, Some(1), "{terminal}");
    assert!(
        terminal.contains("error: the harness has no login to use"),
        "{terminal:?}"
    );
}
