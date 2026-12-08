//! The child environment: removals, the allowlist, and the variables Pandra sets.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::Path;

use pandra_backend::{EnvPlan, Nested, RunAgent, child_env};
use pandra_fs::EnvVars;
use pandra_protocol::{HarnessKind, RunId};

const KEEP: &[&str] = &["CLAUDE_CODE_USE_BEDROCK"];

fn vars(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        pairs
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    )
}

fn pairs(env: &[(OsString, OsString)]) -> Vec<(&str, &str)> {
    env.iter()
        .map(|(name, value)| {
            (
                name.to_str()
                    .expect("a name that is not UTF-8 reached the child"),
                value.to_str().expect("UTF-8 value"),
            )
        })
        .collect()
}

fn run_id() -> RunId {
    RunId::from_random_bytes([7; 16])
}

fn plan<'a>(
    inherited: &'a EnvVars,
    adapter: Vec<(OsString, OsString)>,
    run: &'a RunId,
    config_file: Option<&'a Path>,
) -> EnvPlan<'a> {
    EnvPlan {
        inherited,
        keep: KEEP,
        remove: &[],
        configured: Vec::new(),
        adapter,
        nested: Nested {
            run,
            parent_run: None,
            agent: None,
            harness: None,
            pandra_bin: Path::new("/bin/pandra"),
            config_file,
            no_config: false,
            guild_profile: None,
        },
        host: &[],
    }
}

#[test]
fn removals_and_allowlist() {
    let inherited = vars(&[
        ("PANDRA_SECRET_X", "canary1"),
        ("CLAUDE_CODE_SIMPLE", "1"),
        ("CLAUDECODE", "1"),
        ("CODEX_HOME", "/x"),
        ("PI_CODING_AGENT_DIR", "/y"),
        ("AGY_CLI_AUTO_COMPACT_OVERRIDE", "1"),
        ("ANTIGRAVITY_CONVERSATION_ID", "c"),
        ("CLAUDE_CODE_USE_BEDROCK", "1"),
        ("PATH", "/usr/bin"),
        ("HOME", "/home/u"),
        ("PANDRA_PARENT_RUN_ID", "old"),
        ("PANDRA_RUN_ID", "old"),
        ("PANDRA_AGENT", "old"),
        ("PANDRA_AGENT_DIGEST", "old"),
        ("PANDRA_MCP_S9", "x"),
        ("PANDRA_QUEST_ID", "q"),
        ("PANDRA_QUEST_OTHER", "q"),
    ]);
    // A name that is not UTF-8 is still matched by its prefix.
    let inherited = EnvVars::from_vars(
        inherited
            .iter()
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
            .chain([(
                OsString::from_vec(b"PANDRA_QUEST_\xff".to_vec()),
                OsString::from("canary"),
            )]),
    );
    let run = run_id();
    let env = child_env(&plan(&inherited, Vec::new(), &run, None));
    let run = run.to_string();
    assert_eq!(
        pairs(&env),
        [
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("HOME", "/home/u"),
            ("PANDRA_BIN", "/bin/pandra"),
            ("PANDRA_RUN_ID", run.as_str()),
            ("PATH", "/usr/bin"),
        ]
    );
}

#[test]
fn adapter_and_nested_win() {
    let inherited = vars(&[
        ("CLAUDE_CONFIG_DIR", "/elsewhere"),
        ("PANDRA_CONFIG_FILE", "/old.toml"),
    ]);
    let run = run_id();
    let parent = RunId::from_random_bytes([8; 16]);
    let adapter = vec![("CLAUDE_CONFIG_DIR".into(), "/home".into())];
    let mut nested = plan(
        &inherited,
        adapter.clone(),
        &run,
        Some(Path::new("/c/config.toml")),
    );
    nested.nested.parent_run = Some(&parent);
    nested.nested.agent = Some(RunAgent {
        identity: "github.com/acme/agents/reviewer",
        digest: "sha256:0123",
    });
    let env = child_env(&nested);
    let (run_text, parent_text) = (run.to_string(), parent.to_string());
    assert_eq!(
        pairs(&env),
        [
            ("CLAUDE_CONFIG_DIR", "/home"),
            ("PANDRA_AGENT", "github.com/acme/agents/reviewer"),
            ("PANDRA_AGENT_DIGEST", "sha256:0123"),
            ("PANDRA_BIN", "/bin/pandra"),
            ("PANDRA_CONFIG_FILE", "/c/config.toml"),
            ("PANDRA_PARENT_RUN_ID", parent_text.as_str()),
            ("PANDRA_RUN_ID", run_text.as_str()),
        ]
    );

    let env = child_env(&plan(&inherited, adapter, &run, None));
    assert!(
        env.iter().all(|(name, _)| name != "PANDRA_CONFIG_FILE"),
        "an unnamed configuration file must not leave an inherited path behind"
    );
}

