# Pandra's development agents

The agents in this directory develop Pandra. Each one is a Pandra agent definition: a `pandra.toml` that names its instructions and its skills. `pandra-guild.toml` at the repository root lists them as the members of a guild, so `pandra guild run <member>` runs one.

You do not call them one by one. A main session, the agent session the owner works with in the checkout, runs them as the [pandra-develop skill](../.agents/skills/pandra-develop/SKILL.md) says: it runs the planner and the plan's reviewers through the guild's `plan` quest, in `quests/plan/quest.toml`, the rest through the `develop` quest, in `quests/develop/quest.toml`, and a small change to documentation or instructions through the `docs` quest, in `quests/docs/quest.toml`. Each quest passes each agent's answer to the next and sends the work back until its checks approve. The main session brings the owner the questions the agents cannot decide and the approvals the pandra-develop skill names.

## The agents

| Agent | What it does | When it runs |
|---|---|---|
| `base` | Is not a member. It holds what every agent shares: how an agent answers and records its rulings, the rules every change follows, and the skills for scope, code rules, Rust, and tests. | Never. Every other agent extends it. |
| `planner` | Settles what the spec leaves open, writes the decisions into the specification and the design documents, and writes the plan. It changes no code. | As the `plan` quest's `plan` step: at the start of a piece of work, again in the same session for each round of the owner's answers, and each time the quest's checks send it back, up to three times before the quest stops for the owner. |
| `developer` | Implements one workstream of the plan, simplifies its own code, and fixes what the reviews find. It also closes the work: it updates the user documentation and the development plan and adds a rule only where a repeated finding or a feedback entry shows one missing. | In the `develop` quest: once for each workstream, once to close the work, and again each time the checks send it back. A small change that is not to documentation or instructions alone is one quest that implements and closes it. |
| `doc-writer` | Writes a small change to documentation or instructions and fixes what the review finds. It changes no code. | As the `docs` quest's `write` step, again in the same session for each round of the owner's answers, and each time the quest's checks send it back. |
| `reviewer` | Reviews a plan, a range of commits, or a change to the user documentation, and reports findings by the rule they break. It edits nothing. | As the `plan` quest's `plan-review` check and the `develop` quest's `review` check, twice each time: the second time as the member `second-reviewer`, which the profile `cross-review` runs on Codex, and which is the `plan-second-review` and `second-review` checks. It also runs as the member `doc-reviewer`, the `docs` quest's `review` check. |
| `verifier` | Drives the built `pandra` binary through the plan's scenarios and the journeys, the way a user would. It edits nothing. | As the `develop` quest's `verify` check, once `test` has passed, and again after each fix. |
| `security-auditor` | Runs the security-audit skill on the security units of one workstream. It edits nothing. | As the `develop` quest's `audit` check, beside the reviews, for a workstream whose plan lists security units. |
| `tidier` | Tidies the pull requests `main` merged: duplicates, dead code, and stale docs, without changing what Pandra does. It extends the developer with its own instructions in place of the developer's, and pushes nothing. | As the `tidy` quest's `tidy` step, which the main session does not run ([quests/tidy](../quests/tidy/README.md)). |
| `mutation-tester` | Writes tests for the mutants cargo-mutants missed in a pull request `main` merged, or records why a mutant needs none, changing only tests. It extends the developer with its own instructions in place of the developer's, and pushes nothing. | As the `mutants` quest's `write` step, which the main session does not run ([quests/mutants](../quests/mutants/README.md)). |

To see an agent's skills and instructions, run `pandra agent inspect ./agents/<name>` from the checkout.

## How the agents run

The repository's development skills live in `.agents/skills/`, which Codex, Pi, and Gemini CLI read. Claude Code reads `.claude/skills/`, which holds a relative symlink to each of them.

The main session runs each quest from the main checkout with the work's worktree as its workspace, and every agent answers in the shape of a schema in its quest's directory. In a quest, each step and check of a member is a session of that member, while `prepare`, `committed`, `test`, and `build` run as scripts, and a turn after a send-back resumes the same session, so the agent keeps what it already read. A quest whose member has questions for the owner stops before its checks, and goes on in the same sessions when the main session passes the owner's answers with `pandra quest resume --prompt`. The quests and their prompts are in `quests/plan/quest.toml`, `quests/develop/quest.toml`, and `quests/docs/quest.toml`.

The definitions do not choose a harness, a model, or an effort. Your configuration does, for each agent. To run the reviewer on a target named `opus-high`, run this from the checkout:

```bash
pandra config target use opus-high --agent ./agents/reviewer
```

The instructions leave the loading of skills to each member's `preload-skills` and to Pandra's [skill guide](../docs/configure/instructions-and-skills.md#have-the-agent-load-matching-skills), which a guild cannot turn on. On Claude Code and Pi, a run without the guide often skips a skill its task needs, so include `skill-guide` in `instruction-sources` in `[defaults]` of your configuration. `pandra config set` replaces the whole list, so also give the sources the list already holds, such as `pandra`:

```bash
pandra config set defaults.instruction-sources '["skill-guide", "pandra"]'
```

The member `second-reviewer` is the reviewer agent under a second name, so it runs where your configuration puts the reviewer, unless it is run with the guild's profile `cross-review`, which puts it on Codex:

```bash
pandra quest run plan --profile cross-review --prompt "..."
pandra quest run develop --profile cross-review --prompt "..."
```

For a single `pandra guild run`, `--target NAME` runs that call on another target.
