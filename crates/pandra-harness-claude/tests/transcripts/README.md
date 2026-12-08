# Claude Code transcripts

Recorded conversations with Claude Code, which `tests/it/codec.rs` and its parts in `tests/it/codec/` replay against the codec. Each directory holds the transcripts of one Claude Code version; a version Pandra starts to support gets its own directory, recorded again, so the tests say what each version does.

## Format

One JSON object per line: `dir` is `in` for a line written to Claude Code's standard input and `out` for a line read from its standard output, and `line` is that line's text, in order. Standard error, timings, and process events are left out.

## Sources and reductions

### 2.1.337

`structured-output-refused` was recorded on 2026-12-05 with Claude Code 2.1.337, the real binary, and the default model, through a headless `pandra run --output-schema` whose pinned harness path was a shim that ran Claude Code and copied its standard output to a file, as `background-hand-back` of 2.1.327 was. Pandra registered its `StructuredOutput` hook callback in `initialize` and answered each callback itself. The schema was an object of `status` (`done` or `blocked`) and `word`, both required, and the prompt asked for `sleep 20; echo built > build.txt` in the background, the turn ended while it ran with no sleeping or polling, and then an answer with the file's content. Without the words against sleeping and polling, the model waited for the file in the same turn in two runs of two, so no call was refused.

The reductions are those of `background-hand-back`, with these additions: the sandbox's run directory is replaced by `/r`, which the hook callbacks' `transcript_path` named, and the session ID's form without hyphens in that path by `11111111222243338444555555555555`; the message, request, and tool call IDs continue the numbering of 2.1.327's files. `system/thinking_tokens` lines are kept.

| File | What it shows |
|---|---|
| `structured-output-refused.jsonl` | The prompt's turn starts the command (`local_bash` without a parent) and ends in text. Claude Code's `[structured-output-enforce]` reminder then makes the model call `StructuredOutput`, whose `hook_callback` Pandra denied: the call's result is the hook's error with Pandra's reason, the model ends the turn in text, and its `result` has no `structured_output` and lists the call in `permission_denials`. The list empties between turns, and the turn Claude Code takes for the command's notification (`origin.kind` `task-notification`) reads `build.txt` and calls `StructuredOutput` again, whose callback Pandra allowed, giving `{"status":"done","word":"built"}`. Pandra's answers to the callbacks are not in the file, since the shim recorded standard output only. |

### 2.1.327

The five `background-*` transcripts were recorded on 2026-11-18 with Claude Code 2.1.327, the real binary, a real model, and a Claude login, with `-p --input-format stream-json --output-format stream-json --verbose --permission-mode bypassPermissions` and `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`. The driver wrote one prompt with the `uuid` `11111111-1111-4111-8111-111111111111` and kept the input open past every `result`: 150 seconds for `background-subagent`, 200 for the three other runs with a schema, and past the answering turn's `result` for `background-ended-in-turn`. Every run except `background-ended-in-turn` also had `--json-schema` with an object of one string property, `word`.

The reductions:

- The seconds since the start that began each recorded line are removed.
- `rate_limit_event` lines, which hold the account's limits, are dropped, and so are `system/session_state_changed` lines, which the variable above turns on and Pandra does not set.
- `stream_event` lines are dropped: Claude Code 2.1.327 wrote these partial messages without `--include-partial-messages`, which Pandra does not pass, and the codec reads them as nothing.
- The workspace path is replaced by `/w`, its project key by `-w`, the recording's scratch directory `/tmp/claude-0`, which held the prompts' files and Claude Code's task output, by `/t`, and the session ID by `11111111-2222-4333-8444-555555555555`.
- `system/init` keeps only `type`, `subtype`, `cwd`, `session_id`, `tools`, `mcp_servers`, `model`, `permissionMode`, `apiKeySource`, `claude_code_version`, and `uuid`.
- Message, request, and tool call IDs (`msg_01...`, `req_01...`, `toolu_01...`) are replaced by synthetic ones of the same length (`msg_01Fixture0001000...`), the same ID by the same replacement in every file; thinking signatures are replaced by `c2lnbmF0dXJl`; and the model's replies, which the recording's instructions had it write in another language, are translated into English.

| File | What it shows |
|---|---|
| `background-subagent.jsonl` | A background subagent (`local_agent`) that runs `sleep 60` with its own background command (`local_bash` with `parent_task_id`). The prompt's turn answers `NONE`; about a minute later the list empties, and a turn Claude Code takes by itself (`system/init`, then a `result` with `origin.kind` `task-notification` and no `user_message_uuid`) answers `PINEAPPLE`. |
| `background-subagent-command.jsonl` | A subagent that starts a background command and ends at once, so only the subagent's command is left listed. Between turns the list empties, lists the subagent again while it is woken by its command's end, and empties again before the turn that answers. |
| `background-bash.jsonl` | A background Bash command of the main conversation (`local_bash` without a parent), answered by one turn after it ends. |
| `background-monitor.jsonl` | A Monitor watch, listed as `local_bash` without a parent, whose two events and its end are each answered by a turn of Claude Code's own. |
| `background-ended-in-turn.jsonl` | A background `sleep 3` that ends while the model writes a long reply: the list empties before the prompt's `result`, and the turn that answers the task starts 0.1 seconds after it. No `--json-schema`. |

