# Why Pandra

Pandra makes AI agents as easy to build, share, and run as software packages. As uv is one tool that manages a Python project and runs it, Pandra is one tool for an agent's whole life: it defines the agent in a project file, locks what it depends on, publishes it as a package, and runs it. The [design principles](design-principles.md) say what kind of tool it is.

## Agents as code

You define an agent in a single project file, with its instructions, its prompt, and the skills and MCP servers it depends on, then lock them and build a self-contained package. Agents then behave like any other software: review changes in Git, pin exact versions, and know precisely what an agent contains.

## Share agents as packages

Everything that defines an agent travels in its package, so handing the agent to a teammate, a CI job, or the public means handing over one package. Everyone who runs it gets the same instructions, skills, and MCP servers, so two people on the same harness and model no longer get different results because their setups differ. Agents move through Git repositories and OCI registries, the registries that already hold container images, and `pull` and `push` use the logins you already have. You share agents privately, within an organization, or publicly, without new infrastructure.

## Run any agent instantly

`pandra run github.com/acme/reviewer` starts an agent straight from a Git repository, an OCI registry, or a local directory, with no setup beyond the harness you already use. Pandra tells you before starting if the agent needs anything else, such as a runner for one of its MCP servers. Trying an agent is as easy as reading about it, and every setting remains available when you need it.

## An environment of its own

Each agent gets an agent environment: the assets and harness home that Pandra prepares just for that agent. The agent's skills and MCP servers never land in your user-level or project-level harness configuration, and your own skills, plugins, and settings stay out of the agent. So you can keep an agent for each purpose instead of one setup with every `AGENTS.md`, skill, and MCP server you use, and each run's context holds only what its purpose needs. [Context is a scarce resource](https://openai.com/index/harness-engineering/) for an agent, and context a task does not need can make its results worse. There is nothing to copy into a repository and nothing to undo afterwards, and agents behave the same on every machine. Where a harness always applies something, such as an organization's managed settings, Pandra documents it rather than hiding it. This is not a sandbox: an agent still runs as you, on your machine.

## Bring your own harness

The harness you already use runs the agent, so building one takes no agent framework and no code. The same agent package runs on the harness you prefer, such as Claude Code, with the subscriptions and logins you already have. Authors write an agent once, and users run it with the harness they trust.

## Safe with untrusted agents

Running an agent is as powerful as running any program, so Pandra treats every agent as untrusted. It shows you what a remote agent contains before the first run and runs it only after you approve it, never runs agent code you did not explicitly invoke, never hands an agent the secrets it manages unless you assign them, and starts agents with the harness's safest automatic permission mode. You can try agents written by others while staying in control of what they can run and access. The rules are in [trusting agents](run/trust.md).

## Make it yours

You build on published agents: start from one someone else wrote and add your own skills, MCP servers, and instructions. The community shares good agents, and everyone tailors them to their own work.

## From laptop to production

The same package runs on your laptop, in CI, and in production. Pandra is made to fit into the build of a [container image](integrations/containers.md), so an image that runs your agent takes a few lines of its Dockerfile. You try an agent on your own machine with the harness you know, then automate it with the same package, without rewriting it for an agent framework.

## Built for humans and agents

Pandra is a scriptable, CLI-first tool for developers and for AI agents alike. Every command can produce machine-readable output and run without interactive confirmations, so agents discover, install, and run other agents as naturally as people do.

## Open by design

Pandra is open source and builds on open standards: OCI for distribution, Agent Skills for skills, the MCP Registry for MCP servers, and ACP for clients. Other tools and vendors can integrate with Pandra, to the benefit of the whole community.
