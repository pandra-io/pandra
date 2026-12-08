# Run one agent on Claude Code and Codex

Run the example agent `changelog`, `github.com/pandra-io/pandra/examples/changelog`, on Claude Code with a strong model by default, and compare it with Codex now and then. It writes the changelog entry for the commits since the last tag of the repository you run it in, so run its commands from inside a repository. You end with three targets, a default, one agent that overrides it, and a flag that switches harness for one run.

## 1. Define the targets

A target names a harness and, optionally, a model:

```sh
pandra config target set claude --harness claude-code
pandra config target set claude-opus --harness claude-code \
    --model claude-opus-5-5
pandra config target set codex --harness codex
```

## 2. Pull the agent

Pull the agent and approve it once ([what to check first](../run/trust.md)). An agent's settings need the agent in the store, so pull it before you choose its target:

```sh
pandra pull github.com/pandra-io/pandra/examples/changelog
pandra agent trust github.com/pandra-io/pandra/examples/changelog
```

## 3. Choose the defaults

`pandra config target use claude` makes `claude` the default target, which every agent uses unless its own settings name another. The second command gives this agent its own target, `claude-opus`:

```sh
pandra config target use claude
pandra config target use claude-opus --agent github.com/pandra-io/pandra/examples/changelog
```

Together, the commands write these tables:

```toml
# ~/.config/pandra/config.toml
[defaults]
target = "claude"

[targets.claude]
harness = "claude-code"

[targets.claude-opus]
harness = "claude-code"
model = "claude-opus-5-5"

[targets.codex]
harness = "codex"

[agents."github.com/pandra-io/pandra/examples/changelog"]
target = "claude-opus"
```

[Learn more about targets →](../configure/targets.md#targets)

## 4. Run it

Check with `--dry-run` which harness and model a run would use:

```sh
pandra run github.com/pandra-io/pandra/examples/changelog --dry-run
```

```text
Run plan for github.com/pandra-io/pandra/examples/changelog (nothing was started)

Agent       github.com/pandra-io/pandra/examples/changelog (sha256:0e6663c327ae)  approved 2026-12-07
Harness     claude-code                                 target claude-opus
Backend     host
Target      claude-opus                                 agent settings
Model       claude-opus-5-5                             target claude-opus
...
Ready to run.
```

The agent's own target, `claude-opus`, wins over the default. Run it, with Claude Code's existing login. The agent's prompt is the task, so the command needs no `--prompt`:

```sh
pandra run github.com/pandra-io/pandra/examples/changelog > claude.md
```

## 5. Compare it on Codex

`--target` picks another target for one run:

```sh
pandra run github.com/pandra-io/pandra/examples/changelog --target codex > codex.md
```

Pandra reuses the login Codex already has ([Codex](../harnesses/codex.md)). If Codex is not installed, a run without a terminal fails before anything starts, and `--dry-run` shows the problem and the fix:

```text
Would not start (1 problem):
  codex is not installed
    To install it:
      pandra harness install codex
```

Before starting, Pandra also checks that the harness can provide what the run needs, such as a server's transport, and fails instead of running a degraded agent.

[Learn more about choosing the harness and model →](../harnesses/choosing.md)
