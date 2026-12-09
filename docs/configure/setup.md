# Setting up an agent

`pandra config setup` configures everything one agent needs, interactively: the values of its MCP servers, the variables it declares, and which [target](targets.md) runs it, a new one included. It writes nothing until you answer the last question, then prints what it set:

```text
$ pandra config setup changelog
✓ Which target runs changelog? claude-work: claude-code, claude-opus-5-5
changelog needs no MCP server values or variables.
Target: claude-work (this agent)
```

The agent is a name from `pandra agent list`, a project directory such as `.`, or a remote reference you pulled first with `pandra pull`. For each MCP server, it offers the MCP configurations you saved for that server, `New values`, or `Skip`, and then asks whether to allow the server to receive the values ([allowing servers](../mcp-servers/allowing.md)). For new values, it asks for the required inputs, then the optional ones, which `Leave it unset` skips. A secret value you type or give by its source becomes a new [logical secret](../secrets/README.md), whose name Pandra asks with a default in parentheses, such as `token: Secret name (notifier-slack-token):`. Pandra reads a source when you give it, and saves an environment variable that is not set, or a file that does not exist, with a warning, since a run reads the value where it runs, such as in CI. When a source cannot be read for another reason, such as a command that fails or a locked store, Pandra asks for the source again with the reason under it, so you can correct it, fix the store and press Enter, or go back with Escape to choose another kind of source. A Bitwarden or 1Password session you export in another shell does not reach the setup that is running: choose another source, or run the setup again from that shell. Escape goes back to the question before, and Pandra asks the questions after it again from there; at the first question, Escape cancels the setup.

| You | Use |
| --- | --- |
| are at a terminal | `pandra config setup AGENT` |
| have no terminal, or are an AI agent | `pandra config show --agent AGENT`, then the commands it lists ([without a terminal](#set-up-without-a-terminal)) |
| know the values for one server | [`pandra config mcp set`](../mcp-servers/allowing.md) |
| prefer a full-screen view of every agent | `pandra`, then `s` on the agent ([the console](console.md)) |
| want to change only the agent's target | `pandra config target use NAME --agent AGENT` ([targets](targets.md)) |

## Choose or create the target

The target question comes last. Its first row follows the default target: `Use the default (claude)`, or `Use no target (Pandra picks the harness)` when you have none. Your targets follow, and `+ New target` comes last. A new target asks for its harness, how it logs in, its model and effort, and its name, whose default is the harness's name:

```text
$ pandra config setup changelog
✓ Which target runs changelog? + New target
✓ Which harness does it use? claude-code (2.1.285 on PATH)
✓ How does it log in? Use the harness's own login
✓ Model claude-code's default
✓ Effort The model's default
✓ Target name: claude-code
changelog needs no MCP server values or variables.
Target: claude-code (this agent)

To use claude-code for every agent:
  pandra config target use claude-code
```

- The harness list shows the installation each harness would run, or `not installed`. For a harness that is not installed, Pandra asks whether to install the newest release after the setup, as `pandra run` asks; offline, or with `harnesses.downloads = "manual"`, it asks nothing and ends with the `pandra harness install` command instead.
- A login other than `Use the harness's own login` asks for the credential's secret, as [`pandra config target set --login`](targets.md#target-credentials) does. With the harness's own login, `pandra harness login NAME` signs in a harness that has no login yet.
- `Model` lists the harness's default first, when there is one, then its models: Claude Code's model aliases, such as `opus` and `sonnet`, or the models the installed Codex lists; Pi and Antigravity CLI list none. `+ Type a model name`, last, takes any other name. When the list cannot be read, such as when Codex is not installed, the question says why.
- The new target becomes the agent's `target`. When you have no default target, the setup ends with the command that makes the new target the default for every agent.

## Set up without a terminal

Without a terminal, `pandra config setup` cannot ask, so it fails. To see what an agent still needs, with the commands that fill each gap:

```sh
pandra config show --agent github.com/acme/notifier@v1.0.0
```

Its `To complete:` section lists the command that assigns the missing inputs:

```text
...
MCP servers
  slack
    Server:    com.slack/slack-mcp 2.0.0
    Registry:  MCP Registry, registry.modelcontextprotocol.io
    URL:       https://mcp.slack.com/mcp
    Inputs:    tenant-id  missing
               token      missing

To complete:
  pandra config mcp set notifier-slack --agent github.com/acme/notifier@v1.0.0 --server slack --value tenant-id=VALUE --secret token=NAME
```

To register the token as a logical secret, here read from a file, and give the server its values:

```sh
pandra config secret set notifier-slack-token --file /home/me/secrets/slack-token
pandra config mcp set notifier-slack --agent github.com/acme/notifier@v1.0.0 \
    --server slack --value tenant-id=T0123 --secret token=notifier-slack-token
```

Running `pandra config mcp set` is your consent, so it allows the server without asking. [Allowing servers](../mcp-servers/allowing.md#with-commands) shows what it prints and how to reuse a saved MCP configuration. A variable the agent declares is set with `pandra config set --agent AGENT env.VAR VALUE` ([environment variables for agents](agent-settings.md#environment-variables-for-agents)), and its target with `pandra config target use NAME --agent AGENT`.
