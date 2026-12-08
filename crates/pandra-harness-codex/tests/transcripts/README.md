# Codex transcripts

Recorded sessions with the Codex app server (`codex app-server`), which `tests/it/codec.rs` and its parts in `tests/it/codec/` replay against the codec. Each directory holds the transcripts of one Codex version; a version Pandra starts to support gets its own directory, recorded again.

## Format

One JSON object per line: `dir` is `in` for a line written to the app server's standard input and `out` for a line read from its standard output, and `line` is that line's text, in order. Standard error is left out. Three reductions are made to Codex's lines: `"emittedAtMs":<n>` is removed, the scratch home's `installationId` is replaced by the fixed test UUID `00000000-0000-4000-8000-000000000000`, and the absolute paths of the scratch `CODEX_HOME` and workspace are replaced by `<home>` and `<workspace>`.

## How they are recorded

No transcript needs a login or the network: the model API is `tools/mock_api.py`, a stand-in on `127.0.0.1` that answers `POST /v1/responses` from a script in the shapes of Codex's own test server (`codex-rs/core/tests/common/responses.rs`), refuses WebSocket upgrades with 426 (on which Codex uses HTTPS at once), and logs each request; a scripted answer can be kept for requests whose body contains a text, or for one agent (`/root`, or a sub-agent's `/root/<task>`), so that a sub-agent's requests get their own answers. `tools/record.py` makes a scratch `CODEX_HOME`, user home, and workspace under `$CODEX_RECORD_DIR` (default `~/.cache/pandra-codex-record`, outside `TMPDIR`, where Codex refuses its helper binaries), runs the case's setup (a fake API key saved with `codex login --with-api-key`, a Git repository, files), starts the stand-in and `codex app-server` under a minimal environment (`PATH`, `HOME`, `CODEX_HOME`, and the case's variables) with the case's `-c` overrides, writes the case's client lines one after another, each after the answers or notifications the case waits for, and writes the transcript. A case on Codex's built-in provider points it at the stand-in with `-c openai_base_url="<mock>"`; a case on a provider of its own defines it with `base_url="<mock>"` and `wire_api="responses"`.

To record one case:

    python3 -I tools/record.py <codex> cases/<name>.json 0.167.2/<name>.jsonl [<rollout.jsonl>]

With a fourth argument, the rollout the run left in the scratch `CODEX_HOME` is written there too, reduced as `tests/records/README.md` says.

`<codex>` is Codex's own build of the version named by the directory. The adapter is verified with Codex 0.167.1, from the vendor's release asset (`https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package-<target>.tar.gz`, checked against `codex-package_SHA256SUMS`). The transcripts here were recorded with Codex 0.167.2 as installed from npm (`@openai/codex`, the same vendor build), because the recording session could not run the downloaded 0.167.1 binary. They were recorded on 2026-11-12, apart from `rollout.jsonl`, which was recorded on 2026-11-17.

## The transcripts

| File | Case | What it shows |
|---|---|---|
| `0.167.2/start-new.jsonl` | built-in provider, fake key | The handshake (`initialize`, `initialized`, `account/read`, `thread/start` with `cwd: null`) in `auto` mode, then one turn: the user message's `clientId` is the submission, the answer is an `agentMessage`, and `thread/tokenUsage/updated` totals the turn. |
| `0.167.2/start-bypass.jsonl` | built-in provider, fake key | `thread/start` in `bypass` mode (`approvalPolicy: "never"`, `sandbox: "danger-full-access"`): Codex echoes `never` and `dangerFullAccess`. |
| `0.167.2/start-read-only.jsonl` | built-in provider, fake key | `thread/start` in `read-only` mode (`approvalPolicy: "never"`, `sandbox: "read-only"`): Codex echoes `never`, the reviewer `user`, and a `readOnly` sandbox with `networkAccess: false`. |
| `0.167.2/start-resume.jsonl` | built-in provider, fake key | A second process in the same home resumes the first one's thread (`thread/resume` with `excludeTurns: true`); the first process (thread and one turn) is not recorded. The resumed thread reports its token totals so far. |
| `0.167.2/no-login.jsonl` | built-in provider, no login | `account/read` answers `account: null` with `requiresOpenaiAuth: true`. |
| `0.167.2/custom-provider.jsonl` | a provider defined by `-c`, no login | `account/read` answers `account: null` with `requiresOpenaiAuth: false`. |
| `0.167.2/effort.jsonl` | built-in provider, fake key, model `gpt-5.5` | `model/list` lists `low` to `xhigh` for `gpt-5.5`; the turn is started with `effort: "xhigh"`. |
| `0.167.2/turn-completed.jsonl` | built-in provider, fake key, `tools.update_plan.enabled=true` | One turn of three model requests: an `update_plan` call (`turn/plan/updated`), an `exec_command` call (`commandExecution` items), and the answer; the token totals grow with each request while `last` holds the latest. |
| `0.167.2/turn-failed.jsonl` | built-in provider, fake key | The model API answers 400: an `error` notification with `willRetry: false`, then `turn/completed` with `status: "failed"` and the error. |
| `0.167.2/model-not-found.jsonl` | `turn-failed`, edited | `turn-failed` with the error's `codexErrorInfo` changed from `other` to `modelNotFound`, which a real run on a ChatGPT login gets for a model Codex does not have (`The 'x' model is not supported when using Codex with a ChatGPT account.`; seen on 2026-11-15). |
| `0.167.2/turn-interrupted.jsonl` | built-in provider, fake key | The model runs `sleep 30`; the client sends `turn/interrupt` with the turn's ID once the command started, and the turn completes as `interrupted`. |
| `0.167.2/subagent-thread.jsonl` | built-in provider, fake key, `features.multi_agent_v2=true` | The model spawns a sub-agent (`collaboration` namespace's `spawn_agent`): the sub-agent's thread starts its own turn on the same stream, and its `agentMessage` arrives after the parent's, before the parent's `turn/completed`. |
| `0.167.2/escalate.jsonl` | built-in provider, fake key, `approvalsReviewer: "user"`, `features.request_permissions_tool` and `features.default_mode_request_user_input`, a stdio MCP server `tools/elicit_mcp.py` | One turn whose model asks, in turn, for a command outside the sandbox (`sandbox_permissions: "require_escalated"`), a file added outside the workspace, network access (`request_permissions`), the user's choice (`request_user_input`), and the MCP server's tool, whose call Codex first asks to allow with an elicitation; the client answers each as a headless run does, the command and the file change end `declined`, and the turn completes. The reviewer is `user` so the approvals reach the client instead of Codex's automatic reviewer. |
| `0.167.2/unknown-request.jsonl` | `start-new`, edited | `start-new` with one server request of a method Codex does not have (`pandra/notAMethod`, ID 99) inserted by hand after `turn/started`. |
| `0.167.2/no-rollout.jsonl` | built-in provider, fake key | `thread/resume` of a thread ID the home has no rollout of: `-32600`, `no rollout found for thread id ...`. |
| `0.167.2/provider-mismatch.jsonl` | built-in provider, then a provider defined by `-c` | A thread started on the built-in provider (first process, not recorded) is resumed under another `model_provider`: `-32600` with `data.type` `modelProviderMismatch`. |
| `0.167.2/rollout.jsonl` | built-in provider, fake key, `tools.update_plan.enabled=true`, a stdio MCP server `tools/content_mcp.py` | Two turns of every kind of tool call a rollout records (`update_plan`, a failed command, two failed patches, a web search, `shell` and `shell_command`, and MCP calls whose results are text, an image, and an error), recorded with the rollout in `tests/records/0.167.2/rollout.jsonl` for the comparison of live and logged titles; `tests/records/README.md` says what each turn does. |
| `0.167.2/unauth.jsonl` | built-in provider, fake key | The model API answers 401: five `error` notifications with `willRetry: true` and an `httpStatusCode` of 401, then the turn fails with it. |

## Probes

`tools/probes/` holds cases that `record.py` runs to settle a question rather than to record a transcript for the tests; the table below gives each result. All three ran on Codex 0.167.2 on 2026-11-12.

| Case | Question | Result |
|---|---|---|
| `tools/probes/trust.json` | Does `-c projects={"<root>"={trust_level="untrusted"}}` keep a Git workspace's `.codex/config.toml` out, with `thread/start`'s `cwd` null (the app server started in the workspace) and with it set? | Yes, both: `config/read` lists the project layer as disabled ("marked as untrusted"), the thread runs Codex's default model rather than the project's `model`, and no `config.toml` is written in the home. The override is one table because Codex splits an override's key at every `.`. |
| `tools/probes/subscription.json` | How does `CODEX_ACCESS_TOKEN` reach the model API, and can a placeholder stand in it? Run once with `${TOKEN}` replaced by a random placeholder and once by one with the `at-` prefix, with `HTTPS_PROXY` set to a logging proxy that refuses every `CONNECT`. | Unsettled. Without `at-`, Codex ignores the variable: `account/read` reports no account and no request carries it. With `at-`, Codex loads it as a personal access token from `auth.openai.com` before anything else (and connects to `chatgpt.com`); when that fails it reports no account and sends the model API no `Authorization`. A placeholder would have to be substituted at `auth.openai.com` at least, which needs a real token to see. |
| `tools/probes/query-params.json` | Does a provider's `query_params` given only in `thread/start`'s and `thread/resume`'s `config` reach the model request? | Yes: `POST /v1/responses?api-version=probe-1` after `thread/start`, and again in a new process after `thread/resume`. |
