# Glossary

These are the terms Pandra's documentation and command output use. Definitions are short; the linked page explains each term.

## Building agents

- **agent**: the unit Pandra builds, shares, and runs: instructions, skills, and MCP servers that together perform a task. An agent is written as an agent definition and distributed as a package. "Agent" on its own never refers to a harness or to a session. The qualified term "ACP agent" keeps its ACP meaning: the endpoint that serves the protocol.
- **agent project** (or **project**): a directory that contains an agent definition file and the agent's local files. A repository can contain several agent projects. See [build an agent](build/README.md).
- **agent definition file** (or **agent definition**, or **definition**): the [`pandra.toml`](reference/pandra-toml.md) file of an agent project. It is Pandra's build input, the way a Dockerfile is Docker's build input.
- **component**: a logical part of an agent: its instructions, its prompt, a skill, a plugin, an MCP server, a hook, an environment variable declaration, or its base, which is a component of its own kind. Agent Plugins counts only skills and MCP servers as components. See [components](build/components.md).
- **base**: the one agent a definition builds on (`[base]`): the definition inherits everything the base's package has and replaces, adds, or leaves out parts. See [building on another agent](build/base.md).
- **plugin**: a bundle of skills that a definition takes whole and follows as a unit (`[plugins.<name>]`): an Agent Plugins plugin or a Claude Code plugin, of which Pandra takes only the skills and the hooks. See [plugins](build/components.md#plugins).
- **hook**: a command that the harness runs when something happens in a run, such as the agent being about to use a tool, which can stop it or give the agent more context (`[[hooks]]`, or a plugin's hooks). See [hooks](build/hooks.md).
- **namespace**: the name of the plugin a skill came with, recorded in the package. A harness with skill namespaces presents the skill as `<namespace>:<name>`; a skill name is used once in an agent whatever the namespace.
- **asset**: a file or directory that makes up a component. A skill usually consists of several assets.
- **instructions**: standing guidance for the agent, added to the harness's built-in instructions by default.
- **built-in instructions**: the system prompt that a harness gives its model in every session, such as Claude Code's guidance on its tools.
- **prompt**: input sent to a session. The agent's own prompt (`[prompt]`) is the task that its package supplies for a headless or TUI run, sent as the session's first message unless the run replaces it with `--prompt`. A question Pandra asks the user is a confirmation, not a prompt.
- **skill**: a directory in the Agent Skills format, containing a `SKILL.md` file. See [skills](build/components.md#skills).
- **MCP Registry**: a registry of MCP server metadata that serves the MCP Registry API, the official one at registry.modelcontextprotocol.io by default. Its entries follow the `server.json` format.
- **MCP server definition**: the description of how to start or reach an MCP server, either as an MCP Registry reference or as a Pandra-native definition. See [MCP servers](build/components.md#mcp-servers).
- **MCP input**: a value an MCP server definition needs from the user, such as an endpoint URL or a token, declared by the agent and supplied through the configuration. See [inputs](mcp-servers/allowing.md#inputs).
- **bundled server**: an MCP server whose code the agent carries in a directory of its project and its package, instead of naming a published package; Pandra runs it with the runtime the author names. See [bundled servers](build/components.md#bundled-servers).
- **runtime MCP server**: an MCP server that an ACP client adds to a session at run time.
- **replacement**: an MCP server definition in an MCP configuration that the user configuration swaps in for a packaged MCP server. See [replacing a server](mcp-servers/methods.md#replacing-a-server).
- **environment variable declaration**: an environment variable the agent expects to be set when it runs, declared without a value. See [environment variables](build/components.md#environment-variables).
- **dependency**: a component that the definition takes from an external source and pins in the lockfile.
- **external source**: a Git, HTTPS, or OCI source, or an MCP Registry entry. A local path is not one: its files are read at every build.
- **pin**: an exact revision, digest, or version recorded so that later commands use it: a dependency's entry in `pandra.lock`, a member's entry in `pandra-guild.lock`, a harness version that `pandra harness use` writes, or a reference that names a full commit or digest. To pin something is to record it.
- **source**: where a dependency or a package comes from: a local path, a Git repository, an HTTP URL, or an OCI reference.
- **resolution**: choosing the exact revision or digest of every dependency and recording it in the lockfile.
- **lockfile**: the generated [`pandra.lock`](reference/lockfile.md) file that records the result of resolution. See [the lockfile](build/packages.md#the-lockfile).
- **materialization**: fetching the locked dependencies and arranging their assets for packaging.
- **build**: producing a package from an agent project by materializing its dependencies according to the lockfile. See [building a package](build/packages.md#building-a-package).
- **guild**: the set of agents a repository works with, declared in its guild file so that everyone who works in it runs the same agents by the same names. See [your repository's agents](guilds/README.md).
- **guild file**: the [`pandra-guild.toml`](reference/pandra-guild-toml.md) file of a repository, usually at its root, that names the guild's members and the quest files of its quests, and declares its profiles; the members' pins are in [`pandra-guild.lock`](reference/guild-lockfile.md).
- **member**: an agent of a guild under a short name, such as `reviewer`, run with `pandra guild run`. A member name is not an identity: the member runs under its source's identity.
- **remote member**: a guild member from an OCI registry (`oci`) or a Git repository (`git`), which `pandra-guild.lock` pins and each person approves. See [kinds of member](guilds/members.md#kinds-of-member).
- **`path` member**: a guild member declared with `path` alone: an agent project in the repository, run from your checkout, which is not pinned and needs no approval. See [kinds of member](guilds/members.md#kinds-of-member).
- **profile**: a named choice of the harness, model, and effort of some members of a guild, declared in the guild file and applied only to a command that names it with `--profile` or `PANDRA_GUILD_PROFILE`. See [run members with a profile](guilds/running.md#run-members-with-a-profile).
- **quest**: an agent workflow that a guild's members carry out in turn, written in a quest file and started with `pandra quest run`: steps, each a turn of one member or a script, and checks, members or scripts that review a step's output and send it back until they approve. See [agent workflows](quests/README.md).
- **quest file**: the [`quest.toml`](reference/quest-toml.md) file of one quest, in the directory the guild file names with `path`, holding the quest's description and steps. See [writing steps](quests/steps.md).

## Packages and distribution

- **package**: the immutable, self-contained artifact that results from a build. It contains every component; MCP servers are included as definitions, and a bundled server's code with its definition. A package plays the role a container image plays for Docker. See [agent package](reference/agent-package.md).
- **package specification** (or **agent package specification**): the tool-neutral specification of the package format, separate from Pandra. See [agent package](reference/agent-package.md).
- **package manifest**: the file at the root of a package directory that describes the agent and its components, as defined by the package specification.
- **package directory**: the unpacked contents of a package, laid out as the package specification defines.
- **OCI manifest**: the OCI image manifest that wraps a package in a registry or a package file.
- **package digest**: the digest of a package's OCI manifest. It identifies the package.
- **package file**: a package stored as a single file, in the OCI image layout tar format.
- **reference**: the text that names a package to run or fetch: a local path, a Git reference, an OCI reference, a local name, an installed agent's name, or a digest. See [what you can run](run/starting.md#what-you-can-run).
- **Git reference**: a reference to an agent project in a Git repository, such as `github.com/acme/agents/reviewer@v1.2.0`, with an optional ref after the last `@`.
- **ref**: the branch, tag, or commit of a Git reference or of a Git source. A whole reference is never called a ref.
- **OCI reference**: a reference of the form `<registry>/<repository>:<tag>`, `<registry>/<repository>@<digest>`, or `<registry>/<repository>:<tag>@<digest>`. A tag or digest is required, except in the destination of `pandra push`, which takes the package's version as its tag. The repository alone is an agent identity, written with `oci://` when the registry is on `github.com`, `gitlab.com`, `bitbucket.org`, or `codeberg.org`, as in `oci://codeberg.org/acme/reviewer`.
- **tag**: the part of an OCI reference after the colon, such as `1.2.0` in `ghcr.io/acme/reviewer:1.2.0`, as in the OCI distribution specification.
- **local name**: the name, such as `reviewer`, of an agent that entered the store through `pandra build` or `pandra agent load`. An agent has one, and `--name` renames it. It is what `[agents."<name>"]` in the configuration matches for that agent.
- **installed agent**: a remote agent that `pandra pull` or `pandra run` installed. It runs by its name, the manifest `name` such as `reviewer`, when no local name has it and no other installed agent has it too. Your store keeps one installed reference for each agent identity, and installing another version replaces it. See [running a pulled agent](share/pulling.md#running-a-pulled-agent).
- **registry**: an OCI registry that stores packages. The MCP Registry is always named in full.
- **store**: the user's local collection of packages. Packages enter it through `pull`, `build`, `agent load`, a fetch during `run`, a `git` or `oci` base that `add` or `lock` fetches, and the guild commands that fetch pinned members. The store keeps a package while an installed reference, a local name, a lockfile's pin, or a session holds it; being in the store does not make a package approved. See [managing your store](share/pulling.md#managing-your-store).
- **build cache**: where `pandra run` keeps packages it built from local projects; entries stay while sessions use them and are not listed as stored packages.
- **confirmation**: a question Pandra asks the user interactively, such as the approval of a package.
- **approval**: the user's decision that a package which does not come from their own projects may run. It belongs to the agent identity of the package's source and covers later revisions that add no MCP server, change none, pre-approve no tool in a skill's `allowed-tools` that the approved revision did not, add or change no hook, and change no file its hooks run; for a package file it covers one digest. See [trusting agents](run/trust.md).
- **approval summary**: what Pandra shows before a package is approved: its source, digest, description, skills, the tools each skill pre-approves with `allowed-tools`, what Pandra removed from skills, each hook with what it runs, what each MCP server runs or connects to with the verification state of its MCP Registry entry, and the secrets it requests.
- **remote agent**: an agent fetched from a Git repository or an OCI registry, which needs approval before it runs; an agent built from your own project does not.

## Running agents

- **harness**: the coding agent program that executes an agent, such as Claude Code, Codex, Pi, or Antigravity CLI. See [harnesses](harnesses/README.md).
- **host harness**: a harness found on the user's `PATH`.
- **managed harness**: a harness version that Pandra installed itself. See [which installation runs](harnesses/choosing.md#which-installation-runs).
- **harness adapter** (or **adapter**): the part of Pandra that translates a package and the configuration into harness configuration and launch parameters, and translates the harness's native protocol.
- **harness configuration**: the settings files and launch parameters an adapter generates for a harness.
- **harness home**: the directory a harness reads its configuration from and writes its state to, such as the directory `CLAUDE_CONFIG_DIR` or `CODEX_HOME` points to.
- **agent environment**: the immutable assets prepared for one agent environment identity and the writable harness homes built from them, like a Python virtual environment. The assets are shared by every session with that identity.
- **agent environment identity**: what determines whether sessions can share an agent environment: the package digest, the harness, and the settings that affect the harness home. Harness and adapter versions are not part of it.
- **session**: what running a package creates. A session is exactly one harness conversation; it refers to a workspace, keeps a record of its runs, remains after the process exits, and can be resumed or removed. It plays the role a container plays for Docker. See [sessions](run/workspaces.md#sessions).
- **session ID**: Pandra's identifier for a session.
- **session log**: what a session's agent did, run by run, as `pandra logs` shows it from the harness's own record of the conversation. See [see what an agent did](run/workspaces.md#see-what-an-agent-did).
- **session record**: Pandra's stored metadata for a session, including its package digest, agent environment, workspace, native conversation ID, lineage, and runs.
- **native conversation**: the harness's own conversation object (a Claude Code session, a Codex thread, a Pi session) that a session corresponds to.
- **native conversation ID**: the harness's identifier for a native conversation, recorded in the session record.
- **session lineage**: how a session relates to the session it came from: a successor (started with `/new` or `/clear`) or a fork (started with `/fork` or `/branch`).
- **ancestry**: how a session relates to the session whose run started it, when an agent runs Pandra. Unlike lineage, it records who started the session, not which conversation it continues.
- **turn**: one prompt to a session and the harness's work in response to it.
- **run**: one harness process that Pandra starts. A run in the TUI can move through several sessions; each session records the runs it took part in. See [starting a run](run/starting.md).
- **interaction mode**: how a run interacts with its user: headless, TUI, or ACP. See [headless, TUI, and ACP](run/starting.md#headless-tui-and-acp).
- **TUI**: the interaction mode that shows the harness's own interface on a terminal, chosen with `--tui` or when standard input and output are both a terminal.
- **console**: Pandra's own full-screen interface on a terminal, which `pandra` without a subcommand opens: it lists the sessions, the agents, and the parts of the configuration they use, and sets up, pulls, approves, runs, and removes them, and copies a selected value with `y`. A run the console starts in the harness's own interface is still a TUI run. See [the console](configure/console.md).
- **ACP**: the interaction mode in which an editor or another ACP client drives the run over the Agent Client Protocol, chosen with `--acp`.
- **headless**: the interaction mode without the harness's interface: a run sends its message, prints the answer, and exits, and its session can be resumed like any other. A run is headless with `--headless`. Without `--headless`, `--tui`, or `--acp`, it is headless when standard input or output is not a terminal, and also in the cases [headless, TUI, and ACP](run/starting.md#headless-tui-and-acp) lists, such as with `--json`.
- **detached run**: a headless run that `--detach` started and that keeps going after the command that started it has returned. `pandra session wait` waits for it and prints its answer. See [running in the background](run/background.md).
- **workspace**: the directory the agent works in. See [workspaces](run/workspaces.md#workspaces).
- **generated workspace**: a workspace Pandra creates (`--workspace new`, `--worktree`, or a quest) and removes with the last session or quest that refers to it, unless a worktree may still hold work.
- **answer**: the agent's final message in a headless run, which `pandra run` prints; `--output-schema` makes it a structured answer.
- **dry run**: `--dry-run`, which shows the run plan (what a run would use, and where each value comes from) without starting anything.
- **nested invocation** (or **nested run**): a `pandra` command that an agent runs inside a Pandra run. It never asks a question and never approves a package.
- **external workspace**: a workspace supplied by the user or an ACP client. Pandra never removes it.
- **execution backend** (or **backend**): where runs execute, such as the host or a sandboxed microVM.
- **microVM backend**: the execution backend that runs the harness and its MCP servers in a Linux microVM of the run's own. See [running in a microVM](run/vm.md).
- **guest**: the system inside a microVM and everything that runs in it.
- **base image**: the OCI image Pandra publishes as the root file system of microVMs, from which users build their own images.
- **VM disk**: the root disk of a microVM, created from an image for a session.
- **policy**: what a run may reach: its network rules, taken from the configuration's `policy` tables, the run's flags, and the approvals of its session. The microVM backend enforces it; the host backend does not.
- **network rules**: the destinations a run in a microVM may connect to: a network preset plus allowed destinations.
- **network preset**: a named set of destinations that network rules start from, such as `minimal` or `balanced`.
- **allowed destination**: a host name and port that a run in a microVM may connect to.
- **credential injection**: replacing a placeholder in a request from the guest with a credential that stays on the host.
- **destination approval**: allowing a refused destination from the host, with `pandra policy allow host`, while the run that was refused continues. See [allow a destination while the run goes on](run/vm.md#allow-a-destination-while-the-run-goes-on).

## Configuration and security

- **configuration**: the user's `config.toml`, or the file given with `--config-file`, together with `PANDRA_*` environment variables and flags. See [configuration](configure/README.md) and [`config.toml`](reference/config-toml.md).
- **effective configuration**: the configuration that applies to a run after all layers are merged, with the origin of each value.
- **assignment**: giving a value to an agent explicitly through the configuration: a target's credentials, an agent's environment variable, or an MCP configuration assigned to one of its servers. Pandra-managed secrets reach an agent only through assignments. See [giving secrets to agents](secrets/using.md).
- **agent identity** (or **identity**): the key under which the configuration and the store know an agent. It depends on how the agent is referenced (a Git URL, an OCI repository, a path, or a local name), never on its version. See [agent settings](configure/agent-settings.md).
- **value source**: where a configuration value that may be secret comes from: a literal or a logical secret, with an optional header template. A host environment variable is read through a logical secret.
- **agent settings**: the settings for one agent identity, in `[agents."<identity>"]` of the configuration. See [agent settings](configure/agent-settings.md).
- **harness settings**: the settings for every run of one harness, in `[harnesses.<name>]` of the configuration.
- **Pandra-level instructions** and **Pandra-level skills**: the `AGENTS.md` file and the skills under `skills/` that the user keeps beside the configuration file, which Pandra adds to the runs of the agents the configuration chooses, on every harness, without changing any package. They are distinct from the instructions a harness reads in the user's home without Pandra. See [instructions and skills](configure/instructions-and-skills.md).
- **target**: a named combination of harness, provider, model, and credentials in the configuration, selected by default or per agent. See [targets](configure/targets.md).
- **MCP configuration**: a named set of input values for an MCP server in the configuration, optionally with a method switch or a replacement server, which agents use by name. See [supplying values](mcp-servers/allowing.md#supplying-values).
- **allowed server**: the record of the MCP server identity that an agent's MCP configuration was allowed to be sent to; values are withheld when the server no longer matches. See [allowing servers](mcp-servers/allowing.md).
- **secret store**: an external store that holds secret values, such as 1Password, the OS keychain, or a cloud secret manager. See [secret stores](secrets/stores.md).
- **logical secret**: a secret declared by name in the configuration (`[secrets.<name>]`), with a source in a secret store, an environment variable, a file, or a command. Assignments refer to logical secrets. See [secrets](secrets/README.md).
- **permission mode**: how the harness handles permission checks: `auto` (the harness's automatic review, the default), `bypass` (no checks, enabled only by `--permission-mode bypass` or `permission-mode = "bypass"`), or `read-only` (the agent reads files and runs only what its harness counts as changing nothing; the harness denies the rest without asking). See [permissions](harnesses/permissions.md).
- **isolation**: keeping user-level and project-level harness configuration out of an agent's runs, and keeping the agent's components out of the user's configuration. Isolation is configuration isolation, not a security sandbox.
