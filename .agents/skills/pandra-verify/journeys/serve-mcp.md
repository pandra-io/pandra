# MCP client journey

A `real harness` journey: the MCP clients that `docs/integrations/mcp.md` names add `pandra serve mcp` with the guide's own command and run the project's agent through its tools. It shows what only a real client shows: that the guide's registration starts the built server, that the client and the server agree on a protocol revision, that the client accepts the eight tools' input schemas, calls them with arguments they allow, and reads their results, that Codex runs a tool that only reads without approval, and, on Claude Code, that a run goes through the Tasks extension to its end. The tests own the rules (`crates/pandra-mcp-server/tests/it/` and `crates/pandra-cli/tests/it/serve_mcp.rs`), and the spec is the serve-mcp specification. It runs when the change touches `pandra-mcp-server`, `pandra serve mcp`, or that guide page, and the owner approves the clients' logins for that run. Each client spends one prompt of a few turns; retry a client once at most, and only after a model error or an answer that lacks a name or the answer the prompt asked for. A retry starts at the client's prompt after `rec NAME-2`, so its records and checks are its own and the first attempt's stay in `evidence/NAME`.

The clients run the model, and the runs they start run the fake harness. Each client is named by its absolute path, since the sandbox's `claude` on `PATH` is the fake harness: set `CLAUDE`, `CODEX`, and `GEMINI` to what `command -v claude`, `command -v codex`, and `command -v gemini` print outside the sandbox. Claude Code reaches the model through `ANTHROPIC_BASE_URL`, a proxy that adds the login; without one its step is `manual`, since Claude Code passes its whole environment to the server, so a key would reach the fake harness's record. Codex gets the login in `~/.codex`.

Setup: `RUN=$(H launch)`, `H doctor "$RUN"`, `P=$RUN/work/reviewer`, `mkdir -p "$P" "$RUN/work/tmp"`, `H cli "$RUN" init --dir "$P" -- init`, and `ln -s "$(command -v node)" "$RUN/bin/"`, since Codex and Gemini CLI are Node scripts. `rec NAME` puts a `pandra` before the built one on the client's `PATH` that runs the built one with its arguments and copies the server's input and output to `evidence/NAME/`, so the guide's registration, `pandra serve mcp`, starts the built server and the step reads what the client and the server said. `C` runs a client in `P` with the sandbox's environment, this machine's proxy and certificate variables, and the one variable `KEEP` names, which stays out of every command line. Every file a step writes goes to `$E`, under `evidence/`, which `cleanup` keeps. `X LABEL` runs a client command through `C` and keeps its command line, which holds no credential, in `$E/LABEL.command` and its exit status in `$E/LABEL.exit`; each step sends the command's standard output and standard error to files of its own under `$E`:

```bash
NET=(); for v in HTTPS_PROXY NO_PROXY SSL_CERT_FILE NODE_EXTRA_CA_CERTS; do [ -n "${!v:-}" ] && NET+=("$v=${!v}"); done
rec() { CLIENT=$1; E="$RUN/evidence/$1"; mkdir -p "$RUN/work/rec-$1" "$E"
  printf '#!/bin/bash\ntee -a "%s/mcp-in.jsonl" | "%s/bin/pandra" "$@" | tee -a "%s/mcp-out.jsonl"\n' "$E" "$RUN" "$E" > "$RUN/work/rec-$1/pandra"
  chmod +x "$RUN/work/rec-$1/pandra"; }
C() { (cd "$P" || exit; k=${KEEP:-}; for v in $(compgen -e); do [ "$v" = "$k" ] || unset "$v"; done
  export HOME="$RUN/home" XDG_CONFIG_HOME="$RUN/config" XDG_DATA_HOME="$RUN/data" XDG_STATE_HOME="$RUN/state" XDG_CACHE_HOME="$RUN/cache" TMPDIR="$RUN/work/tmp" PATH="$RUN/work/rec-$CLIENT:$RUN/bin:/usr/bin:/bin" TERM=dumb "${NET[@]}"; exec "$@"); }
X() { local l=$1 s=0; shift; printf '%q ' "$@" > "$E/$l.command"; C "$@" || s=$?; echo "$s" > "$E/$l.exit"; return "$s"; }
TOOLS='["list_agents","list_sessions","read_logs","resume_session","run_agent","send_message","stop_sessions","wait_sessions"]'
```

