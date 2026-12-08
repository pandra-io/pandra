//! How a target's credential, harness settings, and harness features reach Claude Code: the host
//! login a credential replaces, the home's settings, and the tools a feature lets through.

use std::collections::BTreeMap;
use std::ffi::OsString;

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, HomeEntry, LaunchArg, LaunchDescription, LaunchInput, Preparation, PrepareInput,
    prepare_skills,
};
use pandra_harness_claude::ClaudeCode;
use pandra_package::{FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::PermissionMode;
use serde_json::{Value, json};

use crate::{launch, new_session};

fn env(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        pairs
            .iter()
            .map(|&(name, value)| (OsString::from(name), OsString::from(value))),
    )
}

fn env_names(launched: &LaunchDescription) -> Vec<String> {
    launched
        .env
        .iter()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect()
}

fn has_arg(launched: &LaunchDescription, arg: &str) -> bool {
    launched
        .args
        .iter()
        .any(|a| matches!(a, LaunchArg::Text(text) if text == arg))
}

#[test]
fn launch_imports_no_login_with_a_credential() {
    let settings = json!({"apiKeyHelper": "/bin/helper", "env": {"ANTHROPIC_MODEL": "m"}});
    let files = ClaudeCode::new().host_files(&env(&[]), std::path::Path::new("/home/u"));
    let host_files = BTreeMap::from([(files[0].id, settings.to_string().into_bytes())]);
    let env = env(&[("HOME", "/home/u")]);

    // Without a credential the host's login comes along, which a credential must stop.
    let host_login = launch(&new_session(PermissionMode::Auto, &env, &host_files));
    assert!(env_names(&host_login).contains(&"ANTHROPIC_MODEL".to_owned()));
    assert!(has_arg(&host_login, "--settings"));

    let api_key = ClaudeCode::new().rules().credential_methods.first();
    let launched = launch(&LaunchInput {
        credential: api_key,
        ..new_session(PermissionMode::Auto, &env, &host_files)
    });
    let names = env_names(&launched);
    assert!(!names.contains(&"ANTHROPIC_MODEL".to_owned()), "{names:?}");
    assert!(
        !names.contains(&"ANTHROPIC_API_KEY".to_owned()),
        "{names:?}"
    );
    assert!(!has_arg(&launched, "--settings"), "{:?}", launched.args);
    assert!(launched.files.is_empty(), "{:?}", launched.files);
}

fn package() -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        manifest,
        FileMode::Regular,
    )
    .expect("insert");
    Package::from_tree(tree).expect("package")
}

fn prepare(settings: &BTreeMap<String, Value>, features: &[String]) -> Preparation {
    let package = package();
    let skills = prepare_skills(&package).expect("skills");
    ClaudeCode::new()
        .prepare(&PrepareInput {
            harness_settings: settings,
            features,
            ..PrepareInput::test(&package, &skills)
        })
        .expect("prepared")
}

fn home_settings(prepared: &Preparation) -> Value {
    let contents = prepared
        .home
        .iter()
        .find_map(|entry| match entry {
            HomeEntry::File { path, contents, .. } if path == "settings.json" => Some(contents),
            _ => None,
        })
        .expect("the home has settings.json");
    serde_json::from_slice(contents).expect("JSON")
}

fn names(features: &[&str]) -> Vec<String> {
    features.iter().map(|&name| name.to_owned()).collect()
}

#[test]
fn prepare_merges_settings_and_features() {
    let settings = BTreeMap::from([
        ("cleanupPeriodDays".to_owned(), json!(7)),
        ("theme".to_owned(), json!("dark")),
    ]);
    let prepared = prepare(&settings, &names(&["other-sessions", "account-skills"]));
    assert_eq!(
        home_settings(&prepared),
        json!({
            "autoMemoryEnabled": false,
            "cleanupPeriodDays": 99999,
            "syncClaudeAiSkills": true,
            "theme": "dark",
        })
    );
    assert_eq!(
        prepared.settings,
        BTreeMap::from([
            (
                "harness_features".to_owned(),
                json!(["account-skills", "other-sessions"])
            ),
            (
                "harness_settings".to_owned(),
                json!({"cleanupPeriodDays": 7, "theme": "dark"})
            ),
        ])
    );

    let other_sessions = prepare(&BTreeMap::new(), &names(&["other-sessions"]));
    assert_eq!(
        home_settings(&other_sessions)["syncClaudeAiSkills"],
        json!(false)
    );
    // A run without settings or features keeps the identity it always had.
    assert!(prepare(&BTreeMap::new(), &[]).settings.is_empty());

    let env = env(&[("HOME", "/home/u")]);
    let host_files = BTreeMap::new();
    let with_feature = launch(&LaunchInput {
        features: &names(&["other-sessions"]),
        ..new_session(PermissionMode::Auto, &env, &host_files)
    });
    assert!(!has_arg(&with_feature, "--disallowedTools"));
    let browser = launch(&LaunchInput {
        features: &names(&["user-browser"]),
        ..new_session(PermissionMode::Auto, &env, &host_files)
    });
    assert!(has_arg(&browser, "--chrome"));
    assert!(
        !browser
            .env
            .iter()
            .any(|(name, _)| name == "CLAUDE_CODE_ENABLE_CFC")
    );
    let without = launch(&new_session(PermissionMode::Auto, &env, &host_files));
    let at = without
        .args
        .iter()
        .position(|a| matches!(a, LaunchArg::Text(text) if text == "--disallowedTools"))
        .expect("--disallowedTools");
    assert_eq!(
        without.args.get(at + 1),
        Some(&LaunchArg::Text("ListAgents,SendMessage".into()))
    );
    assert!(!has_arg(&without, "--chrome"));
    assert!(without.env.contains(&(
        OsString::from("CLAUDE_CODE_ENABLE_CFC"),
        LaunchArg::Text("0".into())
    )));
}
