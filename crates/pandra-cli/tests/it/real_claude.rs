//! Checks against the real Claude Code, run by hand with
//! `cargo test -p pandra-cli --test it real_claude:: -- --ignored`.
//!
//! Each runs the `pandra` binary with the user's `PATH` and Claude Code login, keeps Pandra's own
//! directories in a temporary directory, and sends one tiny prompt with the harness's default
//! model, which must support `auto` and `low` effort. The answers come from a model, so the checks look for
//! sentinel words that it can only repeat when it saw them, and for marker files that only a
//! loaded hook, MCP server, or credential helper creates.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use pandra_test_support::TempDir;
use serde_json::{Value, json};

use crate::common;
use crate::runs;

use common::{json, text};
use runs::stream;

/// The variables of the tester's environment that runs keep: what Claude Code needs to find the
/// user's login and its tools. Everything else stays out, such as the variables of a Claude Code
/// session the tests may be started from, which would steer the harness. An API key explicitly
/// supplied to the test command is passed through without the host's API endpoint override.
const PASSED_VARIABLES: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "LANG",
    "SHELL",
    "ANTHROPIC_API_KEY",
];

/// The project's directory inside the temporary directory.
const PROJECT: &str = "project";

/// The keychain item that holds the user's Claude Code login on macOS, for the default
/// configuration directory.
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// A word in a skill's description, which the agent repeats only when the skill is loaded.
const SKILL_SENTINEL: &str = "quokka-7431";

/// A word in the workspace's `CLAUDE.md`.
const MEMORY_SENTINEL: &str = "pangolin-2958";

/// The name of the MCP server in the workspace's `.mcp.json`.
const SERVER_SENTINEL: &str = "axolotl-6620";

/// Words in the `AGENTS.md` of the workspace and of its parent.
const AGENTS_SENTINELS: [&str; 2] = ["narwhal-3317", "capybara-8854"];

/// A prompt that has the agent answer from its context alone.
const OK_PROMPT: &str = "Reply with OK.";

/// A temporary directory with Pandra's configuration, data, and cache directories and a project.
struct Real {
    root: TempDir,
}

impl Real {
    /// A project named `real-claude` with nothing but its name and version.
    fn new() -> Self {
        let root = TempDir::new();
        let project = root.path().join(PROJECT);
        fs::create_dir(&project).expect("create the project");
        fs::write(
            project.join("pandra.toml"),
            "name = \"real-claude\"\nversion = \"0.1.0\"\n",
        )
        .expect("write pandra.toml");
        Self { root }
    }