/// `PANDRA_HARNESS` names the run's harness, and a run without one inherits none.
#[test]
fn the_harness_variable_names_the_run_s_harness() {
    let inherited = vars(&[("PANDRA_HARNESS", "claude-code")]);
    let run = run_id();
    let rows = [
        ("a Pi run", Some(HarnessKind::Pi), Some("pi")),
        (
            "an Antigravity CLI run",
            Some(HarnessKind::Antigravity),
            Some("antigravity"),
        ),
        ("no harness", None, None),
    ];
    for (name, harness, want) in rows {
        let mut plan = plan(&inherited, Vec::new(), &run, None);
        plan.nested.harness = harness;
        let env = child_env(&plan);
        let got = pairs(&env)
            .into_iter()
            .find(|(variable, _)| *variable == "PANDRA_HARNESS")
            .map(|(_, value)| value);
        assert_eq!(got, want, "{name}");
    }
}

/// The host's value of a variable the adapter replaces goes to nested invocations, empty when the
/// host has none; a nested run, whose own copy is the parent's home, passes on what it was given.
#[test]
fn host_values_are_passed_on() {
    let rows = [
        (vec![("CLAUDE_CONFIG_DIR", "/h/c")], "/h/c"),
        (vec![], ""),
        (
            vec![
                ("CLAUDE_CONFIG_DIR", "/data/homes/parent"),
                ("PANDRA_HOST_CLAUDE_CONFIG_DIR", "/h/c"),
            ],
            "/h/c",
        ),
    ];
    for (inherited, want) in rows {
        let inherited = vars(&inherited);
        let run = run_id();
        let mut plan = plan(&inherited, Vec::new(), &run, None);
        plan.host = &["CLAUDE_CONFIG_DIR"];
        let env = child_env(&plan);
        let host: Vec<_> = pairs(&env)
            .into_iter()
            .filter(|(name, _)| name.starts_with("PANDRA_HOST_") || *name == "CLAUDE_CONFIG_DIR")
            .collect();
        assert_eq!(host, [("PANDRA_HOST_CLAUDE_CONFIG_DIR", want)]);
    }
}

#[test]
fn secrets_are_removed_even_when_kept() {
    let inherited = vars(&[("PANDRA_SECRET_TOKEN", "canary-value"), ("PATH", "/bin")]);
    let run = run_id();
    let mut plan = plan(&inherited, Vec::new(), &run, None);
    plan.keep = &["PANDRA_SECRET_TOKEN"];
    let env = child_env(&plan);
    assert!(
        env.iter().all(|(name, _)| name != "PANDRA_SECRET_TOKEN"),
        "an allowlist kept a Pandra secret"
    );
}

