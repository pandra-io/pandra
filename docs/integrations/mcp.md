# Using Pandra agents from an MCP client

`pandra serve mcp` is an MCP server on standard input and output. Once you add it to an AI agent such as Claude Code, the agent runs your Pandra agents through the server's tools, without a shell: it lists the agents, runs one, waits for the answer, and reads what the agent did.

::: security
A client that has this server can run every agent that `pandra run` would run without a question, in any permission mode its harness has, and read every session's answers and logs. It can also pass the environment variables it started the server with into a run, and open the network of a run on the [microVM backend](../run/vm.md) to more hosts. Add the server only to a client you would let run `pandra` in your terminal.
:::

To add the server to Claude Code:

```sh
claude mcp add pandra -- pandra serve mcp
```

To add it to Codex or to Gemini CLI:

```sh
codex mcp add pandra -- pandra serve mcp
gemini mcp add -s user pandra pandra serve mcp
```

Every run the server starts works in the directory the client started the server in, with the environment variables the client gives the server, as `pandra run` started there would. Codex gives a server only `HOME`, `PATH`, and a few others. Gemini CLI leaves out the variables that look like keys or tokens, such as `ANTHROPIC_API_KEY`. To give the runs a variable that is not secret, such as `XDG_CONFIG_HOME`, add it to Codex with `codex mcp add pandra --env NAME=VALUE -- pandra serve mcp`. Gemini CLI takes it with `gemini mcp add -s user -e NAME=VALUE pandra pandra serve mcp`, which writes it into the server's `env` in `~/.gemini/settings.json` rather than the project's `.gemini/settings.json`. Both commands write the value into the client's settings file, so give a harness's login another way: with Codex, list only the variable's name, as `env_vars = ["NAME"]` under `[mcp_servers.pandra]` in `~/.codex/config.toml`, and with Gemini CLI, use a [target credential](../configure/targets.md#target-credentials). Global options such as `--config-file` and `--offline` go before `serve` and apply to every run:

```sh
claude mcp add pandra -- pandra --config-file ./pandra-config.toml serve mcp
```

## What the agent can do

The server has eight tools. Each runs the `pandra` command it stands for and returns what the command prints with `--json` as one text block: one JSON document, or for `list_agents` and `wait_sessions` one document per line, which `wait_sessions` gives for each session. `read_logs` returns the log as text, as `pandra logs` prints it. Each argument is the command's option of the same name, such as `prompt_append` for `--prompt-append`.

| Tool | What it does | The command |
| --- | --- | --- |
| `list_agents` | Lists the agents a run can use, and the guild's members in a repository with a guild. | [`pandra agent list`](../reference/cli.md#pandra-agent-list), [`pandra guild list`](../reference/cli.md#pandra-guild-list) |
| `list_sessions` | Lists the sessions that runs are working on, or every session with `all`. | [`pandra ps`](../reference/cli.md#pandra-ps) |
| `run_agent` | Starts a run and returns its session. | [`pandra run --detach`](../reference/cli.md#pandra-run), [`pandra guild run --detach`](../reference/cli.md#pandra-guild-run) |
| `resume_session` | Continues a session. | [`pandra resume --detach`](../reference/cli.md#pandra-resume) |
| `send_message` | Sends a running run a message. | [`pandra session send`](../reference/cli.md#pandra-session-send) |
| `wait_sessions` | Waits up to 25 seconds for up to 8 sessions, and reports each. | [`pandra session wait`](../reference/cli.md#pandra-session-wait) |
| `read_logs` | Shows what a session's agent did, as the text `pandra logs` prints. | [`pandra logs`](../reference/cli.md#pandra-logs) |
| `stop_sessions` | Stops the runs of sessions. | [`pandra session stop`](../reference/cli.md#pandra-session-stop) |

The tools leave out the options that need a terminal or a stream of events, such as `--tui`, `--acp`, `--rm`, `--yes`, and the `--follow` of `pandra logs`.

`run_agent` answers once the run has its session, and the agent then calls `wait_sessions` until the run has ended, so it can start several runs and wait for all of them with one call. A client that supports MCP tasks, such as Claude Code, gets the run as a task instead, and checks the task by itself until the run ends.

Each run has an owner process of its own, as with `pandra run --detach`, so the run goes on when the client quits. `pandra ps`, `pandra session wait`, and `pandra logs` show it as any other run.

## Steps that stay yours

The server never asks a question and never approves anything. When a run needs something that only you can give, such as an approval of the agent, a value for an input, or allowing an MCP server, the tool fails with the error that `pandra run` gives without a terminal. The steps that are yours are marked `needs_user` ([errors](../automate/output.md#errors)). Take them in your terminal, for example `pandra agent trust` for an agent you have not approved, and ask the agent to run it again.

The server writes the warnings of the commands it runs on its standard error, which MCP clients keep in their logs.