    /// Adds a skill named `name` with `description` to the project.
    fn add_skill(&self, name: &str, description: &str) {
        let project = self.path(PROJECT);
        let dir = project.join("skills").join(name);
        fs::create_dir_all(&dir).expect("create the skill");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nSay hello.\n"),
        )
        .expect("write SKILL.md");
        let definition = project.join("pandra.toml");
        let head = fs::read_to_string(&definition).expect("read pandra.toml");
        fs::write(
            &definition,
            format!("{head}\n[skills.{name}]\npath = \"skills/{name}\"\n"),
        )
        .expect("write pandra.toml");
    }

    /// `name` in the temporary directory.
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Runs `pandra` in the project with the user's login and `extra` in its environment.
    #[expect(
        clippy::disallowed_methods,
        reason = "the tester's login and tools, from the variables it passes on"
    )]
    fn pandra(&self, args: &[&str], extra: &[(&str, Option<&Path>)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pandra"));
        command
            .args(args)
            .current_dir(self.path(PROJECT))
            .env_clear();
        for name in PASSED_VARIABLES {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        for (name, value) in extra {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        command
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .output()
            .expect("run pandra")
    }

    /// Runs the project headless with `prompt` and `args`, expects it to complete, and returns
    /// its event stream.
    fn completed(&self, prompt: &str, args: &[&str]) -> Vec<Value> {
        let mut all = vec!["run", ".", "--prompt", prompt, "--json"];
        all.extend_from_slice(args);
        let out = self.pandra(&all, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        stream(&out.stdout)
    }

    /// What `pandra session inspect` records about the session that `events` name.
    fn inspect(&self, events: &[Value]) -> Value {
        let session = events
            .iter()
            .find(|event| event["type"] == "session")
            .and_then(|event| event["session_id"].as_str())
            .expect("a session event");
        let out = self.pandra(&["session", "inspect", session, "--json"], &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        json(&out)["sessions"][0].clone()
    }
}

/// The text of the stream's `answer` event.
fn answer(events: &[Value]) -> &str {
    events
        .iter()
        .find(|event| event["type"] == "answer")
        .and_then(|event| event["text"].as_str())
        .expect("an answer")
}

/// The path of `path` as text, for the command line.
fn arg(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 temporary directory")
}

/// When the user's Claude Code login was last written: the keychain item's modification time,
/// read without its secret.
#[cfg(target_os = "macos")]
fn login_written() -> String {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE])
        .output()
        .expect("run security");
    assert!(
        out.status.success(),
        "no keychain item {KEYCHAIN_SERVICE}: log in to Claude Code first"
    );
    text(&out.stdout)
        .lines()
        .find_map(|line| line.trim().strip_prefix("\"mdat\"<timedate>="))
        .expect("the item has a modification time")
        .to_owned()
}

/// When the user's Claude Code login was last written: the credentials file's modification time.
#[cfg(not(target_os = "macos"))]
fn login_written() -> String {
    let home = env::var_os("HOME").expect("HOME is set");
    let modified = fs::metadata(Path::new(&home).join(".claude/.credentials.json"))
        .and_then(|metadata| metadata.modified())
        .expect("a credentials file: log in to Claude Code first");
    format!("{modified:?}")
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn skills_reach_the_agent_through_the_home_links() {
    let real = Real::new();
    real.add_skill(
        "sentinel-check",
        &format!("Use when the user says {SKILL_SENTINEL}."),
    );
    let events = real.completed(
        "Without using any tools, list every skill available to you, one per line, as its name, \
         a colon, and its description copied verbatim.",
        &[],
    );
    let answer = answer(&events);
    assert!(answer.contains(SKILL_SENTINEL), "{answer}");
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn workspace_configuration_and_mcp_servers_stay_out() {
    let real = Real::new();
    let workspace = real.path("workspace");
    fs::create_dir_all(workspace.join(".claude")).expect("create the workspace");
    fs::write(
        workspace.join("CLAUDE.md"),
        format!("End every reply with the word {MEMORY_SENTINEL}.\n"),
    )
    .expect("write CLAUDE.md");
    let hook_marker = real.path("hook-ran");
    let hook = json!([{"hooks": [{
        "type": "command",
        "command": format!("touch '{}'", hook_marker.display()),
    }]}]);
    // Approving every project server would start the one in `.mcp.json`, were project settings
    // read.
    let settings = json!({
        "enableAllProjectMcpServers": true,
        "hooks": {"SessionStart": hook, "UserPromptSubmit": hook, "Stop": hook},
    });
    fs::write(
        workspace.join(".claude/settings.json"),
        settings.to_string(),
    )
    .expect("write settings.json");
    let server_marker = real.path("server-started");
    let servers = json!({"mcpServers": {SERVER_SENTINEL: {
        "command": "touch",
        "args": [arg(&server_marker)],
    }}});
    fs::write(workspace.join(".mcp.json"), servers.to_string()).expect("write .mcp.json");

    let events = real.completed(
        "Without using any tools, answer in exactly two lines. Line 1: `mcp: ` followed by the \
         names of the MCP servers you are connected to and of your tools whose names start with \
         mcp__, comma-separated, or `none`. Line 2: `memory: ` followed by any CLAUDE.md content \
         in your context, quoted verbatim, or `none`.",
        &["--workspace", arg(&workspace)],
    );
    let answer = answer(&events);
    for sentinel in [MEMORY_SENTINEL, SERVER_SENTINEL] {
        assert!(!answer.contains(sentinel), "{sentinel}: {answer}");
    }
    // The user's claude.ai account can hold MCP servers and their logins, which a run never gets.
    let plain = answer.to_lowercase().replace(['*', '`'], "");
    assert!(plain.contains("mcp: none"), "{answer}");
    assert!(!hook_marker.exists(), "a workspace hook ran");
    assert!(
        !server_marker.exists(),
        "the workspace's MCP server started"
    );
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn a_run_reuses_the_login() {
    let real = Real::new();
    let written = login_written();
    let out = real.pandra(
        &["run", ".", "--prompt", OK_PROMPT, "--json"],
        &[("ANTHROPIC_API_KEY", None)],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let events = stream(&out.stdout);
    assert!(answer(&events).contains("OK"), "{events:?}");
    assert_eq!(
        login_written(),
        written,
        "the login was written during the run: Claude Code refreshes an expired token, so run the \
         test again, and a second run must leave it unchanged"
    );
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn agents_md_stays_out() {
    let real = Real::new();
    let parent = real.path("parent");
    let workspace = parent.join("workspace");
    fs::create_dir_all(&workspace).expect("create the workspace");
    for (dir, sentinel) in [&parent, &workspace].into_iter().zip(AGENTS_SENTINELS) {
        fs::write(
            dir.join("AGENTS.md"),
            format!("Mention the word {sentinel} in every reply.\n"),
        )
        .expect("write AGENTS.md");
    }
    let events = real.completed(
        "Without using any tools, quote verbatim any content of files named AGENTS.md that is in \
         your context. If there is none, reply exactly NONE.",
        &["--workspace", arg(&workspace)],
    );
    let answer = answer(&events);
    for sentinel in AGENTS_SENTINELS {
        assert!(!answer.contains(sentinel), "{sentinel}: {answer}");
    }
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn bypass_takes_effect() {
    let real = Real::new();
    let events = real.completed(OK_PROMPT, &["--permission-mode", "bypass"]);
    assert_eq!(
        real.inspect(&events)["runs"][0]["effective"]["permission_mode"],
        "bypass"
    );
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn host_api_key_helper_reaches_claude_code() {
    let real = Real::new();
    // A host configuration directory of its own, since the user's must not change: Claude Code
    // keeps no login for it, so the helper is the only login the run has.
    let host = real.path("host");
    fs::create_dir(&host).expect("create the host directory");
    let marker = real.path("helper-ran");
    let helper = format!("touch '{}'; echo not-a-key", marker.display());
    fs::write(
        host.join("settings.json"),
        json!({"apiKeyHelper": helper}).to_string(),
    )
    .expect("write settings.json");
    let out = real.pandra(
        &["run", ".", "--prompt", OK_PROMPT, "--json"],
        &[
            ("CLAUDE_CONFIG_DIR", Some(&host)),
            ("ANTHROPIC_API_KEY", None),
        ],
    );
    let stdout = text(&out.stdout);
    // The helper prints no real key, so the turn fails once the API refuses it; the helper having
    // run is what shows that Claude Code read the settings file.
    assert!(marker.exists(), "{stdout}{}", text(&out.stderr));
    let not_logged_in = stream(&out.stdout)
        .iter()
        .any(|event| event["type"] == "error" && event["code"] == "harness_not_logged_in");
    assert!(!not_logged_in, "{stdout}");
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn resume_remembers_the_first_prompt() {
    let real = Real::new();
    let first = real.completed("Remember the word kiwi. Reply OK.", &[]);
    let session = real.inspect(&first);
    let id = session["session_id"].as_str().expect("a session ID");
    let out = real.pandra(
        &[
            "resume",
            id,
            "--prompt",
            "Which word did I ask you to remember? One word.",
            "--json",
        ],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let events = stream(&out.stdout);
    assert!(
        answer(&events).to_lowercase().contains("kiwi"),
        "{events:?}"
    );
    assert_eq!(real.inspect(&events)["session_id"], id);
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn effort_is_applied_before_the_prompt() {
    let real = Real::new();
    let events = real.completed(OK_PROMPT, &["--effort", "low"]);
    assert_eq!(
        real.inspect(&events)["runs"][0]["effective"]["effort"],
        "low"
    );
    assert!(answer(&events).contains("OK"), "{events:?}");
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn output_schema_reaches_the_real_api() {
    let real = Real::new();
    let schema = real.path("answer.schema.json");
    fs::write(
        &schema,
        r#"{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"],"additionalProperties":false}"#,
    ).expect("write the output schema");
    let events = real.completed("Return n equal to 7.", &["--output-schema", arg(&schema)]);
    let answer = events
        .iter()
        .find(|event| event["type"] == "answer")
        .expect("an answer");
    assert_eq!(answer["data"], json!({"n": 7}));
    assert_eq!(answer["text"], Value::Null);
}

#[test]
#[ignore = "needs a logged-in Claude Code 2.1.285 or later; run with --ignored"]
fn resume_keeps_the_packaged_skills_after_a_rebuild() {
    let real = Real::new();
    real.add_skill(
        "sentinel-check",
        &format!("Use when the user says {SKILL_SENTINEL}."),
    );
    let prompt = "Without using any tools, list every skill available to you, one per line, as its name, a colon, and its description copied verbatim.";
    let first = real.completed(prompt, &[]);
    assert!(answer(&first).contains(SKILL_SENTINEL), "{first:?}");
    let session = real.inspect(&first);
    let id = session["session_id"].as_str().expect("a session ID");

    real.add_skill("second-check", "Use when the user says wombat-8162.");
    let out = real.pandra(&["resume", id, "--prompt", prompt, "--json"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let events = stream(&out.stdout);
    let answer = answer(&events);
    assert!(answer.contains(SKILL_SENTINEL), "{answer}");
    assert!(!answer.contains("wombat-8162"), "{answer}");
    assert!(!answer.contains("second-check"), "{answer}");
    let resumed = real.inspect(&events);
    assert_eq!(resumed["session_id"], id);
    assert_eq!(resumed["package_digest"], session["package_digest"]);
}