#[test]
fn remove_wins_over_keep() {
    let inherited = vars(&[
        ("OP_SERVICE_ACCOUNT_TOKEN", "t"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "o"),
        ("BW_SESSION", "s"),
        ("HOME", "/h"),
    ]);
    let run = run_id();
    let remove = [
        "OP_SERVICE_ACCOUNT_TOKEN".to_owned(),
        "BW_SESSION".to_owned(),
    ];
    let mut plan = plan(
        &inherited,
        vec![("BW_SESSION".into(), "from-the-adapter".into())],
        &run,
        None,
    );
    plan.keep = &["CLAUDE_CODE_OAUTH_TOKEN", "OP_SERVICE_ACCOUNT_TOKEN"];
    plan.remove = &remove;
    let env = child_env(&plan);
    let env = pairs(&env);
    let get = |name: &str| {
        env.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    };
    assert_eq!(
        get("CLAUDE_CODE_OAUTH_TOKEN"),
        Some("o"),
        "kept by the allowlist"
    );
    assert_eq!(get("HOME"), Some("/h"), "an ordinary variable");
    assert_eq!(
        get("OP_SERVICE_ACCOUNT_TOKEN"),
        None,
        "removed although kept"
    );
    assert_eq!(
        get("BW_SESSION"),
        Some("from-the-adapter"),
        "the adapter's variable comes after"
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_values_pass() {
    use std::os::unix::ffi::OsStringExt;

    let raw = OsString::from_vec(vec![0x66, 0xff, 0x6f]);
    let inherited = EnvVars::from_vars([(OsString::from("ODD"), raw.clone())]);
    let run = run_id();
    let env = child_env(&plan(&inherited, Vec::new(), &run, None));
    let odd = env.iter().find(|(name, _)| name == "ODD").map(|(_, v)| v);
    assert_eq!(odd, Some(&raw));
}

/// A row: its name, the inherited variables, the configuration file, `--no-config`, and each
/// configuration variable the child must get, or not.
type ConfigRow<'a> = (
    &'a str,
    &'a [(&'a str, &'a str)],
    Option<&'a Path>,
    bool,
    &'a [(&'a str, Option<&'a str>)],
);

#[test]
fn nested_passes_exactly_one_configuration_variable() {
    let run = run_id();
    let config = Path::new("/c/config.toml");
    let rows: [ConfigRow<'_>; 3] = [
        (
            "a named file replaces an inherited no-config",
            &[("PANDRA_NO_CONFIG", "1"), ("HOME", "/h")],
            Some(config),
            false,
            &[
                ("PANDRA_CONFIG_FILE", Some("/c/config.toml")),
                ("PANDRA_NO_CONFIG", None),
            ],
        ),
        (
            "no config replaces an inherited file",
            &[("PANDRA_CONFIG_FILE", "/old"), ("HOME", "/h")],
            None,
            true,
            &[
                ("PANDRA_NO_CONFIG", Some("1")),
                ("PANDRA_CONFIG_FILE", None),
            ],
        ),
        (
            "neither",
            &[],
            None,
            false,
            &[("PANDRA_NO_CONFIG", None), ("PANDRA_CONFIG_FILE", None)],
        ),
    ];
    for (row, inherited, config_file, no_config, expected) in rows {
        let inherited = vars(inherited);
        let mut plan = plan(&inherited, Vec::new(), &run, config_file);
        plan.nested.no_config = no_config;
        let env = child_env(&plan);
        let env = pairs(&env);
        for (name, value) in expected {
            let found = env
                .iter()
                .find(|(found, _)| found == name)
                .map(|(_, value)| *value);
            assert_eq!(found, *value, "{row}: {name}");
        }
    }
}

/// A run passes the guild profile it applied, and never the one it inherited.
#[test]
fn the_guild_profile_is_the_run_s_own() {
    let run = run_id();
    let inherited = vars(&[("PANDRA_GUILD_PROFILE", "old"), ("HOME", "/h")]);
    for (row, guild_profile, expected) in [
        ("a profile", Some("cross-review"), Some("cross-review")),
        ("none", None, None),
    ] {
        let mut plan = plan(&inherited, Vec::new(), &run, None);
        plan.nested.guild_profile = guild_profile;
        let env = child_env(&plan);
        let found = pairs(&env)
            .into_iter()
            .find(|(name, _)| *name == "PANDRA_GUILD_PROFILE")
            .map(|(_, value)| value);
        assert_eq!(found, expected, "{row}");
    }
}

/// The configured layers replace inherited variables, removed ones included, and the adapter's
/// variables replace theirs.
#[test]
fn configured_sits_between_removals_and_adapter() {
    let inherited = vars(&[("A", "i"), ("B", "i"), ("OP_SESSION", "s")]);
    let remove = ["OP_SESSION".to_owned()];
    let run = run_id();
    let mut plan = plan(&inherited, vec![("B".into(), "a".into())], &run, None);
    plan.remove = &remove;
    plan.configured = vec![
        ("A".into(), "c".into()),
        ("B".into(), "c".into()),
        ("OP_SESSION".into(), "back".into()),
    ];
    let env = child_env(&plan);
    let run_text = run.to_string();
    assert_eq!(
        pairs(&env),
        [
            ("A", "c"),
            ("B", "a"),
            ("OP_SESSION", "back"),
            ("PANDRA_BIN", "/bin/pandra"),
            ("PANDRA_RUN_ID", run_text.as_str()),
        ]
    );
}
