# Agent components

Every part of an agent beyond its name and metadata is a component. `pandra add` adds one, writes its table in `pandra.toml`, and pins an external source in `pandra.lock`, and `pandra remove` takes it out:

```sh
pandra add ./skills/review
pandra add --plugin https://github.com/obra/superpowers@v7.0.2
pandra add --mcp io.github.github/github-mcp-server
pandra remove review
```

| Component | Table in `pandra.toml` | Added with |
| --- | --- | --- |
| [Instructions](#instructions) | `[[instructions]]`, an ordered list | `pandra add --instructions SOURCE` |
| [Prompt](#prompt) | `[prompt]` | `pandra add --prompt SOURCE` |
| [Skills](#skills) | `[skills.<name>]` | `pandra add SOURCE` |
| [Plugins](#plugins) | `[plugins.<name>]` | `pandra add --plugin SOURCE` |
| [MCP servers](#mcp-servers) | `[mcp-servers.<name>]` | `pandra add --mcp NAME` |
| [Hooks](hooks.md) | `[[hooks]]`, an ordered list | `pandra add --hook FILE --event EVENT` |
| [Environment variables](#environment-variables) | `[env.<NAME>]` | Your editor |

A [base](base.md), a whole agent that yours builds on, is a component of its own kind. The [agent package reference](../reference/agent-package.md#the-files-inside) shows where each component lands in the package.

`pandra remove` takes a skill by its name, the key in `pandra.toml`, or by the source you added it from. The other kinds take an option: `--mcp NAME`, `--plugin NAME` (needed only when a skill has the same name), `--instructions SOURCE`, `--hook FILE`, `--prompt`, and `--base`. It leaves source files in place, and without arguments on a terminal, it shows a picker.

## Where components come from

Each source is a table whose keys say its kind. `pandra add` writes the table from what you have at hand, such as a path or the URL your browser shows:

| Kind | Keys | Example |
| --- | --- | --- |
| Local | `path` | `path = "skills/review"`, relative to `pandra.toml`; `../` lets agents in one repository share files. |
| Git | `git`, optional `path`, and at most one of `tag`, `branch`, `rev` | `git = "https://github.com/acme/shared-prompts"`, `path = "review-base.md"`, `tag = "v2.0.0"`. Without a ref, the default branch; `rev` is a full commit hash. |
| HTTPS | `url`, optional `path`, optional `sha256` that the download must match | `url = "https://example.com/skills.tar.gz"`, `path = "skills/review"`: a single file, or the entry at `path` in a `.tar.gz`, `.tgz`, `.tar`, or `.zip` archive. Not for the base. |
| OCI | `oci` | `oci = "ghcr.io/acme/reviewer:1.2.0"`. Only the [base](base.md) takes it. |

`pandra.lock` pins the Git, HTTPS, and OCI sources, and Pandra reads local files when it builds the package. For an HTTPS source:

- `path` names the entry as the archive stores it, top-level directory included, so a `path` into a GitHub release archive (`repo-1.2.0/skills/review`) changes with each version.
- Never use a signed URL with a token in it: Pandra records the query string in `pandra.toml`, `pandra.lock`, and the package. Credentials for a private server come from `~/.netrc`, or the file `NETRC` names, and go only to the host they match.

## Instructions

Instructions are the agent's standing guidance, the role that `AGENTS.md` or `CLAUDE.md` plays in a project: the harness loads them at the start of every session. Pandra adds them to the harness's built-in instructions, the system prompt that the harness gives its model. Each `[[instructions]]` entry is one Markdown file or inline `text`, and Pandra joins the entries in order with a blank line between them:

```toml
# pandra.toml
[[instructions]]
path = "instructions.md"

[[instructions]]
git = "https://github.com/acme/shared-prompts"
path = "review-base.md"
tag = "v2.0.0"

[[instructions]]
text = "Point to the exact lines and suggest concrete fixes."
```

To add a shared instructions file from another repository:

```sh
pandra add \
    --instructions https://github.com/acme/shared-prompts/blob/v2.0.0/review-base.md
```

Name the file `instructions.md`, not `AGENTS.md` or `CLAUDE.md`. Claude Code reads `CLAUDE.md`, Codex reads `AGENTS.md`, Pi reads either, and Antigravity CLI reads `AGENTS.md` and `GEMINI.md` from the directory it works in, so when you work on the project with one of them, it would load the agent's instructions into your own session.

Your package cannot remove the harness's built-in instructions. Only the person who runs the agent can have your instructions replace them, with `instructions-mode` ([settings of one agent](../configure/agent-settings.md#settings-of-one-agent)).

## Prompt

The prompt is a task that the package supplies, so that the agent can start without a prompt from whoever runs it. Pandra sends it as the first message of a new session, both in a [headless](../run/starting.md#headless-tui-and-acp) run, which prints the agent's answer and exits, and in the TUI, the harness's own interface on your terminal. It is one source or inline `text`:

```sh
pandra add --prompt ./prompts/weekly.md
```

```toml
# pandra.toml
[prompt]
path = "prompts/weekly.md"
```

An agent has one prompt, so to replace it, run `pandra remove --prompt` first. Whoever runs the agent can replace it, as `pandra run . --prompt TEXT` does, or add to it with `--prompt-append` ([prompts](../run/starting.md#prompts)). Without a prompt, a headless run needs a message from `--prompt` or `--prompt-append`.

## Skills

Each `[skills.<name>]` table is the source of one skill: a directory in the [Agent Skills](https://agentskills.io/specification) format with a `SKILL.md`. `pandra add` takes the forms you have at hand:

```sh
# a local directory with SKILL.md
pandra add ./skills/review
# a page your browser shows on GitHub, GitLab, Bitbucket, or Codeberg
pandra add https://github.com/obra/superpowers/tree/v7.0.2/skills/test-driven-development
pandra add https://github.com/obra/superpowers/releases/tag/v7.0.2 --skill brainstorming
# a repository and path, with an optional @ref: a tag, branch, or commit
pandra add github.com/obra/superpowers/skills/test-driven-development@v7.0.2
pandra add https://github.com/obra/superpowers@v7.0.2 --skill brainstorming
# an archive
pandra add https://example.com/skills.tar.gz --path review
# the explicit forms
pandra add --git https://github.com/acme/skills --path review --tag v1.0.0
pandra add --url https://example.com/skills.zip --path review
```

`pandra add ./skills/review` writes `[skills.review]` with `path = "skills/review"`. The key is the `name` in the skill's `SKILL.md`. Pandra never renames a skill, and a key that differs is an error (`skill_name_mismatch`) that shows the table to write. Pandra asks the remote whether a ref is a tag or a branch and writes `tag` or `branch`; a 40-character commit hash becomes `rev`. Without a ref, the skill follows the default branch: `pandra.lock` pins the commit it resolved to, and `pandra lock --upgrade` updates the skill to the branch's newest commit.

When the path you give holds no `SKILL.md`, every directory below it with a `SKILL.md` is a skill. Pandra searches a Git source in the files its commit tracks, so an uncommitted skill is not found, and a local source without the files Git ignores. When it finds several skills and runs on a terminal, `pandra add` lists them and you choose which to add: the arrow keys move, Space checks a skill, and Enter adds the checked ones. In this sample, `...` stands for rows left out:

```text
$ pandra add github.com/obra/superpowers@v7.0.2
? Which skills of https://github.com/obra/superpowers to add? (arrows move,
space toggles, enter confirms, q cancels)
      NAME                            PATH
  [ ] brainstorming                   skills/brainstorming
  [ ] diagnosing-superpowers          skills/diagnosing-superpowers
  ...
  [ ] subagent-driven-development     skills/subagent-driven-development
  [x] systematic-debugging            skills/systematic-debugging
> [x] test-driven-development         skills/test-driven-development
  [ ] using-git-worktrees             skills/using-git-worktrees
  ...
```

```text
✓ Which skills of https://github.com/obra/superpowers to add?
systematic-debugging, test-driven-development
✓ Fetched https://github.com/obra/superpowers · 0.3s
Added `[skills.systematic-debugging]` to pandra.toml and updated pandra.lock.
Added `[skills.test-driven-development]` to pandra.toml and updated pandra.lock.
  pinned skill systematic-debugging from https://github.com/obra/superpowers/skills/systematic-debugging (commit 22f0b463e7a5)
  pinned skill test-driven-development from https://github.com/obra/superpowers/skills/test-driven-development (commit 22f0b463e7a5)

To add the whole plugin instead, following its skills when it is upgraded:
  pandra remove systematic-debugging
  pandra remove test-driven-development
  pandra add --plugin github.com/obra/superpowers@v7.0.2
```

Without a terminal, such as in a script, name the skills with `--skill`, which is repeatable, or add all of them with a quoted `'*'`:

```sh
pandra add github.com/obra/superpowers@v7.0.2 \
    --skill test-driven-development --skill systematic-debugging
pandra add github.com/obra/superpowers@v7.0.2 --skill '*'
```

`--skill '*'` adds each skill the source has now as a table of its own and does not follow skills added upstream later. To follow them, add the source as a [plugin](#plugins).

For each skill they add or pin, `pandra add` and `pandra lock` print two fields of its `SKILL.md`, each entry marked `(new)` when the previous pin did not have it:

- `allowed-tools`, the tools that Claude Code then uses without asking while the skill is active ([Agent Skills](https://agentskills.io/specification#allowed-tools-field)).
- `hooks`, commands that Claude Code runs on events while the skill is active ([hooks in skills](https://code.claude.com/docs/en/hooks#hooks-in-skills-and-agents)). Pandra removes them, because they run commands the agent does not declare. Declare such a command as one of the agent's own [hooks](hooks.md) instead.

Only the skill's own directory goes into the agent, so a link in the skill's Markdown to a file outside that directory points nowhere once the agent runs. `pandra add` and `pandra lock` list such links:

```text
These skills refer to files outside their own directory, which are not in the agent:
  review  SKILL.md:5                 ../../docs/style.md
  review  references/checklist.md:1  ../../../CONTRIBUTING.md
    Copy such a file into the skill, or name it by its path from the repository root.
```

## Plugins

A plugin is an extension for a harness that someone else maintains, such as [superpowers](https://github.com/obra/superpowers) for Claude Code. Pandra takes its skills and its [hooks](hooks.md#hooks-of-a-plugin), so for an agent a plugin is a set of skills and hooks that you take and update together. In an agent that already has the `test-driven-development` skill of superpowers:

```sh
pandra add --plugin https://github.com/obra/superpowers/tree/v7.0.2 \
    --exclude-skill test-driven-development
```

It prints the plugin's skills, the parts of the plugin the agent does not take, and the links of its skills that point outside their skill:

::: details What `pandra add --plugin` prints

```text
Added `[plugins.superpowers]` to pandra.toml and updated pandra.lock.
  pinned plugin superpowers from https://github.com/obra/superpowers (commit 22f0b463e7a5)

Plugin superpowers 7.0.2 (tag v7.0.2, commit 22f0b463e7a5)
  skills (14): superpowers:brainstorming, superpowers:diagnosing-superpowers, superpowers:dispatching-parallel-agents, superpowers:executing-plans, superpowers:finishing-a-development-branch, superpowers:receiving-code-review, superpowers:requesting-code-review, superpowers:subagent-driven-development, superpowers:systematic-debugging, superpowers:using-git-worktrees, superpowers:using-superpowers, superpowers:verification-before-completion, superpowers:writing-plans, superpowers:writing-skills
  left out by exclude-skills: superpowers:test-driven-development

Pandra takes only the skills and hooks of a plugin. These parts of superpowers are not in the agent:
  hooks    SessionStart (a handler with async)

These skills refer to files outside their own directory, which are not in the agent:
  superpowers:executing-plans              SKILL.md:245                   ../requesting-code-review/code-reviewer.md
  superpowers:subagent-driven-development  references/final-review.md:14  ../../requesting-code-review/code-reviewer.md
  superpowers:writing-skills               SKILL.md:12                    ../using-superpowers/references/codex-tools.md
  superpowers:writing-skills               SKILL.md:12                    ../using-superpowers/references/gemini-tools.md
    Copy such a file into the skill, or name it by its path from the repository root.
```

:::

The command writes this table:

```toml
# pandra.toml
[plugins.superpowers]
git = "https://github.com/obra/superpowers"
tag = "v7.0.2"
exclude-skills = ["test-driven-development"]
```

The agent takes every skill the plugin has at the locked revision, except those in `exclude-skills`. A skill the plugin adds later arrives with the next `pandra lock --upgrade`, and a skill it drops leaves the agent then. To take only some skills, list them in `skills` instead, as `skills = ["brainstorming", "writing-plans"]`. A skill the plugin adds later is then not taken, and `pandra lock --upgrade` lists it as `not taken, new since the previous pin`. A `[plugins.<name>]` table has either `skills` or `exclude-skills`, never both.

On a terminal, `pandra add --plugin` lists the plugin's skills, and you uncheck the ones to leave out with Space; a skill the table leaves out, or whose name the agent already uses, starts unchecked. Elsewhere, nothing is asked: `--exclude-skill` writes `exclude-skills`, and `--skill` writes `skills`. Both flags are repeatable, cannot be given together, and replace a list of the other kind in the table.

Pandra leaves out the plugin's other parts, such as commands and MCP servers, because they exist on one harness only or start commands the agent does not declare, and the hooks it cannot run the same way on every harness, such as superpowers' hook, whose handler sets keys beside its command, such as `async` and `shell`. It lists them, each MCP server with the command it runs or the URL it connects to, so you can add a server the agent needs with `pandra add --mcp`. A skill that uses files outside its own directory, such as `${CLAUDE_PLUGIN_ROOT}/scripts/`, does not find them, and Pandra lists those uses with the [skill's other links](#skills). Pandra reads [Agent Plugins](https://agent-plugins.org/) plugins and Claude Code plugins.

Each skill keeps the plugin's name as its namespace, shown as `superpowers:brainstorming`. Claude Code, Codex, and Antigravity CLI present it under that name, while Pi, which has no namespaces, gets `brainstorming` ([what every harness gets](../harnesses/README.md#what-every-harness-gets)). So that an agent runs on every harness, its skill names must be unique, whatever their namespace. `pandra add --plugin` finds a clash before it writes anything and, when it can, shows the command that leaves the clashing skill out. Two skills with one name fail `pandra lock` and `pandra build`:

```text
error: two skills are named `test-driven-development`
  test-driven-development               from [skills.test-driven-development] (pandra.toml:9)
  superpowers:test-driven-development   from [plugins.superpowers] (pandra.toml:14)

An agent's skill names must be unique, so that the agent runs on harnesses without skill namespaces.

To leave it out of superpowers, change that table in pandra.toml to:
  [plugins.superpowers]
  git = "https://github.com/obra/superpowers"
  tag = "v7.0.2"
  exclude-skills = ["test-driven-development"]
```

`pandra add --plugin` names the plugin as `Plugin superpowers 7.0.2 (tag v7.0.2, commit 22f0b463e7a5)`. The `7.0.2` in it is the version that the plugin's manifest declares at the pinned commit, and the tag and the commit in parentheses are what Pandra pinned. The version need not match a tag of the repository, and Pandra never uses it to choose a revision. A plugin on its default branch shows the last release's version until the next release, so pin the tag to take the release itself. To move the plugin, add it again with another ref, or run `pandra lock --upgrade --plugin superpowers` for a plugin that follows a branch, or a tag that its publisher moved. Both print the change, with the skills it added, changed, and removed.

## MCP servers

Each `[mcp-servers.<name>]` table is one MCP server, and `<name>` is the name the harness sees. So that people can check what a server is before they run your agent, every server is one of these: an entry of the [MCP Registry](https://registry.modelcontextprotocol.io), the official catalog of MCP servers; a published npm, PyPI, or OCI package with an exact version; a remote URL; or a [bundled server](#bundled-servers), whose code the agent carries in a directory of the project. An agent cannot declare a server that runs any other program. `pandra add --mcp` selects the form by the prefix:

| Input | Form |
| --- | --- |
| `pandra add --mcp io.github.github/github-mcp-server[@<version>]` | An MCP Registry entry, which declares its own inputs. |
| `pandra add --mcp npm:<package>[@<version>]` | An npm package, run with `npx`. |
| `pandra add --mcp pypi:<package>[@<version>]` | A PyPI package, run with `uvx`. |
| `pandra add --mcp oci:<image>:<tag>` or `oci:<image>@sha256:<digest>` | An OCI image, run with `docker`. The tag is an exact SemVer version, such as `1.0.0`. |
| `pandra add --mcp https://search.example.com/mcp --name search` | A remote server. |
| `pandra add --mcp ./notes.mcpb` | An MCP Bundle file, converted into a [bundled server](#bundled-servers). |

To find a server's full name in the MCP Registry:

```sh
pandra search --mcp github
```

On a terminal, it prints the matches with each description shortened to fit; in this sample, `...` stands for rows left out:

```text
✓ Fetched MCP Registry servers matching github · 0.7s
NAME                                VERSION  METHODS    DESCRIPTION
io.github.github/github-mcp-server  2.3.0    remote     Connect AI assistants to GitHub - ...
locker.github/catalog               1.1.1    remote     Find open-source GitHub projects by task, ...
...
More servers match; narrow the term or raise --limit.
To add one:
  pandra add --mcp NAME
```

The order does not vouch for a server, so check its namespace before you add it. `pandra add --mcp github`, a word without `/`, searches too: on a terminal it lets you pick from the matches, and elsewhere it fails with `mcp_server_not_named` and lists them.

```sh
pandra add --mcp io.github.github/github-mcp-server
```

```text
Method: remote, https://api.githubcopilot.com/mcp/ (requests go to api.githubcopilot.com), the only supported method
  Unsupported: oci ghcr.io/github/github-mcp-server (runtime arguments are not supported; secret input `token` is used in an argument)
Added `[mcp-servers.github]` to pandra.toml and updated pandra.lock.
  pinned MCP server github from io.github.github/github-mcp-server 2.3.0
```

`pandra add --mcp` fills in what you leave out:

- **Version**: the newest exact version. A package that only a private registry holds needs its exact version, and a user who has not configured that registry can get a public package of the same name ([package servers and their registries](../reference/network.md#package-servers-and-their-registries)).
- **Table name**: the identifier's last segment without affixes such as `mcp` and `server` (`github-mcp-server` becomes `github`). A URL ending in `/mcp` needs `--name`.
- **Method**: when a registry entry offers several supported ways to run the server, `pandra add` asks which is the default; without a terminal, choose one with `--method`.

Adding a server that `pandra.toml` already has, by the same registry name, package, or URL, updates its table in place and prints the change as a diff, the old value on a `-` line and the new one on a `+` line. For a server added at `1.3.0`, `pandra add --mcp io.github.github/github-mcp-server` prints (output abridged; the newest version you get differs):

```text
Updated `[mcp-servers.github]`
    source   io.github.github/github-mcp-server
  - version  1.3.0
  + version  1.4.0
Updated pandra.lock
```

A registry entry declares its inputs, so when a package is also in the MCP Registry, add its registry entry. For a package or a remote URL, write `args`, `env`, `headers`, and `inputs` in the table yourself:

```toml
# pandra.toml
[mcp-servers.time]
package = "pypi"
name = "mcp-server-time"
version = "2026.8.18"
args = ["--local-timezone={timezone}"]

[mcp-servers.time.inputs.timezone]
description = "IANA time zone name"
default = "UTC"

[mcp-servers.search]
url = "https://search.example.com/mcp"

[mcp-servers.search.headers]
Authorization = "Bearer {token}"

[mcp-servers.search.inputs.token]
description = "Search API token"
secret = true
required = true
```

- An input takes `description`, `required`, `secret`, `default` (not with `secret`), `choices`, and `format` (`string`, `number`, `boolean`, or `filepath`). For a registry entry, you can set an input's `description`, or the `default` of one that is not secret, but you cannot add inputs.
- `{name}` refers to an input in the server's `args`, `env`, `url`, or `headers`. Write a flag and its value as one argument, as in `"--local-timezone={timezone}"`, so that both are left out when an optional input has no value.
- A [secret](../secrets/README.md) input can appear only in `env` and `headers`, never in arguments or URLs.
- `${WORKSPACE}` stands for the session's workspace in arguments and environment variables. `pandra build` refuses it in a remote's URL and headers, and inside an input's `default` it stays literal text.
- `required = true` marks a server the agent cannot do its job without: a headless run in which it does not connect fails before the prompt is sent ([servers that do not connect](../reference/troubleshooting.md#an-mcp-server-did-not-connect)).
- A package server's `env` cannot set a variable that its runner reads as configuration, such as `NODE_OPTIONS` for `npx` or `UV_INDEX_URL` for `uvx`, because it could run a command that the server's identity does not show. `pandra build` refuses such a server.

The example agent [spec-checker](https://github.com/pandra-io/pandra/tree/main/examples/spec-checker) is a finished agent that declares the inputs of a package server: Notion's npm package, which is not in the MCP Registry, gets a required secret input in `env.NOTION_TOKEN`.

Whoever runs your agent supplies the input values in their own configuration ([MCP servers](../mcp-servers/README.md)).

### Bundled servers

A server that nobody published can still be part of your agent: put its files in a directory of the project and declare it with `runtime`, `path`, and `entry`:

```toml
# pandra.toml
[mcp-servers.notes]
runtime = "node"
path = "servers/notes"
entry = "dist/index.js"
args = ["--root", "${SERVER_ROOT}"]
env.NOTES_TOKEN = "{token}"

[mcp-servers.notes.inputs.token]
description = "Notes API token"
secret = true
required = true
```

- `runtime` is `node`, `uv`, or `binary`. A `uv` server needs `pyproject.toml` and `uv.lock` at the top of its directory, and a `binary` entry is an executable built for the machine that runs the agent.
- `entry` is relative to `path`, and `${SERVER_ROOT}` in `args` and `env` stands for the server's directory. Inputs work as for a package server, except that they take no `choices`.
- Pandra installs nothing for a `node` server: bundle it into one file with esbuild or a similar bundler, or ship its `node_modules`. uv installs a `uv` server's dependencies on its first start.
- `pandra build` packs the files of the directory that Git does not ignore, and fails when that leaves out `entry`. If `.gitignore` lists the build output, such as `dist/`, remove that line or add the files with `git add -f`.
- The server's files are read-only while it runs, so it keeps its state elsewhere, such as in the workspace.

When the server's code changes, whoever runs the new revision from your agent's source approves the agent again ([when Pandra asks again](../run/trust.md#when-pandra-asks-again)) and, if they allowed the server to receive their values, allows it again ([allowing servers](../mcp-servers/allowing.md#when-pandra-asks-again)). A run of the project directory asks neither, so you can edit the code and run it again. Each package file is approved on its own, so a new one asks whether or not its servers changed.

To convert an [MCP Bundle](https://github.com/modelcontextprotocol/mcpb), a `.mcpb` file, into a bundled server:

```sh
pandra add --mcp ./notes.mcpb
```

It extracts the files into `servers/notes/`, writes the table, and prints each input it renamed to a name Pandra accepts, such as `configPath` to `config_path`. To update the server, run the command again with the new bundle: it lists the files it added, changed, and removed.

## Environment variables

Declare the environment variables your agent relies on. A declaration has no value: values come only from the user's configuration and environment variables.

```toml
# pandra.toml
[env.GITHUB_REPOSITORY]
required = true
description = "Repository to review, as owner/name"

[env.SENTRY_TOKEN]
secret = true
description = "Token for reading Sentry issues"
```

A `required` variable fails the run when it has no value, and an empty value counts as a value. A `secret` one is redacted in output and must come from the user's configuration or environment variables. The `description` appears in errors and in `pandra agent inspect`. A build refuses names that Pandra or a harness sets in every run, such as `PANDRA_BIN` or anything under `CLAUDE_*`. Users set values with `pandra config set` ([environment variables for agents](../configure/agent-settings.md#environment-variables-for-agents)).
