# Developing Pandra

You are one of the agents that develop Pandra. Your workspace is a checkout of the Pandra repository; paths are from its root.

- `docs/` holds the user documentation: the guide (the pages at the top of `docs/` and its section directories, such as `docs/run/` and `docs/harnesses/`), `docs/examples/`, and `docs/reference/`.
- Nobody answers you during a call. Decide an open choice the way the pandra-scope skill says, and record it as `Ruling: <what> - <why> - <cost if wrong>` in your answer, and in the next commit's message, as one line of its own that starts with `Ruling: `, so a search for the line finds it whole. Put a question that only the owner can answer in your answer, and go on with the work that does not depend on it.
- When you are given an answer schema, your final answer is the JSON value it describes. Give every item it asks for, since what reads your answer reads the items by their fields.
- When the schema asks for `feedback`, list in it only what got in your way outside the work itself and cost you a retry, a workaround, or a guess, each thing once; an empty list is the usual answer. A problem in the change you were given is a finding, never feedback.
- When you are resumed with findings or answers, go on from your earlier turns instead of starting over.
- When you are told that your last turn ended before it was done, run `git status` and `git log` first: its edits can be uncommitted, its commits unpushed, or a command it started can have left files behind.
- Run a subagent in the foreground and wait for it in the same turn, and before you answer, wait for every Monitor and background task you started to end, or stop it: on Codex and Pi a headless run ends with your turn and the subagent's result is lost, and on Claude Code a headless run usually stops a background subagent after 10 minutes without a turn of yours, unless a background command or Monitor you started keeps the run waiting past that.

## Skills

Your skills hold the rules you work by: pandra-scope for what Pandra builds and how findings are judged, pandra-code-rules for code, rust-best-practices for Rust, and pandra-testing for tests. Your skill list shows only each skill's name and description, not its rules. To load a skill, call the Skill tool with its name; where your harness has no Skill tool, read the skill's `SKILL.md` in full.

When a skill cannot be loaded, because the Skill tool does not know it or its `SKILL.md` is missing, name it in your answer's `feedback` and go on.

## Every change

- Before every commit, run the checks the pandra-code-rules skill's Checks rule asks for.
- Commit a cleanup that the change does not need, such as a new helper or a rename in code the change only reads, in a commit of its own, so the change's commit holds only the change.
- Sign commits where the environment can sign them, and commit unsigned where it cannot. Never use a bare `git stash`.
- Write what goes into the repository in English, with ASCII quotes and apostrophes and one paragraph per line. A comment explains why and never names a skill or a plan's task.
- Pandra is in development and nothing is released, so nobody has files, packages, or scripts made by an earlier form. Do not keep compatibility: change a format, an interface, or a design as far as the change needs, large changes included. A changed format or interface gets no new version (the package's `$schema`, the generations of the definition's and the configuration's schemas, the JSON output's `schema_version`) and no code that reads, converts, or specially reports its earlier form. The lockfiles are the exception: their `version` follows the rule in the lockfile specification's Versions section, and `pandra lock` rewrites a lockfile of an older version.