`background-hand-back` was recorded on 2026-11-18 with Claude Code 2.1.327, the real binary, and a real model, through a headless `pandra run --output-schema` whose pinned harness path was a shim that ran Claude Code and copied its standard output to a file. The schema was an object of one string property, `word`, and the prompt asked for a background subagent that runs `sleep 45` and then replies `PINEAPPLE`. The shim recorded standard output only, so the transcript's one `in` line is the prompt as Pandra writes it, rebuilt from the prompt's `uuid` in Claude Code's `command_lifecycle` lines; the `initialize` request and the other lines Pandra wrote are not in it.

The reductions: the `initialize` response, which held the account, and the `rate_limit_event`, `stream_event`, `keep_alive`, and `system/session_state_changed` lines are dropped; the workspace path is replaced by `/w`, its project key by `-w`, Claude Code's scratch directory `/tmp/claude-0` by `/t`, the session ID by `11111111-2222-4333-8444-555555555555`, its short form in Pandra's session ID by `111111112222`, the prompt's `uuid` by `11111111-1111-4111-8111-111111111111`, and the IDs and thinking signatures as for the five transcripts above; `system/init` keeps only the keys listed above.

| File | What it shows |
|---|---|
| `background-hand-back.jsonl` | The prompt's turn answers `NONE`. The subagent's hand-back gives a turn of Claude Code's own (`origin.kind` `peer`) that answers in text without the structured answer, and the turn for the subagent's notification starts right after it and gives `{"word":"PINEAPPLE"}`. Later, after the list emptied between turns, another hand-back's turn is followed by a turn that is only a `system/init` and an empty result with `num_turns` 0. |

The two `message-*` transcripts were recorded on 2026-11-18 with Claude Code 2.1.327, the real binary, a local fake of the Anthropic Messages API (`ANTHROPIC_BASE_URL` on a loopback port, a dummy `ANTHROPIC_API_KEY`) that streams the answer to the prompt `PROBE_SLOW` as ten words half a second apart and answers anything else with `OK`, a fresh `HOME` and `CLAUDE_CONFIG_DIR`, and the flags of a headless run: `-p --input-format stream-json --output-format stream-json --verbose --session-id 11111111-2222-4333-8444-555555555555 --permission-mode default --permission-prompts none --setting-sources user --strict-mcp-config --model haiku`. The driver sent `initialize`, the prompt `PROBE_SLOW` two seconds later, and the message `Also say OK.` 2.5 seconds after the prompt, while the answer was being streamed; it closed the input after the second `result`.

The reductions: the workspace path is replaced by `/w`; the `initialize` response keeps only `account` and `current_permission_mode`; `system/init` keeps only `type`, `subtype`, `cwd`, `session_id`, `tools`, `mcp_servers`, `model`, `permissionMode`, `apiKeySource`, `claude_code_version`, and `uuid`.

| File | What it shows |
|---|---|
| `message-next-turn.jsonl` | The message `queued` during the prompt's turn; the prompt's `result` lists only the prompt; then the message's `started` opens a turn of its own, whose `result` names the message. |
| `message-next-turn-synthetic.jsonl` | The same with `isSynthetic: true` on the message, which the fake API received after the line `[MESSAGE FROM NON-USER SOURCE - NOT USER INPUT]`. |

### 2.1.326

`init-remote-oauth-token` was recorded on 2026-11-17 with Claude Code 2.1.326 in an `ubuntu:24.04` container under podman, the real binary mounted read-only, a fresh `HOME`, no credential variable, and the fake token `sk-ant-oat01-not-a-real-token` written to `/home/claude/.claude/remote/.oauth_token`, the file from which Claude Code in a Claude Code cloud session reads its sign-in (a path Claude Code hardcodes; its documentation does not describe it). The driver sent `initialize` to `-p --input-format stream-json --output-format stream-json --verbose` and nothing else. The same run without the file reported `{"tokenSource":"none","apiProvider":"firstParty"}`, the account that `init-no-credentials` of 2.1.285 holds; with the file and a prompt, Claude Code sent the model request with the token.

The reduction: the `initialize` response keeps only `account` and `current_permission_mode`, and the `control_response` drops `pending_permission_requests` and `pending_user_dialog_requests`.

