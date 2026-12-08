//! Pandra's hooks for Codex's terminal interface: one `SessionStart` and one `UserPromptSubmit`
//! command, which run `"$PANDRA_BIN" __tui-hook codex <event>` to report each conversation's start
//! to the run's owner and to ask it before each turn.
//!
//! They reach Codex as one `-c hooks={...}` override, Codex's session-flags layer, so the home's
//! `config.toml`, which headless runs read too, holds no hook. Codex runs a hook only once it is
//! trusted, by the hash of the hook's entry, recorded under the hook's key in `hooks.state`; the
//! override carries both, so Codex asks nothing.
//!
//! Codex lets a turn go on when a hook fails. A hook stops a turn only by exiting 0 with JSON that
//! says so (`continue: false`, or a `UserPromptSubmit` hook's block decision) or, for a
//! `UserPromptSubmit` hook, by exiting 2 with a reason on standard error; Codex takes exit 2 with
//! nothing there, any other exit status (127, a command not found, among them), and a death by a
//! signal for failures (`parse_completed` in Codex's `hooks/src/events/user_prompt_submit.rs` and
//! `session_start.rs`).
//! So the prompt hook runs the Pandra binary under `/bin/sh -c`, which turns any other exit of it
//! into exit 2 with a reason of its own. Codex runs a hook's command in the user's shell, which
//! may be zsh, which writes nothing when a command dies by a signal, or fish, which reads other
//! syntax, so the guard is not left to it. Codex counts a hook it stops at its timeout as a failure
//! too, killing the hook's processes, so the binary gives up on the run's owner 12 seconds after it
//! starts, before the hook's 15, and blocks the turn itself. The `SessionStart` hook keeps its
//! plain command: no exit status but 0 stops a turn there, and the prompt hook blocks the turns of a
//! conversation whose start was never reported.

/// The override: each hook in a group of its own, with a timeout of 15 seconds, and its trusted
/// hash under its key with `enabled = true`, since Codex merges a hook's state field by field
/// with the home's `config.toml`, where the run's settings could otherwise turn it off. A hash covers the whole entry (the event, the matcher, and the handler with
/// its command and timeout: `hook_hash` in Codex's `hooks/src/engine/discovery.rs`), so it is
/// recorded again whenever an entry changes: these are the `currentHash` values that `hooks/list`
/// of `codex app-server` 0.167.2 reported for this override.
pub(crate) const TRUSTED_HOOKS: &str = r#"hooks={ SessionStart = [{ hooks = [{ type = "command", command = '"$PANDRA_BIN" __tui-hook codex session-start', timeout = 15 }] }], UserPromptSubmit = [{ hooks = [{ type = "command", command = "/bin/sh -c '\"$PANDRA_BIN\" __tui-hook codex prompt || { s=$?; [ \"$s\" = 2 ] || echo \"Pandra could not check this conversation (exit status $s)\" >&2; exit 2; }'", timeout = 15 }] }], state = { "/<session-flags>/config.toml:session_start:0:0" = { trusted_hash = "sha256:1d7170229ce638d4e10a12ef6c5a58ac67464c71364278f1749f327c91b973cc", enabled = true }, "/<session-flags>/config.toml:user_prompt_submit:0:0" = { trusted_hash = "sha256:648004446f1979dfa62fd5b791f09eb0d5857a71a57f12387dc2dda4eca1c36f", enabled = true } } }"#;
