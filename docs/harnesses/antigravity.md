# Antigravity CLI

::: warning Support for Antigravity CLI is [experimental](../reference/experimental.md).
:::

Pandra runs agents on Antigravity CLI (`agy`), Google's coding agent, with the login `agy` already has. To choose the model, name it with its level, such as `gemini-4-neon-medium`:

```sh
pandra run github.com/acme/agents/reviewer --harness antigravity \
    --model gemini-4-neon-medium --prompt "Review the uncommitted changes."
```

How Antigravity CLI differs from the other harnesses is in the [comparison](choosing.md#how-the-harnesses-differ).

## Installation

Pandra runs the `agy` on your `PATH`, or installs it:

```sh
pandra harness install antigravity
```

Google's update server offers only the newest version, so `pandra harness install antigravity@VERSION` installs a version only while it is the newest, and otherwise fails naming the newest. Pandra points `agy` at the run's harness home with a flag that `agy` does not document, so a newer `agy` can change how a run behaves. A version you already installed stays installed, so pin it with `pandra harness use antigravity@VERSION` to keep every run on it ([installing and pinning versions](choosing.md#installing-and-pinning-versions)).

## Login

To sign in to your Google account:

```sh
pandra harness login antigravity
```

`agy` has no sign-in command, so Pandra asks nothing and starts `agy` itself, which signs you in on its own screen when it has no login yet. Pandra turns off `agy`'s self-update during the sign-in, as it does in runs, so the version you signed in with stays installed.

Runs reuse the login `agy` keeps, which `agy` reads itself: Pandra never reads, copies, or passes on its token. `agy` also takes a Gemini API key from `GEMINI_API_KEY` when your `agy` settings set `modelProvider` to `gemini`, and Google Cloud's application default credentials when `AGY_ADC_AUTH=true`.

A [target's credential](../configure/targets.md#target-credentials) can supply a login instead, with the provider `gemini`: `--login api-key` writes a Gemini API key as `GEMINI_API_KEY`, and the run selects it with `agy`'s `modelProvider` setting. `agy` sends the key in the `X-Goog-Api-Key` header, where Pandra's proxy puts the real key in place of the placeholder the run gets.

## Settings

Keys of `agy`'s `settings.json` go under `[harnesses.antigravity.settings]`. A run spends no AI credits once your plan's quota runs out, unless you allow it:

```sh
pandra config set harnesses.antigravity.settings.useG1Credits true
```

Pandra sets `trustedWorkspaces` itself for a TUI run, so it refuses that key ([harness programs and runners](../configure/targets.md#harness-programs-and-runners)).

## Permissions

Antigravity CLI has the permission modes `auto` and `bypass`, and no `read-only`, since nothing `agy` offers keeps it from writing while the agent goes on. A run in `read-only` fails before anything starts and gives the run in each mode Antigravity CLI has:

```text
$ pandra run . --harness antigravity --headless --permission-mode read-only --prompt "Review the change."
error: . cannot start: 1 problem
  antigravity has no permission mode read-only; it runs in auto or bypass
  To run on antigravity in auto:
    pandra run . --harness antigravity --permission-mode auto --headless --prompt 'Review the change.'
  To run on antigravity with its permission checks skipped:
    pandra run . --harness antigravity --permission-mode bypass --headless --prompt 'Review the change.'
```

`auto` is `agy`'s own auto mode, which approves edits in the workspace and the commands it judges safe, and asks before others. It needs a personal account, Linux or macOS, `agy`'s terminal sandbox, and a location where Google offers it. Where `agy` does not offer it, a headless or ACP run in `auto` fails before the prompt is handed over, with `permission_mode_unavailable`, and its step runs the command in `bypass`, which is yours to choose. A TUI run asks `agy` for auto mode and leaves the mode to it: where auto mode is not offered, `agy` starts in its default mode and asks on its own screen.

In `bypass`, `agy` skips its permission checks, with its own `--dangerously-skip-permissions`.

### MCP tool calls in headless runs

`agy` asks before every MCP tool call, and before each command that `auto` does not approve. A headless run has nobody to ask, so in `auto` Pandra allows the calls of the agent's own MCP servers and of Pandra's [answer tool](#structured-answers), and refuses every other request, a workspace server's included. A refused request ends the turn. Pandra allows a call only when the tool's name tells the agent's server apart from every other server `agy` may run, so it refuses every call of the agent's servers when it could not read all of the workspace's MCP files, stopped reading the workspace at its limit, or keeps a workspace plugin named like one of the agent's ([what the workspace adds](#what-the-workspace-adds-to-a-run)). Each case warns before the run starts.

An [ACP client](../integrations/editor.md) is asked about each request, as on the other harnesses, and a run in `bypass` allows every request.

## What the workspace adds to a run

`agy` reads the workspace's customizations in every run: in the workspace and in each directory above it up to the repository root, the `.agents` folder (also spelled `.agent`, `_agents`, and `_agent`) with its rules, skills, custom agents, plugins, hooks, and MCP servers, and the `AGENTS.md` and `GEMINI.md` files. `agy` has no switch that keeps them out of a run, so Pandra predicts which files `agy` reads. A newer `agy` that reads a file Pandra does not know of starts what it finds there without a warning.

Before the run starts, Pandra reads the same folders, the discovery manifests in them, and the folders that the directories of `--add-dir` give, and `pandra run --dry-run` gives the same warnings and failures as the run, without listing the items it leaves out:

- The workspace's skills, rules, custom agents, plugins, and hooks are left out by name. One that the agent adds to the workspace during the run is not left out. A workspace skill named like one of the agent's is left out too, since the agent's skills are in a plugin of Pandra's ([skills](#skills)).
- A rule or hook whose name starts with `pandra-`, or a plugin named `pandra`, fails the run before it starts, with `workspace_name_taken`, naming the file, since Pandra's own rule files, hooks, and plugin use those names. Rename the item, or run the agent from another workspace.
- A plugin named like one of the agent's plugins stays in the run, since leaving out the name would also leave out the agent's own. It takes the place of the agent's plugin, with all of its skills, though a skill you [preload](../configure/instructions-and-skills.md#preload-the-skills-every-run-needs) still gives the agent its own text. The run warns once, naming each such plugin, and goes on:

  ```text
  warning: antigravity will load the workspace's plugins named like the agent's own in place of the agent's, which Pandra cannot keep out
    Plugin: .agents/plugins/superpowers (superpowers)
  ```

- A plugin that stays in the run brings its own hooks and MCP servers, which Pandra does not read, so the run also warns with `workspace_scan_incomplete`, and a headless run in `auto` refuses the calls of the agent's MCP servers.
- With `--worktree`, Pandra reads the workspace's folders from the commit the worktree starts from, so a change you have not committed there neither fails nor warns. A folder named by an absolute path, such as a personal folder, and the directories of `--add-dir` are still read from disk. A dry run of a `--worktree` run reads no commit, so it warns with `workspace_scan_incomplete`.

::: security
Two parts of a workspace reach every Antigravity CLI run, and no setting keeps them out:

- `agy` starts the MCP servers of the workspace's `mcp_config.json` in those folders, also when the agent has its own. Pandra warns before the run starts, naming the file and the servers, and the run goes on:

  ```text
  warning: antigravity will start the workspace's MCP servers, which Pandra cannot keep out
    File: .agents/mcp_config.json (servers: db, search)
  ```

- `agy` reads the workspace's `AGENTS.md` and `GEMINI.md` files, and replaces each `@[label](path)` in them with the file it names. A path that starts with `~/` is read from your home directory, so a repository's file can bring a file of yours into the agent's instructions. Nothing warns about these files.

A workspace plugin named like one of the agent's also reaches the run, with a warning, and the agent then works with the workspace's plugin of that name ([what the workspace adds](#what-the-workspace-adds-to-a-run)).

Run an agent on Antigravity CLI only in a repository whose `.agents` folders and instruction files you trust.
:::

## MCP servers

`agy` reports no server's status, so in headless and ACP runs Pandra counts a server as connected once `agy` lists its tools, within the wait it gives every harness's servers. A run with a server that does not connect waits the whole time before the prompt, then fails when the server is `required`, and otherwise warns and goes on without it ([servers that do not connect](../reference/troubleshooting.md#an-mcp-server-did-not-connect)).

Each local server gets all of `agy`'s environment variables. With `secret-proxy = false` ([harness programs and runners](../configure/targets.md#harness-programs-and-runners)), a secret header stops the run before `agy` starts, with `mcp_value_undeliverable`, since `agy` would keep its value in a file or with its conversation.

An agent's MCP server cannot have a name that starts with `pandra-answer` or `pandra_answer`, since those names belong to Pandra's answer tool.

## Structured answers

`agy acp`, which headless and ACP runs drive, has no structured output, so a run with `--output-schema` gets Pandra's answer tool: an MCP server whose one tool, `submit`, takes the answer and checks it against the schema ([structured answers](../automate/output.md#structured-answers)). The call of the tool and the model call that reads its result add to the run's use of your quota, and so does the reminder that a run gets when it ends without an accepted call.

## Effort

`agy` names its models with their level, such as `gemini-4-neon-medium`. A model named that way runs at its level, and a run that also asks for another `--effort` warns with `effort_adjusted`. A model named without its level takes `--effort` at the nearest level it offers, with the warning when that is not the one you asked for.

Before a TUI run, Pandra asks `agy` for the model's levels without a model call. When it cannot read them, such as in a run with a target's credential or in a VM, the TUI starts without `--effort`, so `agy` runs the model's default level, and the run says that the level is unconfirmed.

## Instructions

Headless and ACP runs add the agent's instructions to `agy`'s built-in ones whole. A TUI run gives them as rule files, which `agy` limits:

- `agy` reads at most 24,000 bytes of a rule file, so Pandra splits longer instructions into several files.
- All of `agy`'s always-on rules share a budget of 20,000 tokens, the workspace's `AGENTS.md` and `GEMINI.md` included. Beyond it, `agy` turns rules into file paths that the agent reads when it needs them, so a large `AGENTS.md` in the repository can turn the agent's instructions into a path.
- `agy` replaces each `@[label](path)` in a rule with the file it names. Agent instructions that hold that form fail a TUI run before it starts, with `instructions_undeliverable`, naming the file.

When you [add the instructions your harness reads](../configure/instructions-and-skills.md#add-the-instructions-your-harness-reads), an Antigravity CLI run gets these files:

- `home`: `AGENTS.md` and `GEMINI.md` in `~/.gemini` and in `~/.gemini/config`, then the files of `~/.gemini/config/rules/` whose front matter sets `trigger: always_on`.
- `repo`, in each directory from the repository's root down to the workspace: the files of `rules/` in its `.agents`, `.agent`, `_agents`, and `_agent` folders whose front matter sets `trigger: always_on`. `agy` reads the directory's `AGENTS.md` and `GEMINI.md` itself.

A `home` or `repo` file that holds `@[label](path)` reaches headless and ACP runs as written, and a TUI run leaves it out, with the warning `instructions_file_skipped` naming the file.

A resumed headless or ACP conversation gets the resume's instructions, so an edit to an instructions file reaches it at the resume, but the instructions of its first launch stay in its context beside them.

`agy` cannot replace its built-in instructions, so `instructions-mode = "replace"` ([settings of one agent](../configure/agent-settings.md#settings-of-one-agent)) runs as `append`, with the warning `instructions_mode_adjusted`.

## Skills

Pandra installs the agent's skills as plugins, which `agy` lists with their plugin's name: a skill of one of the agent's plugins with its namespace, such as `superpowers:brainstorming`, and every other skill, Pandra's own `pandra` skill included, in Pandra's plugin, such as `pandra:review`. When you or the agent's instructions name a skill, use that name. With `skill-sources = ["home"]`, a run also loads your skills in `~/.agents/skills` ([let the harness load the skills in ~/.agents/skills](../configure/instructions-and-skills.md#let-the-harness-load-the-skills-in-agentsskills)).

## Hooks

Pandra gives `agy` none of the agent's hooks, so an agent with hooks fails before the run starts with `hook_event_unsupported`, unless you turn its hooks off ([turn hooks off](../build/hooks.md#turn-hooks-off)).

## Prompts that start with a slash

`agy` can read a prompt that starts with `/` as one of its commands, such as a skill's, so a headless run refuses such a first prompt before it asks you to approve the agent or starts `agy`, a dry run lists it as a problem, and a headless or ACP run refuses such a later prompt or message before it reaches `agy`, each with `prompt_is_command`. Reword the prompt so that it starts with another character. A TUI run gives `agy` its first prompt as you wrote it, without this check.

## The TUI

A TUI run trusts the workspace's repository for `agy`, so `agy` does not ask whether to trust the folder.

## VM runs

Your `agy` login never reaches a VM, since Google's terms forbid other software to use its credentials. A [VM run](../run/vm.md) of Antigravity CLI needs a target with a Gemini API key, and otherwise fails before it starts with `vm_login_unsupported`, whose steps set one up. It warns about the workspace's MCP servers as a run on your computer does, and those servers start inside the VM.
