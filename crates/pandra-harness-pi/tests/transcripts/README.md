# Pi transcripts

Recorded conversations with Pi in RPC mode, which `tests/it/codec.rs` replays against the codec. Each directory holds the transcripts of one Pi version; a version Pandra starts to support gets its own directory, recorded again.

## Format

As `pandra-harness-claude`'s transcripts: one JSON object per line, `dir` (`in` for a line written to Pi's standard input, `out` for a line read from its standard output) and `line`, that line's text, in order. Standard error and timings are left out.

## Procedure

Every file was recorded on 2026-11-12 with Pi 1.5.2 (the npm package `@earendil-works/pi-coding-agent`, run by Node 22), offline, with no login and no model request leaving the machine. The real `pi` ran as

    env -i HOME=<scratch> PATH=<the directories of pi and node> PI_CODING_AGENT_DIR=<scratch>/home PI_OFFLINE=1 PI_SKIP_VERSION_CHECK=1 \
      pi --mode rpc -nc -na -ns -np --session-dir <scratch>/home/sessions --session <scratch>/home/sessions/<id>.jsonl \
      --append-system-prompt <scratch>/gen/instructions.md --offline <the file's arguments>

in an empty scratch workspace, with `<id>` `0f8e7c3a-1111-4222-8333-444455556666` unless the file's entry says otherwise. `<scratch>/home/models.json` defines these providers, each with the dummy key `dummy-key` and the API `openai-completions`; `auth.json` is absent:

| Provider | Base URL | Models |
|---|---|---|
| `dummy` | `http://127.0.0.1:9/v1` (nothing listens) | `small` (no reasoning), `thinker` (reasoning) |
| `standin` | `http://127.0.0.1:18087/ok/v1` | `small` |
| `slow` | `http://127.0.0.1:18087/slow/v1` | `small` |
| `denied` | `http://127.0.0.1:18087/denied/v1` | `small` |
| `tool` | `http://127.0.0.1:18087/tool/v1` | `small` |

A local stand-in for the OpenAI chat completions API listened on `127.0.0.1:18087`. Under `/ok/` it answered every request with one fixed SSE body: a chunk whose delta is `{"role": "assistant", "content": "Hello."}`, a chunk with `finish_reason` `stop` and the usage `{"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}`, and `data: [DONE]`. Under `/slow/` it sent the first chunk and then nothing for 30 seconds; under `/denied/` it answered 401 with `{"error": {"message": "Incorrect API key provided", "type": "invalid_request_error", "code": "invalid_api_key"}}`; under `/tool/` it asked for the `bash` tool with `{"command": "echo hi"}` (`finish_reason` `tool_calls`) until the request carried a tool result, and then answered as under `/ok/`.

A driver wrote each command as one JSON line with an `id`, read standard output until the response with that `id` arrived (after a `prompt`, until `agent_settled`, or until the response when its disposition was `handled`), answered every `extension_ui_request` of the methods `confirm`, `select`, `input`, and `editor` with `{"type": "extension_ui_response", "id": <its id>, "cancelled": true}`, and closed standard input at the end.

Reductions: the scratch directory is `/s` and the workspace `/w`, Pi's package directory (named in the system prompt) is `/p`, the extension directory of `extension-ui` is `/e`, and the MCP server script of `mcp-status` is `/m/mcpserver.py`. Timestamps and Pi's own ids are kept as recorded.

| File | Arguments and setup | What it shows |
|---|---|---|
| `start-new.jsonl` | `--provider dummy --model small` | `get_state`, `get_available_models`, `get_commands`; `sessionFile` is the `--session` path although the file does not exist yet, and `sessionId` is Pi's own; the commands are `llama` and `mcp`. |
| `no-login-placeholder.jsonl` | no `--provider` or `--model`, and no `models.json` | No model has a login: `get_state.model` is Pi's placeholder whose provider is `unknown`, and `get_available_models` is empty. |
| `no-login-model.jsonl` | `--provider anthropic --model claude-sonnet-4-5` | A model of a provider with no login: `get_state.model` is it, and no model of `anthropic` is in `get_available_models`. |
| `effort-applied.jsonl` | `--provider dummy --model thinker --thinking high` | Also `get_available_thinking_levels`; `thinkingLevel` is `high`. |
| `effort-clamped.jsonl` | `--provider dummy --model thinker --thinking max` | Pi clamps `max` to `high` without a message; the levels are `off` to `high`. |
| `effort-custom.jsonl` | `--provider dummy --model custom-x --thinking high` | A model id Pi does not know: it runs it as a custom model (a warning on standard error) that is not in `get_available_models`. |
| `turn-completed.jsonl` | `--provider standin --model small` | One prompt: `started`, the user's and the assistant's `message_end`, `agent_end`, then `agent_settled`; Pi wrote the session file after the first message. |
| `turn-error.jsonl` | `--provider denied --model small` | The 401: an assistant `message_end` with `stopReason` `error` and `errorMessage` `401: ...`, no retry, then `agent_settled`. |
| `turn-aborted.jsonl` | `--provider slow --model small` | `abort` while the answer streams: `stopReason` `aborted`, `agent_settled` with `aborted: true`, then the `abort` response. |
| `turn-tool.jsonl` | `--provider tool --model small` | A `bash` call: `tool_execution_start`, `_update`, `_end`, the tool result's `message_end`, and a second model turn inside one prompt. |
| `prompt-handled.jsonl` | `--provider standin --model small` | The prompt `/mcp` with no servers: a `notify` request and the response `handled`; no turn. |
| `extension-ui.jsonl` | `--provider standin --model small -e /e/ask.ts` | An extension that asks `confirm`, `select`, `input`, and `editor` before the agent starts (each answered as cancelled) and then notifies; the prompt's `started` response comes after the dialogs. |
| `resume-missing.jsonl` | `--provider standin --model small`, `<id>` `9b2d4c6e-aaaa-4bbb-8ccc-ddddeeeeffff`, a session file that does not exist | `messageCount` 0; Pi wrote no file at that path. |
| `mcp-status.jsonl` | `--provider standin --model small`; `<scratch>/home/mcp.json` with the stdio servers `echo` (`/usr/bin/python3 /m/mcpserver.py`, a minimal server with one tool) and `broken` (`/nonexistent/server`) | The prompt `/mcp` (id `q`): an unsolicited `warning` notify about `broken`, the `info` notify with one status line per server, and the response `handled`. |

The extension of `extension-ui` (`/e/ask.ts`):

```ts
export default function (pi: any) {
  pi.on("before_agent_start", async (_event: any, ctx: any) => {
    const ok = await ctx.ui.confirm("Proceed?", "The extension asks before the turn.");
    const pick = await ctx.ui.select("Pick one", ["a", "b"]);
    const text = await ctx.ui.input("Name", "type a name");
    const body = await ctx.ui.editor("Edit", "draft");
    ctx.ui.notify(`answers: ${ok} ${pick} ${text} ${body}`, "info");
  });
}
```