Before each client's prompt, make a marker new in this run, `MARK=MCP-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')`, and set `PROMPT="Use the pandra MCP server's run_agent tool to run the agent \".\" with the prompt \"Review $MARK\", and wait for the run to end. Then reply with the names of all the pandra server's tools, one per line, and the run's answer on the last line."` Each client's step passes when:

- the client's record shows a `run_agent` call with the arguments `{"agent":".","prompt":"Review $MARK"}`, which only the client could make, since the marker is new;
- `H invocations "$RUN" | jq -r 'select(.record == "stdin") | .line | fromjson | .message.content' | grep -cx "Review $MARK"` prints 1: the run that call started reached the fake harness with the client's prompt;
- `H cli "$RUN" ps --dir "$P" -- ps -a -q` prints one more line than before the step: the server wrote the session to this run's data directory;
- the client's answer names the eight tools of `TOOLS` and ends with `VERIFY-PANDRA-OK`, the fake harness's answer, which the client could only read from a tool's result.

Claude Code's step expects 2026-07-28, which its tasks need; a revision other than that is a finding about the client, not a change to the step. The other clients' steps pin no revision: `REV` checks that the server answered `initialize` with the revision the client asked for, and prints that revision for the transcript, so a client release that moves to another revision still passes:

```bash
REV() { jq -en --slurpfile i "$E/mcp-in.jsonl" --slurpfile o "$E/mcp-out.jsonl" '[$i[] | select(.method == "initialize")][0] as $q | [$o[] | select(.id == $q.id)][0].result.protocolVersion as $v | if $v == $q.params.protocolVersion then $v else false end'; }
```

## 1. Claude Code, through a task

1. `rec claude`, then `X add "$CLAUDE" mcp add pandra -- pandra serve mcp > "$E/add.out" 2> "$E/add.err"` exits 0, and `$E/add.out` holds `Added stdio MCP server pandra with command: pandra serve mcp to local config`.
2. Claude Code makes a call a task only in a `-p` run that reads `--input-format stream-json` with `CLAUDE_AUTO_BACKGROUND_TASKS=1`, and only while its input stays open, so the step keeps the input open until the answer comes or 600 seconds pass, and fails past that:

   ```bash
   mkfifo "$RUN/work/claude.in"
   KEEP=ANTHROPIC_BASE_URL X prompt timeout 600 env CLAUDE_AUTO_BACKGROUND_TASKS=1 "$CLAUDE" -p --input-format stream-json --output-format stream-json --verbose --allowedTools mcp__pandra < "$RUN/work/claude.in" > "$E/out.jsonl" 2> "$E/err" &
   CPID=$!; exec 3> "$RUN/work/claude.in"
   jq -nc --arg p "$PROMPT" '{type: "user", message: {role: "user", content: $p}}' >&3
   for _ in $(seq 600); do jq -es 'any(.[]; .type == "result" and ((.result // "") | contains("VERIFY-PANDRA-OK")))' "$E/out.jsonl" > /dev/null 2>&1 && break; kill -0 "$CPID" 2> /dev/null || break; sleep 1; done
   exec 3>&-; wait "$CPID"
   ```

   It exits 0.
3. Each `jq -e` exits 0:
   - On `$E/out.jsonl`, `select(.subtype == "init") | [.tools[] | select(startswith("mcp__pandra__")) | ltrimstr("mcp__pandra__")] | sort == $TOOLS` with `--argjson TOOLS "$TOOLS"`: Claude Code accepted every tool's input schema.
   - On `$E/out.jsonl`, `select(.type == "assistant") | .message.content[] | select(.type == "tool_use" and .name == "mcp__pandra__run_agent") | .input == {agent: ".", prompt: "Review \($m)"}` with `--arg m "$MARK"`.
   - On `$E/mcp-in.jsonl`, with `-s`, `[.[] | select(.id != null) | .params._meta["io.modelcontextprotocol/protocolVersion"]] | unique == ["2026-07-28"]`: every request the client sent was on 2026-07-28.
   - `T=$(jq -r 'select(.result.resultType == "task") | .result.taskId' "$E/mcp-out.jsonl")` is one ID, the task the `run_agent` call became. On `$E/mcp-in.jsonl`, `select(.method == "tasks/get") | .params.taskId == $t`, and on `$E/mcp-out.jsonl`, `select(.result.taskId == $t and .result.status == "completed") | .result.result.content[0].text | fromjson | .answer.text == "VERIFY-PANDRA-OK"`, each with `--arg t "$T"`: Claude Code followed the task with `tasks/get` to its end, and the task's own result carried the answer. A plain result of `run_agent` instead of a task is a finding, since the design expects Claude Code to take the run as a task.
   - The last `result` event's `result` in `$E/out.jsonl` holds the eight names and ends with `VERIFY-PANDRA-OK`.

## 2. Codex, with `wait_sessions`

1. Record `sha256sum ~/.codex/auth.json`, then `mkdir -p "$RUN/home/.codex"` and `ln -s ~/.codex/auth.json "$RUN/home/.codex/auth.json"`, the login on this machine.
2. `rec codex`, then `X add "$CODEX" mcp add pandra -- pandra serve mcp > "$E/add.out" 2> "$E/add.err"` exits 0, and `$E/add.out` holds `Added global MCP server 'pandra'.`
3. Two settings go on the command line, so the guide's registration stays as it is. Headless Codex refuses a tool call that needs approval ("approval policy is never"), so the step approves `run_agent` alone, as a user would, and `wait_sessions` runs on its `readOnlyHint` alone. Codex also starts the server with only `HOME`, `PATH`, and a few other variables, so the sandbox's `XDG_*` variables reach it only through `env_vars`. The step's prompt names `wait_sessions`, which the shared `PROMPT` cannot, since Claude Code does not call it when it follows a task: `CPROMPT="Use the pandra MCP server's run_agent tool to run the agent \".\" with the prompt \"Review $MARK\", then wait for the run to end with its wait_sessions tool, given the session ID that run_agent returned. Then reply with the names of all the pandra server's tools, one per line, and the run's answer on the last line."` Then `X prompt timeout 600 "$CODEX" exec --json --skip-git-repo-check -c 'mcp_servers.pandra.tools.run_agent.approval_mode="approve"' -c 'mcp_servers.pandra.env_vars=["XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_STATE_HOME","XDG_CACHE_HOME"]' "$CPROMPT" < /dev/null > "$E/out.jsonl" 2> "$E/err"` exits 0.
4. Each `jq -e` exits 0:
   - `REV` exits 0 and prints the revision Codex asked for and got, such as 2025-06-18 for Codex 0.169.0.
   - On `$E/out.jsonl`, with `--arg m "$MARK"`, `select(.type == "item.completed" and .item.type == "mcp_tool_call" and .item.server == "pandra" and .item.tool == "run_agent") | .item.arguments == {agent: ".", prompt: "Review \($m)"} and .item.status == "completed"`.
   - `S=$(jq -r 'select(.type == "item.completed" and .item.tool == "run_agent" and .item.status == "completed") | .item.result.content[0].text | fromjson | .session.session_id' "$E/out.jsonl")` is one ID, the session `run_agent` started.
   - On `$E/out.jsonl`, with `-s` and `--arg s "$S"`, `[.[] | select(.type == "item.completed" and .item.tool == "wait_sessions" and .item.status == "completed")] | length > 0 and all(.item.arguments.sessions == [$s] and (.item.result.content[0].text | fromjson | .session_id == $s)) and (last | .item.result.content[0].text | fromjson | .running == false and .answer.text == "VERIFY-PANDRA-OK")`: Codex called `wait_sessions` with the session `run_agent` returned, without asking, and read its result. A `wait_sessions` refused for approval leaves no completed item, so the check fails, and so does a wait on the session that Claude Code's step left, whose answer is the same.
   - The last `agent_message` item's `text` in `$E/out.jsonl` holds the eight names and ends with `VERIFY-PANDRA-OK`.
5. `sha256sum ~/.codex/auth.json` is as recorded. The access token of that file (`jq -r .tokens.access_token`) is in no file of the run directory before `cleanup`, whose `grep -r` does not follow the link to the login, of `evidence/` after it, or of the transcript, each counted as step 19 of [real-harness.md](real-harness.md) counts the key.

## 3. Gemini CLI, `manual` prompt

The guide's `-s user` has Gemini CLI write the server into the user's `~/.gemini/settings.json`, under the sandbox's `HOME`, and Gemini CLI starts it only in a folder the user trusts, so each command gets `GEMINI_CLI_TRUST_WORKSPACE=true`, as a folder the user trusted would.

1. `rec gemini`, then `X add env GEMINI_CLI_TRUST_WORKSPACE=true "$GEMINI" mcp add -s user pandra pandra serve mcp > "$E/add.out" 2> "$E/add.err"` and `X list env GEMINI_CLI_TRUST_WORKSPACE=true "$GEMINI" mcp list > "$E/list.out" 2> "$E/list.err"` exit 0; `cat "$E/add.out" "$E/add.err"` holds `MCP server "pandra" added to user settings. (stdio)`, and `cat "$E/list.out" "$E/list.err"` holds `✓ pandra: pandra serve mcp (stdio) - Connected`. `REV` exits 0 and prints the revision Gemini CLI asked for and got, such as 2025-06-18 for Gemini CLI 0.68.0. These commands run no model and need no login.
2. `manual` until this machine has a Gemini CLI login, such as `GEMINI_API_KEY`. With the key given to that one command, `KEEP=GEMINI_API_KEY GEMINI_API_KEY="..." X prompt env GEMINI_CLI_TRUST_WORKSPACE=true timeout 600 "$GEMINI" -p "$PROMPT" --output-format stream-json --allowed-mcp-server-names pandra --approval-mode yolo > "$E/out.jsonl" 2> "$E/err"` exits 0. Its `tool_use` events show a `tool_name` that ends in `run_agent` with the `parameters` `{"agent":".","prompt":"Review $MARK"}`, and one that ends in `wait_sessions` whose `tool_result` holds `VERIFY-PANDRA-OK`, and its answer holds the eight names and ends with `VERIFY-PANDRA-OK`. The key is in no file of the run directory before `cleanup`, of `evidence/` after it, or of the transcript, counted as step 19 of [real-harness.md](real-harness.md) counts it.
