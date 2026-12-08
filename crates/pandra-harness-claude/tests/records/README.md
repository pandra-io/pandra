# Claude Code records

Claude Code's own records of conversations (`projects/<project>/<uuid>.jsonl` in its configuration directory), which `tests/it/record.rs` reads line by line through the adapter's record reader. Each directory holds the records of one Claude Code version.

## 2.1.330

`agent-voice.jsonl` was recorded on 2026-11-21 with Claude Code 2.1.330, the real binary signed in to a real account and its `sonnet` model, as the parent of a Pandra run: `pandra run . --headless --target sonnet` in a scratch workspace, prompted to start a detached child with `pandra run . --detach --target sonnet` and to reply with the child's answer once told that the child ended. The child answered `ORCHID` after 20 seconds, and Pandra sent its outcome to the parent with `isSynthetic` set, between turns.

| File | What it shows |
|---|---|
| `agent-voice.jsonl` | The message sent with `isSynthetic`, recorded as a `user` line with `isMeta: true`, `promptSource: "system"`, `turnOrigin: "host_synthetic"`, and `origin.kind: "unclassified"`, whose text starts with the line `[MESSAGE FROM NON-USER SOURCE - NOT USER INPUT]` that Claude Code put before the message, and the turn it opened. |

Only the `user` and `assistant` lines are kept, with only the fields the record reader reads (`type`, `isSidechain`, `isMeta`, `promptSource`, `turnOrigin`, `timestamp`, and the message's `role` and `content`) and `origin`, which the table names. The workspace path is replaced by `/w`, and the tool call's ID and the child session's ID by synthetic ones. The record holds no account identifier, email, token, or request or session bookkeeping.

## 2.1.327

`message.jsonl` was recorded on 2026-11-18 with Claude Code 2.1.327, the real binary, a local stand-in of the Anthropic Messages API (`ANTHROPIC_BASE_URL` on a loopback port, a dummy `ANTHROPIC_API_KEY`) that answered the prompt `PROBE_TOOL` with a `Bash` call (`sleep 4 && echo slept`) and the request after its result with `OK`, a fresh `HOME`, `CLAUDE_CONFIG_DIR`, and workspace, and `-p --input-format stream-json --output-format stream-json --verbose --session-id 11111111-2222-4333-8444-555555555555 --permission-mode default --permission-prompts none --setting-sources user --strict-mcp-config --model haiku --allowedTools Bash`. The driver wrote the prompt, then the message `Also say OK.` while the call ran.

| File | What it shows |
|---|---|
| `message.jsonl` | The message enqueued during the call (`queue-operation` `enqueue`), removed from the queue as `absorbed_mid_turn` after the call's result, and recorded as a `queued_command` attachment with `commandMode` `prompt`, which the agent read in the same turn. |

Beyond the reductions listed under 2.1.322 below, only the `user`, `assistant`, and `queue-operation` lines and the `queued_command` attachment are kept, and `gitBranch` is left out.

## 2.1.322

Recorded on 2026-11-17 with Claude Code 2.1.322 installed from npm into a scratch directory, the real binary, a local stand-in of the Anthropic Messages API (`ANTHROPIC_BASE_URL` on a loopback port, a dummy `ANTHROPIC_API_KEY`) that answers by the prompt, a fresh `HOME`, `CLAUDE_CONFIG_DIR`, and workspace, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, and `-p --output-format stream-json --verbose --model haiku --allowedTools Bash Read TodoWrite Task`. Claude Code 2.1.322 offers `TaskCreate` and its siblings instead of `TodoWrite` unless `CLAUDE_CODE_ENABLE_TASKS=false` is set, so `conversation` was recorded with it.

| File | How it was recorded | What it shows |
|---|---|---|
| `conversation.jsonl` | `-p PROBE_LOG --session-id 11111111-2222-4333-8444-555555555555`; then `-p PROBE_AGAIN --resume` with the same ID; then `--input-format stream-json --resume` with the same ID and one prompt of a text block (`PROBE_IMAGE: ...`) and a one-pixel PNG image block. The stand-in answered `PROBE_LOG` with thinking and a `Bash` call (`printf` of five lines, then `exit 1`), then a message and a `Read` call of `notes.txt`, then a `TodoWrite` call of two todos, then a `Task` call, then thinking and `All done.`; the subagent's prompt with `Found nothing to fix.`; `PROBE_AGAIN` with a message; and `PROBE_IMAGE` with a `Read` call of `pixel.png`, then a message. | One `assistant` line per content block; the failed `Bash` result (`is_error`); the `TodoWrite` result; the `Task` call, which ran in the background and whose end came back as a `user` line of `<task-notification>` text (`promptSource: "system"`), answered by a second turn; a prompt with an image, the `isMeta` line Claude Code added beside it naming the image's file, and a `Read` result that is an image block; and the bookkeeping lines (`queue-operation`, `attachment`, `api-request-shape`, `api-request-blob`, `api-request`, `tools-used`, `last-prompt`, `atis-latch`, `cost-state`, `mode`). The subagent's own lines went to a file of their own under `subagents/`, which is not kept. |
| `rewind.jsonl` | `-p BRANCH_A --session-id 22222222-3333-4444-8555-666666666666`; `-p BRANCH_B --resume` with the same ID; then `-p BRANCH_C --resume` with the same ID and `--resume-session-at` the `uuid` of the first answer's line. The stand-in answered each with `Answer to <prompt>.` | A rewound second turn: the `BRANCH_C` prompt's `parentUuid` is the first answer, and the `BRANCH_B` turn it left stays in the file before it. |
| `edits.jsonl` | Written by hand, each line in the shape of the recorded lines. | Lines no recording here produces: a `compact_boundary` `system` line and the `isCompactSummary` prompt after it; the `<local-command-caveat>`, `<command-name>`, `<command-message>`, and `<local-command-stdout>` prompts of a local command; a prompt of only `<system-reminder>` blocks; a prompt of empty text; an `assistant` line of empty thinking and blank text; a line that is not JSON; the `isSidechain` prompt and answer of a subagent; a `promptSource: "system"` prompt; a `<task-notification>` prompt without `promptSource`, as a version that does not set it would write; a line of a type no version writes; a prompt that the reader shows; and a prompt of a `<system-reminder>` block and then text, which shows. |

The reductions: in every line, the workspace path is replaced by `/w`, its project key (the path with every other character replaced by `-`) by `-w`, the configuration directory by `/h`, and the home directory by `/home/u`. In the lines of types other than `user` and `assistant`, every string longer than 200 characters is replaced by `[reduced]`, which leaves out Claude Code's system prompt, tool descriptions, and attachments (about 280 KB in all); those lines are written again compactly. The `user` and `assistant` lines are otherwise as Claude Code wrote them.
