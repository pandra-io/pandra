//! The Codex adapter: the versions it reads, the home it prepares, and the launch of the app
//! server.

mod launch;
mod prepare;
mod tui;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, Codec, CodecEvent, CodecIo, ConversationStart, EnvValue, FileRole, HarnessVersion,
    HeaderValue, HomeEntry, HomeUpdate, Instructions, LaunchArg, LaunchDescription, LaunchError,
    LaunchInput, LaunchPlace, LinkTarget, McpLaunchServer, McpLaunchTransport, Preparation,
    PrepareInput, Relay, RemoteKind, RoleRef, prepare_skills,
};
use pandra_harness_codex::CODEX;
use pandra_package::{FileMode, Hook, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{Effort, InstructionsMode, InteractionMode, PermissionMode, SessionId};
use serde_json::{Value, json};

#[test]
fn parses_codex_cli_versions() {
    let rows: &[(&str, &str, Option<&str>)] = &[
        ("release", "codex-cli 0.167.1\n", Some("0.167.1")),
        (
            "pre-release",
            "codex-cli 0.168.0-alpha.2\n",
            Some("0.168.0-alpha.2"),
        ),
        ("bare version", "0.167.1\n", None),
    ];
    for (name, output, expected) in rows {
        let parsed = CODEX.parse_version(output.as_bytes()).ok();
        assert_eq!(
            parsed.as_ref().map(HarnessVersion::as_str),
            *expected,
            "row {name}"
        );
    }
}

#[test]
fn versions_before_0_167_are_refused() {
    let policy = CODEX.version_policy();
    assert!(
        policy.check(&HarnessVersion::new(0, 166, 9)).is_err(),
        "0.166.9"
    );
    assert_eq!(policy.check(&HarnessVersion::new(0, 167, 0)), Ok(()));
}

/// Codex's home directory on the host, where `home` reads its instructions, is `$CODEX_HOME`
/// unless it is empty, as Codex reads it (`utils/home-dir/src/lib.rs`), else `~/.codex`.
#[test]
fn the_host_home_is_codex_home_unless_empty() {
    let rows: &[(&str, Option<&str>, &str)] = &[
        ("unset", None, "/home/u/.codex"),
        ("set", Some("/c"), "/c"),
        ("empty", Some(""), "/home/u/.codex"),
    ];
    for (name, codex_home, expected) in rows {
        let env = EnvVars::from_vars(codex_home.map(|v| ("CODEX_HOME".into(), v.into())));
        let files = CODEX.instruction_files(&env, std::path::Path::new("/home/u"));
        assert_eq!(files.home.dir, PathBuf::from(expected), "row {name}");
    }
}

/// An argument or a variable's value as text, a path as `<role>/path`.
fn text_of(arg: &LaunchArg) -> String {
    match arg {
        LaunchArg::Text(text) => text.to_string_lossy().into_owned(),
        LaunchArg::Path(path) => format!("<{:?}>/{}", path.role, path.path),
        LaunchArg::Prefixed { prefix, path } => format!(
            "{}<{:?}>/{}",
            prefix.to_string_lossy(),
            path.role,
            path.path
        ),
    }
}

/// The launch's arguments, as text.
fn args_of(description: &LaunchDescription) -> Vec<String> {
    description.args.iter().map(text_of).collect()
}

/// The launch's variables, by name, with their text values.
fn env_of(description: &LaunchDescription) -> Vec<(String, String)> {
    description
        .env
        .iter()
        .map(|(name, value)| (name.to_string_lossy().into_owned(), text_of(value)))
        .collect()
}

/// `app-server` and each override after a `-c`.
fn app_server(overrides: &[&str]) -> Vec<String> {
    let mut args = vec!["app-server".to_owned()];
    for value in overrides {
        args.push("-c".to_owned());
        args.push((*value).to_owned());
    }
    args
}

/// The home variable every launch sets.
fn codex_home() -> (String, String) {
    ("CODEX_HOME".to_owned(), "<Home>/".to_owned())
}

const TRUST_W: &str = r#"projects={ "/w" = { trust_level = "untrusted" } }"#;

fn roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/w")]
}

/// The hooks of a package, as its manifest holds them.
fn package_hooks(hooks: Value) -> Vec<Hook> {
    serde_json::from_value(hooks).expect("hooks")
}
