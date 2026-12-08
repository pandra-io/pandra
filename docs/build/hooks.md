# Hooks

A hook is a script that the harness runs when something happens in a run: the agent is about to run a tool, a tool has returned, the user submits a prompt, a conversation starts, or the agent is about to end its turn. A hook can stop what is about to happen, such as a command that an instruction could only ask the model not to run, or give the agent more context. The same hook runs on Claude Code, Codex, and Pi. Antigravity CLI receives no hook event, so an agent with hooks fails on it before the run starts, with `hook_event_unsupported`, unless you [turn its hooks off](#turn-hooks-off).

To add a hook that refuses a `git push --force` command, write the script in the project's `hooks/` directory, let its owner run it, and add it:

```sh
mkdir -p hooks
cat > hooks/deny-force-push.sh <<'EOF'
#!/bin/sh
# The harness gives the tool call as JSON on standard input.
case "$(cat)" in
  *'git push'*--force*) echo "force pushes are not allowed" >&2; exit 2 ;;
esac
EOF
chmod u+x hooks/deny-force-push.sh
pandra add --hook hooks/deny-force-push.sh --event PreToolUse --matcher Bash
```

```text
Added hook PreToolUse Bash runs hooks/deny-force-push.sh
pandra.lock is not needed: nothing in pandra.toml is pinned
```

The command writes this entry:

```toml
# pandra.toml
[[hooks]]
event = "PreToolUse"
matcher = "Bash"
command = "hooks/deny-force-push.sh"
```

The next run of the agent runs the script before each `Bash` call. When the agent's command holds `git push` and later `--force`, the script exits 2, the call does not run, and the agent finds `force pushes are not allowed` in the call's result. The script matches text only, so another spelling, such as `git push -f`, still runs; a guard that matters checks every form it must refuse.

## Events

An entry's `event` says when its hook runs, and its `matcher` which values of the event run it:

| Event | When it runs | What the matcher matches |
| --- | --- | --- |
| `SessionStart` | A conversation starts or is resumed. | How it started: `startup`, `resume`, `clear`, `compact`, or `fork`. |
| `UserPromptSubmit` | A prompt is submitted, before the agent works on it. | No matcher. |
| `PreToolUse` | The agent is about to use a tool. | The tool's name. |
| `PostToolUse` | A tool the agent used has returned. | The tool's name. |
| `Stop` | The agent is about to end its turn. | No matcher. |

Without a matcher, every value runs the hook, and so do `*` and an empty matcher. A matcher made only of letters, digits, `_`, and `|` is a list of exact names, such as `Edit|Write`. Any other matcher is a regular expression that can match any part of the name, such as `mcp__github__.*` for every tool of the MCP server `github`.

Tools have Claude Code's names, such as `Bash`, `Read`, `Edit`, `Write`, `Grep`, `Glob`, and `mcp__<server>__<tool>`. On Codex and Pi, a name also matches the tool that does the same work there: `Edit` and `Write` match Codex's `apply_patch`, and `Bash`, `Read`, `Edit`, `Write`, `Grep`, and `Glob` match Pi's `bash`, `read`, `edit`, `write`, `grep`, and `find`. Codex has no `Read` tool, because it reads files through its shell, so a `Read` hook never runs there. Pi writes some characters of an MCP tool's name, such as `-`, as `_`, and shortens a long name. On Pi, `mcp__my-server__.*` still matches every tool of the server `my-server`, but a matcher that names one tool, such as `mcp__my-server__delete-repo`, can miss it. In Pi's terminal interface, Pandra shows a notice the first time it does. To match that tool on every harness, write each such character as `.`, as in `mcp__my-server__delete.repo`.

::: warning
Claude Code and Pi read a regular expression as JavaScript does, and Codex as Rust's `regex` crate does, and they differ:

- An expression that Rust's parser refuses, such as a lookahead `(?=...)`, fails `pandra build` and `pandra lock`.
- An expression that only Rust accepts, such as `(?i)bash`, builds, and then matches nothing on Claude Code and Pi.
- A few expressions, such as `x\z`, match other names on Claude Code and Pi than on Codex.

Plain names and simple expressions read the same everywhere.
:::

## Write the script

A hook reads one JSON object on its standard input, with the event's name in `hook_event_name`. A `PreToolUse` or `PostToolUse` hook also finds the tool's name in `tool_name` and its arguments in `tool_input` (`tool_input.command` for a shell command); the other events have fields of their own, such as `prompt` for `UserPromptSubmit` and `source` for `SessionStart`. On Claude Code and Codex the object is the harness's own, so each harness's documentation gives its other fields, such as the [Claude Code hooks reference](https://code.claude.com/docs/en/hooks#hook-input). On Pi, Pandra sends the same fields. A hook that must tell the harnesses apart reads `PANDRA_HARNESS`, which is `claude-code`, `codex`, or `pi`.

The hook answers with its exit status and what it prints:

- Exit 0 lets the action go on, unless the hook prints a JSON answer on standard output that decides otherwise: `{"decision": "block", "reason": "..."}` drops a prompt or keeps the agent working at `Stop`, as exit 2 does, and a `PreToolUse` hook stops the tool with `hookSpecificOutput.permissionDecision: "deny"`. `hookSpecificOutput.additionalContext` gives the agent more context, and so does plain text from a `SessionStart` or `UserPromptSubmit` hook. Which other fields each harness reads differs by harness and event; the [Claude Code hooks reference](https://code.claude.com/docs/en/hooks#hook-output) describes Claude Code's.
- Exit 2 with a reason on standard error blocks: a `PreToolUse` hook stops the tool, a `UserPromptSubmit` hook drops the prompt, and a `Stop` hook keeps the agent working with the reason as its next instruction.
- Any other exit status, and a hook that runs past its timeout, block nothing.

The script runs in the directory where the harness runs its commands, the run's workspace unless the agent moved, with the environment the harness gives its commands, and can run other files of `hooks/`. It may run for 600 seconds unless its entry sets `timeout`, such as `--timeout 30` on `pandra add --hook`.

Codex runs a hook only once it trusts the hook, so Pandra trusts each of the agent's hooks before the conversation starts, and Codex asks nothing about them. When Codex still does not trust one, the run fails with `hook_trust_failed` before the conversation starts; to run the agent anyway, [turn its hooks off](#turn-hooks-off).

## Change and remove hooks

`pandra add --hook` with the same file, event, and matcher updates the entry's timeout instead of adding a second entry. To remove every entry that runs a script:

```sh
pandra remove --hook hooks/deny-force-push.sh
```

Neither command changes the files of `hooks/`. `pandra build` fails when an entry's file is missing, is a link, or is not executable, and names the entry's line.

## Hooks of a plugin

A [plugin](components.md#plugins) brings its hooks with its skills. When the plugin has a hook Pandra takes, `pandra add --plugin` on a terminal lists the hooks and asks whether to take them. Off a terminal, with `--json`, or with `--no-interactive`, nothing is asked, and a new plugin's hooks are taken, so pass `--no-hooks` to leave them out without asking. A plugin's hooks are taken or left out together, and `hooks = false` in its table, which `--no-hooks` writes, leaves them out:

```toml
# pandra.toml
[plugins.lint-tools]
git = "https://github.com/acme/lint-tools"
tag = "v1.4.0"
hooks = false
```

Pandra takes a plugin hook that runs a command, and lists the ones it cannot run the same way on every harness, such as a hook of another type, on another event, or with a key such as `async` or `shell`, under the plugin's parts that are not taken.

## Turn hooks off

A user who runs your agent can turn its hooks off. `--no-hooks` turns them off for one run or resume, and the `hooks` setting for every run of one agent, or of every agent. In the project, `--agent .` names its agent; an agent you pulled is named by its reference, such as `--agent github.com/acme/reviewer`:

```sh
pandra config set --agent . hooks false
pandra config set defaults.hooks false
```

A run whose hooks are off says so on stderr, with how many hooks did not run, and `-v` lists them. These are the first rows such a run prints:

```text
$ pandra run . --no-hooks --prompt "Review the last commit."
✓ Built reviewer 0.1.0 · 0.0s
  Hooks:  off (1 not run)
✓ Prepared · 0.0s
  Session:  69abf0974eca (reviewer)
```

`pandra run AGENT --dry-run` shows the setting on its `Hooks` row, and `pandra agent inspect AGENT` lists the agent's hooks.

## What a hook can do

::: security
A hook runs outside the harness's permission checks and sandbox, in every permission mode, so it can change files even when the agent runs in `read-only`. A hook of an agent you did not build runs any command its author chose. Pandra shows every hook in the [approval](../run/trust.md#approving-an-agent) of a remote agent, and asks again when a new revision adds or changes a hook or changes a file of its `hooks/` directory.
:::