| File | What it shows |
|---|---|
| `init-remote-oauth-token.jsonl` | A login with no email, no `tokenSource`, and no `apiKeySource`: only `subscriptionType` (`Claude API`) shows it. |

### 2.1.322

`permission-session-suggestion` was recorded on 2026-11-13 with Claude Code 2.1.322 installed from npm into a scratch directory, the real binary, a local fake of the Anthropic Messages API (`ANTHROPIC_BASE_URL` on a loopback port, a dummy `ANTHROPIC_API_KEY`) that answers each prompt with a `Bash` tool call (`touch probe-marker.txt`) and the request after its tool result with the text `done`, a fresh `HOME` and `CLAUDE_CONFIG_DIR`, and `-p --input-format stream-json --output-format stream-json --verbose --model haiku --permission-prompt-tool stdio --session-id 11111111-2222-4333-8444-555555555555`. The driver sent `initialize` and the prompt `PROBE_TOOL`, answered the `can_use_tool` request with `allow`, the input as it was, and the request's `addRules` suggestion with its `destination` changed to `session` as `updatedPermissions`, then sent the prompt `PROBE_AGAIN` after the `result` and closed the input after the second `result`. Claude Code ran the command, and in the second turn ran the same command again without asking.

The reductions: the workspace path is replaced by `/w`; the `initialize` response keeps only `account` and `current_permission_mode`, and its `tokenSource`, which named the recording host's own token file, is replaced by `none`; `system/init` keeps only `type`, `subtype`, `cwd`, `session_id`, `tools`, `mcp_servers`, `model`, `permissionMode`, `apiKeySource`, `claude_code_version`, and `uuid`.

| File | What it shows |
|---|---|
| `permission-session-suggestion.jsonl` | A `can_use_tool` request with `tool_use_id` and three `permission_suggestions`: an `addRules` for `localSettings`, and an `addDirectories` and a `setMode` (`acceptEdits`) for `session`; the allow that returns the `addRules` entry for `session`; the turn's end; and a second turn whose identical call runs without a request. |

### 2.1.285

Every file is reduced from the transcript of the same name recorded by a Claude Code 2.1.285 probe on 2026-11-09 (the raw recordings are not under version control); the two `init-*` files were recorded on 2026-11-10 with the same probe driver, and `schema-initialize` and `resume-unknown-initialize` on 2026-11-10 with a driver kept beside their raw recordings (also not under version control), each with a fresh `HOME` as well. `mcp-status` was recorded on 2026-11-12 with Claude Code 2.1.285 installed from npm into a scratch directory, a driver that wrote the three requests at fixed times (`initialize`, `mcp_status` one second later, and again seven seconds after that), a fake API answering 500, a dummy `ANTHROPIC_API_KEY`, a fresh `HOME`, and `MCP_TIMEOUT=4000`. The real Claude Code binary ran in every case; "fake API" means `ANTHROPIC_BASE_URL` pointed at a local fake of the Anthropic Messages API with a dummy `ANTHROPIC_API_KEY`, and each run had a fresh `CLAUDE_CONFIG_DIR`. Every run used `-p --input-format stream-json --output-format stream-json --verbose` and the flags listed below.

The reductions:

- The probe had already replaced account emails, organizations, and token-like strings with `<redacted>`, and re-serialized each output line; the lines here are serialized again, compactly. The account's `subscriptionType` in `followup-03` and `followup-04` is replaced by `<redacted>` too, and in `real-05-json-schema` the message, request, and tool call IDs and the thinking signature are replaced as in 2.1.327 below, and the `rate_limit_event` line, which held the account's limits, is dropped.
- The workspace path is replaced by `/w`, its project key (the path with every other character replaced by `-`) by `-w`, and the configuration directory by `/h`.
- `initialize` responses keep only `account` and `current_permission_mode`; the full responses also list commands, models, and agents.
- In `mcp-status`, every server's `config` (which repeats its command, URL, and headers, expanded) is replaced by `"[REDACTED]"`, and the `initialize` response's `tokenSource`, which named the recording host's own token file, by `none`.
- The `jsonSchema` of the `initialize` request in `schema-initialize` keeps its first two properties and its last one; the recorded schema had 5390 properties and 921,603 bytes, and the fake API received it whole as the `StructuredOutput` tool's `input_schema`.

