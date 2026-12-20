<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/public/brand/pandra-logo-dark.svg">
    <img src="docs/public/brand/pandra-logo-light.svg" alt="Pandra" width="370" height="112">
  </picture>
</h1>

**Declarative, portable, and reproducible AI agents.**

Your coding agent setup has become a dumping ground for skills, rules, MCP servers, and hooks accumulated over time. <!-- hook, emotion -->
This baggage fills your agent's context window, degrades its performance and wastes your token budget. <!-- problem, FOMO -->
With Pandra you regain control over your agent by organizing its configuration as lean, purposeful agent packages. <!-- premise, confidence -->

Agent packages are defined in a *declarative* file which is locked to ensure *reproducibility*, and is *portable* across any coding agent. <!-- the 3 pillars -->
Pandra runs agents separately from your personal configuration, from repository configuration, and from other agents' configurations. <!-- FAQ -->
Organize and optimize your coding agent, share agents with your team, and build systems of agents with Pandra. <!-- use cases, inspiration -->

![68% initial token savings in case study [1]. 33.9% to 50.5% pass rate [2].](docs/public/infographic.svg)

Running a packaged agent is just one command with no additional setup:

```sh
pandra run github.com/pandra-io/pandra/examples/reviewer
```

**[Documentation](https://pandra.io/overview)** · [Installation](https://pandra.io/installation) · [Guides](https://pandra.io/guides/)

<a href="https://pandra.io/quickstart"><img src="https://media.pandra.io/out/demo-readme.gif?v=fc13a8391860dd23" alt="A terminal session. bat shows the reviewer agent's pandra.toml, and pandra run . asks which of the installed harnesses to use and starts the agent on Claude Code, the one picked and kept as the default. After git push, a teammate runs pandra run github.com/acme/reviewer --harness codex, approves the agent, and Codex's /mcp lists its MCP server."></a>

## Why Pandra

- **Organize agents**: One configuration file with every possible feature and tweak your agent ever needed is impossible to track and maintain. Splitting the bloated file into smaller portions around clear use cases is the only way to get hold of it.
- **Optimize agents**: The same configuration for every use case means loading everything always, while you already know that in most cases it is mostly irrelevant. Lean agents mean lean context which helps the model stay focused, consistent and efficient.
- **Share agents**: Create alignment across your team. Distribute agent packages that team members can use with their own coding agent, IDE, and toolchain. Distribution isn't enforced. The user is always in control.
- **Switch and mix agents**: Implement with Claude and review with Codex, or implement with Codex and review with Claude. Switch the underlying harness and model instantly while retaining the agent's definition and behavior.
- **From dev to production**: One tool for the entire agent lifecycle - on your laptop, in CI, and as a container in production.

## An agent is one file

This `pandra.toml` is a whole agent: a code reviewer with its own instructions, a skill from GitHub, and an MCP server from the Official MCP Registry:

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

---

[1] [Claude Code startup context measurements for headless workers](https://github.com/anthropics/claude-code/issues/116495)

[2] [SkillsBench, version 4](https://arxiv.org/abs/2602.12670v4)
