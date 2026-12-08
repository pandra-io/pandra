<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/public/brand/pandra-logo-dark.svg">
    <img src="docs/public/brand/pandra-logo-light.svg" alt="Pandra" width="370" height="112">
  </picture>
</h1>

**Declarative, portable, and reproducible AI agents.**

Pandra (pronounced "PAN-druh") makes it easy to build your own AI agents on the coding agent (harness) you already use, such as Claude Code or Codex, with no agent SDK. An agent is one file, `pandra.toml`, that holds the instructions you would write in `AGENTS.md`, along with its skills, MCP servers, and hooks. Pandra runs each agent with your login, in a configuration of its own that leaves your personal setup untouched. Push the file to Git, and anyone can run the same agent with one command, on the harness they prefer.

To run the code reviewer in this repository on the changes in your project:

```sh
pandra run github.com/pandra-io/pandra/examples/reviewer
```

**[Documentation](https://pandra.io/overview)** · [Installation](https://pandra.io/installation) · [Examples](https://pandra.io/examples/) · [Why Pandra](https://pandra.io/manifesto)

<a href="https://pandra.io/quickstart"><img src="https://media.pandra.io/out/demo-readme.gif?v=fc13a8391860dd23" alt="A terminal session. bat shows the reviewer agent's pandra.toml, and pandra run . asks which of the installed harnesses to use and starts the agent on Claude Code, the one picked and kept as the default. After git push, a teammate runs pandra run github.com/acme/reviewer --harness codex, approves the agent, and Codex's /mcp lists its MCP server."></a>

## Why Pandra

- **Same setup, consistent results**: the same harness and model still give different results when people's setups differ. Everyone who runs a Pandra agent gets the same setup, with none of their own mixed in.
- **Less context, better results**: a setup with every `AGENTS.md`, skill, and MCP server loads them all into every task, and context a task does not need can make its results worse ([OpenAI](https://openai.com/index/harness-engineering/), [Anthropic](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)). An agent for each purpose loads only what that purpose needs.
- **From laptop to production**: an agent builds into one package that runs the same on your laptop, in CI, and in a container, with the same instructions, skills, MCP servers, and hooks, at the same versions.

## An agent is one file

This `pandra.toml` is a whole agent: a code reviewer with its own instructions, a skill from GitHub, and an MCP server from the [MCP Registry](https://registry.modelcontextprotocol.io):

```toml
name = "reviewer"
version = "0.1.0"
description = "Reviews the changes in your workspace"

[[instructions]]
text = """
Review the uncommitted changes in the workspace, or the last commit if there are none.
Report the most severe problems first, each with its path:line and a suggested fix.
Never change files.
"""

[skills.ponytail-review]
git = "https://github.com/DietrichGebert/ponytail"
path = "skills/ponytail-review"
tag = "v5.3.3"

[mcp-servers.context7]
registry = "io.github.upstash/context7"
version = "4.9.7"
method = "remote"
```

`pandra init` starts a project, and `pandra add` writes the table of a skill or an MCP server and pins it in `pandra.lock`:

```sh
pandra init --name reviewer
pandra add github.com/DietrichGebert/ponytail/skills/ponytail-review@v5.3.3
pandra add --mcp io.github.upstash/context7
```

`pandra run .` starts the agent in your harness's own interface. It uses the harness you have installed, and if you have several, it asks which one the first time and can remember your answer. `--harness` picks another harness for one run:

```sh
pandra run .
pandra run . --harness codex
```

Push the project to Git, and anyone who can read the repository runs the same agent with one command. The first run shows them what the agent contains and asks them to approve it:

```sh
pandra run github.com/acme/reviewer
```

## Install

```sh
curl -fsSL https://pandra.io/install.sh | sh
```

Pandra is one binary for macOS and Linux, and for Windows through WSL2. You can also install it with Homebrew (`brew install pandra-io/tap/pandra`) or [in other ways](https://pandra.io/installation), such as from its container image.

## Features

- **Agents as code**: [stored in Git](https://pandra.io/build/), versioned, and pinned in `pandra.lock`.
- **Portable agents**: [share with your team](https://pandra.io/share/), your organization, or anyone in the world.
- **Harness isolation**: agents are [separated from each other](https://pandra.io/harnesses/) and from your personal setup.
- **Vendor agnostic**: works with [your harness](https://pandra.io/harnesses/) and [model provider](https://pandra.io/configure/targets), such as Claude Code or Codex.
- **Scriptable agents**: [headless mode](https://pandra.io/automate/) and [background runs](https://pandra.io/run/background) for scripts and CI.
- **Production ready**: [deploy agents as container images](https://pandra.io/integrations/containers) that start with everything in place.
- **Security minded**: [secrets management](https://pandra.io/secrets/), [microVM backend](https://pandra.io/run/vm), network policies, and [agent approval](https://pandra.io/run/trust).
- **Open by design**: open source, and built on [AGENTS.md](https://agents.md), [Agent Skills](https://agentskills.io), [MCP](https://modelcontextprotocol.io), [OCI](https://opencontainers.org), and [ACP](https://agentclientprotocol.com).

## Contributing

Pandra is developed by its own agents, with Pandra. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to set up a checkout and make a change. Report bugs and request features in [GitHub Issues](https://github.com/pandra-io/pandra/issues).

## License

[Apache-2.0](LICENSE)