| File | Flags | What it shows |
|---|---|---|
| `mock-01-oneshot-multiturn.jsonl` | `--model haiku --session-id 11111111-2222-4333-8444-555555555555` | Fake API. `initialize`, then two prompts in one process; no `--permission-mode`, so `default`. |
| `mock-03-pending-permission-then-interrupt.jsonl` | `--model haiku --permission-prompt-tool stdio` | Fake API. A Bash call waits for permission (`can_use_tool`), then `interrupt` withdraws it; a second turn follows. |
| `mock-06-streaming-then-interrupt.jsonl` | `--model haiku --permission-prompt-tool stdio --include-partial-messages` | Fake API. `interrupt` during a slow answer; a second turn follows. |
| `err-05-resume-unknown-id.jsonl` | `--resume 99999999-8888-4777-8666-555555555555` | A conversation that does not exist: a `result` before any turn. |
| `err-07-api-401.jsonl` | `--model haiku` | Fake API answering 401 to the key: seven `system/api_retry` frames until the probe stopped waiting at 60 s. |
| `err-08-model-404.jsonl` | `--model claude-nonexistent-9` | Fake API answering 404 for the model. |
| `err-09-no-credentials.jsonl` | `--model haiku` | No credentials at all: "Not logged in", without a model request. |
| `perm-02-prompts-none.jsonl` | `--model haiku --permission-mode default --permission-prompt-tool stdio --permission-prompts none` | Fake API. A Bash call is denied without asking. |
| `proto-02-malformed-and-unknown.jsonl` | `--model haiku` | A line that is not JSON written to Claude Code, which exits at once without writing to standard output. |
| `queue-01-replay-uuid.jsonl` | `--model haiku --replay-user-messages` | Fake API. A prompt with a `uuid`: `command_lifecycle` frames and the `uuid` in the `result`. |
| `queue-02-message-during-turn.jsonl` | `--model haiku --replay-user-messages --include-partial-messages` | Fake API. Two more prompts written during a slow turn, each answered in its own turn. |
| `followup-01-mock-haiku-auto-effort.jsonl` | `--model haiku --permission-mode auto --effort low --setting-sources '' --strict-mcp-config` | Fake API. `initialize` reports `default`, because Haiku 4.5 has no auto mode; no prompt. |
| `followup-02-mock-sonnet-auto-effort.jsonl` | `--model sonnet --permission-mode auto --effort low --setting-sources '' --strict-mcp-config` | Fake API. `initialize` reports `auto`; no prompt. |
| `followup-03-real-haiku-auto-effort.jsonl` | `--model haiku --permission-mode auto --effort low --setting-sources '' --strict-mcp-config` | A real Claude login; `initialize` and settings requests only, no model call. |
| `init-no-credentials.jsonl` | none | No credentials: no `ANTHROPIC_*` variable, `CLAUDE_SECURESTORAGE_CONFIG_DIR` an empty directory, `ANTHROPIC_BASE_URL` a closed port; `initialize` only, no model call. |
| `init-invalid-key.jsonl` | none | The same with `ANTHROPIC_API_KEY=invalid`: the key is reported present before any request tries it. |
| `followup-04-real-sonnet-auto-effort.jsonl` | `--model sonnet --permission-mode auto --effort low --setting-sources '' --strict-mcp-config` | A real Claude login; `initialize` and settings requests only. `get_settings` reports `applied.effort: "low"`, where `followup-03` (Haiku) reports `null`. |
| `resume-02-same-dir.jsonl` | `--model haiku --resume aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee` | Fake API. A conversation created in the same configuration directory and workspace is resumed: `system/init` names the resumed ID. |
| `resume-09-other-config-dir.jsonl` | `--model haiku --resume aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee` | Fake API. The same ID with another `CLAUDE_CONFIG_DIR`: a `result` before any turn, as for an ID that never existed. |
| `resume-unknown-initialize.jsonl` | `--model haiku --resume 99999999-8888-4777-8666-555555555555` | Fake API. `initialize` sent first and no prompt: the `result` comes about a second later and the `initialize` request is never answered. |
| `real-05-json-schema.jsonl` | `--model haiku --json-schema '{"type": "object", "properties": {"color": {"type": "string"}, "count": {"type": "integer"}}, "required": ["color", "count"]}'` | A real Claude login and a real model call: a `StructuredOutput` tool call, then `structured_output` in the `result`. |
| `schema-kw-02-minimum.jsonl` | `--model haiku --json-schema <an object schema with n: integer, minimum 5>` | Fake API, answering a value with `n: 1` five times: each `StructuredOutput` call is refused with the Ajv error, then `error_max_structured_output_retries`. |
| `schema-initialize.jsonl` | `--model haiku` | Fake API. The schema given in the `initialize` request's `jsonSchema` instead of `--json-schema`; the prompt's value `{"n": 7}` satisfies it and comes back as `structured_output`. A second run with `{"n": 1}` ended as `schema-kw-02` does. |
| `mcp-status.jsonl` | `--strict-mcp-config --mcp-config <file>` | Fake API, no prompt. Two servers: a stdio server that never answers `initialize` and an `http` server on a closed loopback port. The first `mcp_status` answer has the stdio server `pending` and the other `failed` (`ECONNREFUSED`); the second, after `MCP_TIMEOUT`, has both `failed` (`Request timed out`). |
