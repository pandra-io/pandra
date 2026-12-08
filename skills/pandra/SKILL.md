---
name: pandra
description: Use when part of a task could be handed to another AI agent that Pandra has installed, when several agents should work at once, when the user asks to run a Pandra agent, when a repository's guild has a quest for the task or the user asks to carry out, wait for, answer, or resume a quest, when creating or changing a Pandra agent (its pandra.toml, skills, MCP servers, plugins, or base) or locking, building, or publishing one, when the user asks you to change Pandra's configuration (its targets, harness settings, or an agent's settings), or when you want to change or report a problem in your own instructions or skills, or are asked which Pandra agent you are.
---

# Pandra

Pandra runs AI agents, which are packages of skills, instructions, and MCP servers, on a harness such as Claude Code, Codex, Pi, or Antigravity CLI, and builds them from a `pandra.toml`.

Read the one file in this skill's directory that matches your task:

| Task | Read |
|---|---|
| Run an agent and use its answer, check how it reached its answer, continue its session, or run several agents at once | [references/running.md](references/running.md) |
| Carry out a quest of a repository's guild, wait for it, read its steps' answers, answer or resume it, or message a running step | [references/quests.md](references/quests.md) |
| Create or change an agent: its `pandra.toml`, skills, MCP servers, plugins, or base; lock, build, try, or publish it | [references/creating.md](references/creating.md) |
| Change Pandra's configuration for the user: a target, a harness setting, an agent's settings, or anything else in `config.toml` | [references/configuring.md](references/configuring.md) |
| Find out which agent you are and where your instructions and skills come from, to change or report a problem in them or to answer a question about yourself | [references/yourself.md](references/yourself.md) |

## Every command

- Write the command as `"${PANDRA_BIN:-pandra}"`, with the quotes: inside a run that Pandra started, `PANDRA_BIN` names the Pandra that started you, with its configuration, and elsewhere the command falls back to `pandra` on `PATH`.
- Add `--no-interactive` to a command without `--json`, so that a command that would ask the user a question fails instead and its error lists the choices. With `--json`, and inside a run that Pandra started, Pandra never asks.
- Never pass `--yes`: it answers confirmations that are the user's.
- When a command fails, follow its error's `remediation` steps in order.
- Some steps are the user's alone: approving a package (`agent trust` or `guild trust`), giving a secret's value, allowing an MCP server to receive values, signing in to a registry (`auth login`), and publishing an agent (`push`). A remediation marks them with `needs_user: true`. Tell the user the command and what it does, and never run it yourself.
- A command's options, defaults, and examples are in `"${PANDRA_BIN:-pandra}" COMMAND --help`, and the files below hold only what its help does not give. `"${PANDRA_BIN:-pandra}" schema NAME` prints a JSON Schema, such as `agent-definition` for `pandra.toml` and `config` for `config.toml`. The full reference is under `docs/reference/` in Pandra's repository, at the tag of the version that `"${PANDRA_BIN:-pandra}" version` prints: `cli.md` for the commands, `pandra-toml.md` for `pandra.toml`, and `config-toml.md` for `config.toml`.

## Inside a VM

You run inside a virtual machine when `PANDRA_GUEST` is `1`. There run only `pandra skill` without `--harness` and `pandra version`: you cannot start other agents through Pandra, `pandra skill --harness` fails with `nested_refused`, and every other command fails with `not_available_in_vm`.

- Never try to allow a network destination yourself. When a lookup or a connection fails for a host the task needs, tell the user which host you need and why, and that `pandra policy list` on their machine shows the command that allows it. Try again after they allowed it.
