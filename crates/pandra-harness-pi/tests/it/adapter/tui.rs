//! The TUI launch: Pandra's extension, and the first prompt in a file it reads.

use super::*;

/// The TUI launch of a new conversation with `prompt` and the user's `harness_args`.
fn tui_launch_of(prompt: Option<&str>, harness_args: &[OsString]) -> LaunchDescription {
    let snapshot = env(&[("HOME", "/home/u")]);
    let input = LaunchInput {
        conversation: ConversationStart::New { session: session() },
        interaction: InteractionMode::Tui,
        permission: PermissionMode::Bypass,
        env: &snapshot,
        model: Some("gpt-5"),
        provider: Some("openai"),
        harness_args,
        prompt,
        ..LaunchInput::test()
    };
    match Pi::new().launch(&input).expect("launched") {
        pandra_harness::Launch::Terminal { description, .. } => description,
        pandra_harness::Launch::Driven { .. } | pandra_harness::Launch::Attached { .. } => {
            panic!("a TUI launch takes over the terminal")
        }
    }
}

#[test]
fn tui_launch() {
    // A first prompt: no RPC mode, Pandra's extension, and the prompt in a file it reads.
    let description = tui_launch_of(Some("/skill:x literally"), &["--verbose".into()]);
    assert_eq!(
        description.args,
        vec![
            text("-nc"),
            text("-na"),
            text("-ns"),
            text("-np"),
            text("--session-dir"),
            role(FileRole::Home, "sessions"),
            text("--session"),
            role(FileRole::Home, SESSION_FILE),
            text("--provider"),
            text("openai"),
            text("--model"),
            text("gpt-5"),
            text("--skill"),
            role(FileRole::Generation, "skills"),
            text("--skill"),
            role(FileRole::Generation, "plugins"),
            text("--offline"),
            text("-e"),
            role(FileRole::Run, "pandra-tui.js"),
            text("--verbose"),
        ]
    );
    let files: Vec<(&str, u32)> = description
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.mode))
        .collect();
    assert_eq!(
        files,
        [
            ("mcp.json", 0o600),
            ("pandra-tui.js", 0o600),
            ("prompt.txt", 0o600)
        ]
    );
    let prompt = description
        .files
        .iter()
        .find(|file| file.path == "prompt.txt")
        .expect("the prompt file");
    assert_eq!(prompt.contents, b"/skill:x literally");
    assert!(
        description.env.contains(&(
            "PANDRA_PI_PROMPT_FILE".into(),
            role(FileRole::Run, "prompt.txt")
        )),
        "{:?}",
        description.env
    );

    // Without a prompt: no prompt file, and the variable empty, so an inherited one is not read.
    let description = tui_launch_of(None, &[]);
    assert!(
        description
            .files
            .iter()
            .all(|file| file.path != "prompt.txt"),
        "{:?}",
        description.files
    );
    assert!(
        description
            .env
            .contains(&("PANDRA_PI_PROMPT_FILE".into(), text(""))),
        "{:?}",
        description.env
    );
}

/// A TUI launch with hooks loads Pandra's TUI extension, then its hooks extension.
#[test]
fn a_tui_launch_with_hooks_loads_both_extensions() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let hooks = package_hooks(json!([{"event": "Stop", "path": "hooks/agents/reviewer/stop.sh"}]));
    let input = LaunchInput {
        conversation: ConversationStart::New { session: session() },
        interaction: InteractionMode::Tui,
        permission: PermissionMode::Bypass,
        env: &snapshot,
        hooks: &hooks,
        ..LaunchInput::test()
    };
    let pandra_harness::Launch::Terminal { description, .. } =
        Pi::new().launch(&input).expect("launched")
    else {
        panic!("a TUI launch takes over the terminal");
    };

    let extensions: Vec<&LaunchArg> = description
        .args
        .windows(2)
        .filter(|pair| pair[0] == text("-e"))
        .map(|pair| &pair[1])
        .collect();
    assert_eq!(
        extensions,
        [
            &role(FileRole::Run, "pandra-tui.js"),
            &role(FileRole::Run, "pandra-hooks.js")
        ]
    );
}
