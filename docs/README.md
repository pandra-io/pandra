# Overview

Pandra is a toolkit for building, sharing and running AI agents.
With Pandra you *build* agents around the harness you already use and trust, *share* them with your team or anyone in the world, and let users *run* them on their own preferred harness.

Highlights:
- Agents as code - stored in Git, versioned, and tracked.
- Portable agents - share with your team, organization, or anyone in the world.
- Harness isolation - agents are separated from each other and from your personal setup.
- Vendor agnostic - works with your existing harness and model providers.
- Scriptable agents - headless mode and lifecycle controls for any automation.
- Production ready - deploy agents as container images, use GitOps and modern DevOps practices.
- Security minded - secrets management, microVM backend, network policies, and trust.
- Open by design - open source and builds on open standards.

## Pandra agents

Pandra does not replace your existing coding agent (like Claude Code, Codex, or Pi), it adds a layer of organization and management that is missing in those single-user tools.

Coding agents tend to accumulate rules, skills, memories, and MCP servers over time, and users tend to lose track of their own setup. All of this baggage shapes every step your agent makes, whether you want it or not.

With Pandra, you use lean, purposeful custom agents instead of a bloated mega-agent. Each agent runs in a dedicated environment, separately from other agents and from your own personal configurations, so agents remain true to their prescribed behavior and deliver consistent results anywhere and everywhere they run.

::: security
An agent runs as you and inherits your shell's environment variables, credentials included. Pandra asks before it runs someone else's agent, but it is not a sandbox: [security](reference/security.md) says what it protects and what it does not.
:::

## Next steps

Before you continue, make sure you install Pandra: [Installation](installation.md). Then follow the [Quickstart](quickstart.md).
