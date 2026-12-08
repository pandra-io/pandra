//! A launch with the agent's hooks: Pandra's hooks extension and the file it reads them from.

use super::*;

/// A launch with hooks, in every mode, loads Pandra's hooks extension, which reads the hooks, the
/// run's permission mode, and whether the launch resumes a conversation from `hooks.json`; a
/// launch without hooks gets neither.
#[test]
fn a_launch_with_hooks_loads_the_hooks_extension() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let hooks = package_hooks(json!([
        {"event": "PreToolUse", "matcher": "Bash", "path": "hooks/agents/reviewer/guard.sh",
            "timeout": 30},
        {"event": "Stop", "path": "hooks/agents/reviewer/stop.sh"},
    ]));
    let listed = json!([
        {"event": "PreToolUse", "matcher": "Bash",
            "command": "\"$PI_CODING_AGENT_DIR/pandra-hooks/run/1\"", "timeout": 30},
        {"event": "Stop", "matcher": null,
            "command": "\"$PI_CODING_AGENT_DIR/pandra-hooks/run/2\"", "timeout": 600},
    ]);
    let asset = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/pandra-hooks.js"))
        .expect("the asset");
    let resume = ConversationStart::Resume {
        session: session(),
        native: "2026-11-12T22-30-16-306Z_01a1d1e1".to_owned(),
    };
    let rows = [
        (
            "bypass",
            PermissionMode::Bypass,
            None,
            "bypassPermissions",
            false,
        ),
        (
            "read-only",
            PermissionMode::ReadOnly,
            None,
            "default",
            false,
        ),
        (
            "resume",
            PermissionMode::Bypass,
            Some(resume),
            "bypassPermissions",
            true,
        ),
    ];
    for (name, permission, conversation, mode, resumed) in rows {
        let ask = Ask {
            permission: Some(permission),
            conversation,
            hooks: &hooks,
            ..Ask::default()
        };
        let description = launch(&ask, &snapshot).expect("launched");

        let loaded = description
            .args
            .windows(2)
            .any(|pair| pair == [text("-e"), role(FileRole::Run, "pandra-hooks.js")]);
        assert!(loaded, "{name}: {:?}", description.args);
        let file = |path: &str| {
            description
                .files
                .iter()
                .find(|file| file.path == path)
                .unwrap_or_else(|| panic!("{name}: {path}"))
        };
        assert_eq!(file("pandra-hooks.js").contents, asset, "{name}");
        assert_eq!(file("pandra-hooks.js").mode, 0o600, "{name}");
        let config: Value = serde_json::from_slice(&file("hooks.json").contents).expect("JSON");
        assert_eq!(
            config,
            json!({"permission_mode": mode, "resumed": resumed, "hooks": listed}),
            "{name}"
        );
        assert!(
            description
                .env
                .contains(&("PANDRA_PI_HOOKS".into(), role(FileRole::Run, "hooks.json"))),
            "{name}: {:?}",
            description.env
        );
    }

    let description = launch(&Ask::default(), &snapshot).expect("launched");
    assert!(
        !description.args.contains(&text("-e")),
        "{:?}",
        description.args
    );
    let files: Vec<&str> = description
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(files, ["mcp.json"]);
    assert!(
        !description
            .env
            .iter()
            .any(|(name, _)| name == "PANDRA_PI_HOOKS"),
        "{:?}",
        description.env
    );
}
