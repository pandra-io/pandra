# Integrate with other tools

Pandra runs in CI, in a container image, and in an editor with the commands you use on a terminal. A CI step approves an agent pinned to a full commit and runs it, with the answer in a file:

```sh
pandra pull "$AGENT" && pandra agent trust "$AGENT"
pandra run "$AGENT" --harness claude-code > notes.md
```

- [Running in CI](ci.md): a GitHub Actions job that installs a pinned Pandra, approves a pinned agent, and runs it.
- [Container images](containers.md): prepare an agent while an image builds, so that the container runs it without fetching anything.
- [In an editor](editor.md): run an agent in an editor's agent panel, such as Zed's, over the Agent Client Protocol (ACP).
- [From an MCP client](mcp.md): let an AI agent such as Claude Code list, run, and wait for your agents through `pandra serve mcp`.

The non-interactive rules and the JSON output these rely on are under [Automate Pandra](../automate/README.md).
