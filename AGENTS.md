# Pandra: notes for coding agents

Pandra is written in Rust, and the specification is the authority on its behavior. The specification, the design documents, the plans, and deferred work are kept in the maintainers' private repository; outside it, the user documentation under `docs/` and the tests show how Pandra behaves.

Pandra is developed by the agents in [`agents/`](agents/README.md), which carry the rules every change follows and the development policies. Before developing Pandra, read the pandra-develop skill (`.agents/skills/pandra-develop/SKILL.md`): it says how a main session calls them.

## Branches and pull requests

- `main` holds the merged work. Other sessions push to it, so merge `origin/main` into a branch when the branch needs what landed there, and always before its pull request is merged. Keep both sides' intent in conflicts, and run the check of the pandra-code-rules skill's Checks rule on the merge.
- Name a branch you push for its work, such as `feat/<work>` or `fix/<topic>`, and cut it from `main`. Never push a branch under a name a tool generated, such as `claude/<words>`.
- Push branches and open draft pull requests into `main` without asking.
- CI runs only on demand: `gh workflow run ci.yml --ref <branch>`, or the same dispatch through the session's GitHub tools. Starting it again cancels the older run.
- The repository allows only squash merges, and GitHub deletes a merged branch. The pull request keeps the branch's own commits, which ledgers and rulings name by SHA: `git fetch origin pull/<number>/head` fetches them.

## Issues

Give every issue you open a type, exactly one priority label, and only those labels below that fit it:

- Type: `Bug` when Pandra does not do what its spec or documentation says, or a test fails at times; `Feature` for something Pandra does not do yet, such as a command, an option, or an output; `Task` for other work, such as a change to an agent's instructions, a skill, a quest, or a page, a measurement, or code to delete.
- Priority: `priority: high` when it fails a check or a quest now, makes one repeat a round, or breaks what users do with no way around it, so it is fixed next; `priority: medium` for a real cost with a way around it; `priority: low` for a rare case or a small effect.
- `flaky` for a test that fails at times, `reflect` for a skill, a rule, or a check to reconsider, and `mutants` or `tidy` for a run of that quest that failed or was blocked. `tidy` also marks a journey step that fails on `main`.

Add no other label: GitHub's API creates a label that an issue names when the repository has none of that name, and the type replaces the `bug`, `enhancement`, and `idea` labels.
