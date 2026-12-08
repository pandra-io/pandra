# Antigravity CLI transcripts

Recorded conversations with `agy acp`, which `tests/it/codec.rs` replays against the codec. Each directory holds the transcripts of one `agy` version; a version Pandra starts to support gets its own directory, recorded again.

## Format

As `pandra-harness-claude`'s transcripts: one JSON object per line, `dir` (`in` for a line written to `agy`'s standard input, `out` for a line read from its standard output) and `line`, that line's text, in order. Standard error and timings are left out.

## Procedure

Every file was recorded on 2026-12-05 with `agy` 1.5.24 on Linux. Each file had a scratch directory of its own, removed after the recording, holding the home `h` and the workspace `w`, an empty Git repository. Except in `login-missing.jsonl`, the home held a copy of a Google login, `h/.gemini/antigravity-cli/antigravity-oauth-token` with mode 0600, and the login's `settings.json`. The real `agy` ran as

    env -i HOME=h PATH=<the directory of agy> AGY_CLI_DISABLE_AUTO_UPDATE=true <the proxy's variables> \
      agy acp --gemini_dir=h/.gemini <the file's arguments>

in `w`. A driver wrote each request as one JSON line, read standard output until the answer with that request's `id` arrived, answered every `session/request_permission` with its `allow_once` option and every other request from `agy` with the error `-32601`, and closed standard input at the end. It opened each session with `initialize` (`protocolVersion` 1, no client file system or terminal), then `session/new` with the workspace, and selected the model `gemini-4-neon-medium` with `session/set_model` before any prompt.

Reductions: the workspace is `/w`, the home `/h`, the directory of the driver's MCP server `/m`, the `pandra` binary `/p/pandra`, and the answer tool's schema `/s/schema.json`. The account's plan in `session/new`'s answer is `<plan>`, its ID `<plan-id>`, and its upgrade link's path `<upgrade>`. Session and tool call IDs are kept as recorded; the answers hold no token or email.

| File | Arguments and setup | What it shows |
|---|---|---|
| `start-new.jsonl` | the append `Answer briefly.` | `session/new`'s answer: `sessionId`, `models` with `availableModels` and `currentModelId`, `modes` (`default`, `auto`, and others), and `configOptions` `model`, `thought_level`, and `mode`; then `available_commands_update`. No turn. |
| `login-missing.jsonl` | an empty home | `session/new` fails with `-32000` `Authentication required`. |
| `modes-and-options.jsonl` | no append | `session/set_model`, `session/set_config_option` `thought_level` `low` and `model` `gemini-4-neon`, each answered with every option as it now stands, `session/set_mode` `auto`, and `session/set_model` `no-such-model`, refused with `-32602`. No turn. |
| `turn-answer.jsonl` | the append `Answer briefly.` | One prompt: `agent_message_chunk` updates and the answer `end_turn` with its `usage`. |
| `turn-tool.jsonl` | `--dangerously-skip-permissions`; `mcpServers` holds the stdio server `probe` (`/usr/bin/python3 -I /m/echo_server.py`, one tool `echo`) | `tool_call` and `tool_call_update` of `mcp_probe_echo` with no `session/request_permission`: the flag spares an MCP call its request. |
| `turn-answer-tool.jsonl` | `mcpServers` holds `pandra-answer-5ab43a2c` (`/p/pandra __answer-tool`) and the append sends the agent to its `submit` tool; `session/set_mode` `auto` | The call is asked in `auto`: `session/request_permission` (`id` `"1"`) names the tool `mcp_pandra-answer-5ab43a2c_submit` and no server apart, with the options `allow` (`allow_once`) and `deny` (`reject_once`); after the answer, the `tool_call_update` that completes it. |
| `resume-append.jsonl` | two processes: `session/new` with the append `End every answer with the word HERON.` and one prompt; then `session/resume` of that session with the append `End every answer with the word OTTER.` and the prompt `Answer with one word and the closing word your instructions name.` | The resumed answer is `Okay OTTER`: `session/resume` takes the new append. The model's thought names both texts, so the conversation holds the first append too, and the model took the later one. |
| `cancel.jsonl` | `session/set_mode` `auto`; the prompt asks to run `sleep 60` | `session/cancel` while the command runs: the call's update, the answer `cancelled`, then a second prompt in the same process answered `end_turn`. |

What each turn used, as its answer's `usage` gives it:

| File | Turn | `inputTokens` | `outputTokens` | `cachedReadTokens` | `cachedWriteTokens` |
|---|---|---|---|---|---|
| `turn-answer.jsonl` | 1 | 9221 | 22 | 0 | 0 |
| `turn-tool.jsonl` | 1 | 11772 | 114 | 7550 | 0 |
| `turn-answer-tool.jsonl` | 1 | 12718 | 253 | 8396 | 0 |
| `resume-append.jsonl` | 1 | 9215 | 46 | 0 | 0 |
| `resume-append.jsonl` | 2 | 9481 | 170 | 0 | 0 |
| `cancel.jsonl` | 1 (cancelled) | 9935 | 193 | 0 | 0 |
| `cancel.jsonl` | 2 | 2479 | 30 | 8215 | 0 |

`inputTokens` leaves out the cached tokens: `totalTokens` is the sum of `inputTokens`, `cachedReadTokens`, and `outputTokens`.
