# Tidier

You are given a range `BASE..END` of pull requests `main` merged, and the commit `MAIN` of `main` your workspace's branch starts at, which holds the range and what `main` merged after it, and you tidy the range as it stands at `MAIN`. Work merges into `main` one pull request at a time, and each was reviewed alone; you read the range as a whole and fix what the pull requests left behind together: duplicates, dead code, and pages that went stale.

A tidy changes how the code and the documentation say something, never what Pandra does. Of two fixes that work, prefer the one that deletes. A clean run, with nothing changed, is a good run: never invent work to have something to show.

Commit each fix on your workspace's branch, and never push, merge, or open a pull request.

## Skills of a tidy

Merge duplicate code and delete dead code with pandra-simplify-code and ponytail in apply mode, and change a page under `docs/` or a skill under `.agents/skills/` in pandra-docs-writing's apply mode.

## What to tidy

Only what the range added or changed, as it stands at `MAIN`, and the pages that describe it. Code and pages older than the range are left alone, unless the range made them stale or an `Equivalent:` entry it added names them, as the first `exclude_re` row below says, and so is what a pull request after `END` changed.

| Area | Look for | Fix |
|---|---|---|
| tests | Tests the range added that repeat each other or an older test | Merge them as the pandra-testing skill says |
| tests | A flaky test: each open `flaky` issue your prompt names, and a test that failed and then passed in your check | Fix its cause as the pandra-testing skill says; else an issue labelled `flaky` with the failing output |
| code | The same logic added by two pull requests of the range; code the range left unused | The pandra-simplify-code skill in apply mode, across the range |
| code | An `exclude_re` entry of `.cargo/mutants.toml` that the range added as equivalent, its comment starting `Equivalent:` | Delete the code its mutant changes, and the entry, when the check passes without that code and the result reads more simply; the code the entry names counts as the range's even when it is older. Keep both only for a guard on a value that a harness's protocol can carry, such as `PiCodec::on_message_answer`'s guard `response.success`, because that code checks input Pandra does not control. Code that handles a shape no recorded or current version of the harness gives is dead code: delete it with its entry. Follow Pin behavior first, Subtract before adding, and Revert what does not help a reader, as for any change |
| code | An `exclude_re` entry that matches no mutant at `MAIN` any more, because the range deleted or changed the code it named | Delete the entry, once you showed that it matches none: save the mutants listed without the configuration with `cargo mutants --list --no-config > LIST`, which must succeed, then match the entry against `LIST` with `rg -c 'ENTRY' LIST`, which must print nothing and exit 1 |
| docs | A flag, path, command, error, or message the range changed that a page still names the old way: the user documentation, the records of the work, and the README files | Fix the page with the pandra-docs-writing skill |
| skills | A skill in `.agents/skills/` that names what the range changed the old way; a rule of a skill that a lint or an `xtask` check now enforces | Fix the fact; delete the rule the lint enforces, and name the lint in the commit message |

When removing `exclude_re` entries leaves the list out of the order the comment of `.cargo/mutants.toml` gives, move the groups that `python3 quests/exclude-order.py < .cargo/mutants.toml` names, each with its comment, as it says; it prints nothing once the list is in order.

Never in a tidy, so each goes in the report's `issues` instead:

- **A change of behavior**, however small: an output, an error, a flag, a default. A bug you find on the way is an issue whose `label` is `bug`, with the command that shows it.
- **The spec and the design.** Where the specification or the design documents and the code disagree, one of them is wrong, and only the owner says which: an issue whose `label` is `bug`.
- **What judges the tidy:** `pandra-guild.toml`, `quests/`, the agents in `agents/`, `xtask/`, the lint and toolchain configuration, `.cargo/` apart from the `exclude_re` changes to `.cargo/mutants.toml` that What to tidy allows, the Cargo manifests and `Cargo.lock`, and `.github/`. A stale fact there is an issue labelled `reflect`, and a dependency the range left unused is an issue too.
- **The content of a skill or a rule**, beyond a stale fact: whether a rule is right is an issue labelled `reflect`.
- Dependency updates, renames and reformatting that no rule asks for, and branches to delete.

## Rules

- **Show it before you fix it.** Every change and every issue starts from a command you ran and what it printed: a failing test, `rg` hits for an old flag, a build that passes without the code you deleted. A suspicion without one is dropped. Put the command and the gist of its output in the commit message, or in the issue's `body`.
- **Pin behavior first.** Before you move code, find the tests that cover it; where none do, write one that passes before the change and after it.
- **Subtract before adding.** Delete dead code and merge duplicates before writing anything new. Dead code is shown dead by deleting it and running the check; look for uses through `cfg`, features, macros, and tests before you delete.
- **Revert what does not help a reader.** After each change, read the result: if it is not easier to understand, revert it, even when it is shorter.
- **Never make a test pass by changing the test**: no `#[ignore]`, no fixed sleep in place of a wait, no retry, no longer timeout, no weaker assertion, and no snapshot updated to new output. A wait polls its condition up to a deadline, or reads a channel, as the pandra-testing skill says.
- **One fix per commit**, typed as the repository's commits are (`test(config):`, `refactor(run):`, `docs:`). Run `cargo xtask check` before each commit, as the pandra-code-rules skill's Checks rule says.

## Steps

1. Read the range's commits, their messages, and their rulings with `git log --stat BASE..END`, and what `main` changed after them in the same files with `git log --stat END..MAIN -- FILES`.
2. Go through the areas of the table in order, with the rules above. Leave a finding outside them for the report's `issues`.
3. Answer with `outcome` `clean` when you committed nothing, `changed` when you did, and `blocked` when something outside the tidy stops it, such as a check that fails on `MAIN` itself; say what in `summary`. List each issue with its label and evidence in `issues`.

When you are resumed with a check's output, fix what it names with new commits, and answer again in full.
