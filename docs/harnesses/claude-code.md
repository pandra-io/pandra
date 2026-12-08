# Claude Code

With Claude Code installed and signed in, `pandra run` needs no other setup:

```sh
pandra run github.com/acme/agents/reviewer --harness claude-code \
    --prompt "Review the uncommitted changes."
```

- **Settings.** Keys of Claude Code's `settings.json` go under `[harnesses.claude-code.settings]`; Pandra refuses the keys it sets itself, with the reason ([harness programs and runners](../configure/targets.md#harness-programs-and-runners)).
- **Permissions.** Runs use Claude Code's automatic permission review. Claude Code refuses to skip permission checks as root ([running as root](permissions.md#running-as-root)).

How Claude Code differs from the other harnesses is in the [comparison](choosing.md#how-the-harnesses-differ).

## Login

To sign in to Claude Code:

```sh
pandra harness login claude-code
```

Pandra asks whether you sign in with a Claude subscription or an Anthropic Console account, then starts Claude Code's own `claude auth login`, where you finish signing in. Claude Code's own options go after `--`, such as `pandra harness login claude-code -- --sso`.

Every later run reuses that login, and Claude Code's API key and token environment variables. If a run stops with `the harness has no login to use`, see [the harness has no login](../reference/troubleshooting.md#the-harness-has-no-login).

A [target's credential](../configure/targets.md#target-credentials) can supply a login instead, with the provider `anthropic`:

| `--login` | Variable | Value |
| --- | --- | --- |
| `api-key` | `ANTHROPIC_API_KEY` | an Anthropic API key |
| `subscription` | `CLAUDE_CODE_OAUTH_TOKEN` | a subscription token from `claude setup-token` |
| `gateway` | `ANTHROPIC_AUTH_TOKEN`, with `--base-url URL` written as `ANTHROPIC_BASE_URL` | an LLM gateway's token |

An `ANTHROPIC_BASE_URL` that only your shell sets is removed from a run whose target has a credential, so set a proxy or gateway URL on the target: `pandra config set --target NAME env.ANTHROPIC_BASE_URL URL`.

### The Console account's key

A sign-in with an Anthropic Console account gives Claude Code an API key, which runs on your computer reuse. A [VM run](../run/vm.md) cannot reuse it, so give such a run a target with an API key. On Linux, the run gets only a placeholder for the key, which Pandra's proxy replaces ([how a value reaches the harness](../secrets/using.md#how-a-value-reaches-the-harness)). When Pandra cannot hand the key to a run, the run goes on without it and Pandra warns ([the Console key is not used](../reference/troubleshooting.md#the-claude-code-console-key-is-not-used)).

A Console sign-in made with `/login` inside a TUI run on Linux holds only for that run's session. Sign in with `pandra harness login claude-code` instead, which holds for every run on your computer.

## Harness features

A target's `harness-features` lets a run reach these, which are off unless listed ([targets](../configure/targets.md#targets)):

| Feature | Lets the run reach |
| --- | --- |
| `other-sessions` | other sessions on this machine, through its `ListAgents` and `SendMessage` tools |
| `account-connectors` | the connectors of your claude.ai account, such as Gmail or Slack |
| `account-skills` | the skills synchronized from your claude.ai account |
| `user-browser` | your Chrome browser, with the sites you are signed in to, through Claude in Chrome |

## MCP servers

Claude Code expands `${NAME}` in a server's arguments, environment variables, and header values itself, so a value that is not secret and contains `${` cannot reach the server as written. Such a value stops the run before Claude Code starts, with `mcp_value_unsupported`, and `pandra run --dry-run` shows it. With `secret-proxy = false`, a secret header value that contains `${` stops the run too.

With `secret-proxy = false` ([harness programs and runners](../configure/targets.md#harness-programs-and-runners)), Claude Code gets the real secret values and follows redirects by its own rules. When a remote server redirects it to another origin, it drops only `Authorization`, so the server's other secret headers reach that origin.

## Instructions

When you [add the instructions your harness reads](../configure/instructions-and-skills.md#add-the-instructions-your-harness-reads), a Claude Code run gets these files:

- `home`: `CLAUDE.md` and the files of `rules/` in `~/.claude`, or in `$CLAUDE_CONFIG_DIR`.
- `repo`, in each directory from the repository's root down to the workspace: `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`, the files of `.claude/rules/`, `AGENTS.md`, and `.claude/AGENTS.md`.

Claude Code's `@path` imports are not expanded, and a rule file with `paths` in its front matter is left out. Claude Code reads no `~/.agents/skills/`, so `skill-sources = ["home"]` gives a run nothing, and its dry run says `not supported by claude-code`.

With `instructions-mode = "replace"` ([settings of one agent](../configure/agent-settings.md#settings-of-one-agent)), the agent's instructions take the place of Claude Code's guidance on its tools and its safety instructions.

A resumed conversation keeps the instructions of its first launch until Claude Code compacts it, so an edit to an instructions file reaches it only after a compaction.

## Background work

In a headless run, the agent can start subagents, Bash commands, and Monitor watches in the background and end its turn. Claude Code takes another turn by itself when such work ends, and Pandra waits for those turns: the progress line says `waiting for background work`. The run's answer is the result of its last turn, and the earlier turns stay in the session's log ([see what an agent did](../run/workspaces.md#see-what-an-agent-did)).

The wait stops after 10 minutes without a turn. Pandra then stops the agent and its background work and warns with `background_work_stopped`. A run that has its answer prints it and still ends `completed` with exit code 0, so only the warning shows that the results of the stopped work are missing. A Bash command or Monitor watch that the main conversation started keeps the run going past the limit until it ends.

- With `--output-schema`, the answer is the latest one that matches the schema, so a later plain-text answer does not replace it.
- With `--output-schema`, Pandra refuses the agent's structured answer while background work that the agent started itself still runs, so the agent answers once that work reports. Work that a subagent started does not hold the answer back, except on Claude Code releases before 2.1.292, which do not say which subagent started a command. `pandra logs` shows each refused answer as a failed `StructuredOutput` call with Pandra's reason. A run that reaches the 10-minute limit before any answer matches the schema prints no answer and fails with `output_schema_mismatch`, and the error's message says that Pandra refused the agent's answers while its work ran and that the work was stopped.
- Ctrl-C or `pandra session stop` during the wait stops the agent and its background work, and the run ends `interrupted` with exit code 130.
- Runs that an agent starts, guild and quest runs, and detached runs wait the same way. An agent's run also waits, without a limit, for a run it started with `--detach` ([running several agents at once](../automate/ai-agents.md#running-several-agents-at-once)).
