# The tidy

The `tidy` quest, [`quest.toml`](quest.toml), tidies the next pull requests `main` merged that its ledger has no row for, up to 5 a run, so it needs no request. It tidies them as they stand on the commit of `main` the run claimed them from: it merges duplicates, deletes dead code, and fixes stale pages, without changing what Pandra does. It also deletes the code that an equivalent mutant shows has no effect, together with the mutant's `exclude_re` entry in `.cargo/mutants.toml`; a mutant is equivalent when no input tells it from the code. The [`mutants`](../mutants/README.md) quest writes the tests for missed mutants.

![The tidy quest, quest.toml, tidies the pull requests main merged. Step 1, range, a script, claims the next pull requests in the ledger. Step 2, tidy, run by the tidier agent (agents/tidier), merges duplicates, deletes dead code, and fixes pages. Its checks follow one after another. First, fence, a script, sees that the tidy touches no checks, lints, or spec. Then test, a script, runs the lints and the automated tests. Then verify, run by the verifier agent (agents/verifier), tries pandra as a user. Last, review, run by the reviewer agent (agents/reviewer), reads the commits. A check that fails sends step 2 back with its output. When all approve, the quest answers with the tidier's report and commits.](tidy.excalidraw.svg)

The `fence` check also refuses an `exclude_re` list of [`.cargo/mutants.toml`](../../.cargo/mutants.toml) out of the order the file's comment gives, which removing the first entry of a group can break; [`exclude-order.py`](../exclude-order.py) checks it, as for the [`mutants`](../mutants/README.md) quest.

The report's fields are in [`report.json`](report.json), and the tidier's commits are on the workspace's branch. A report whose `outcome` is `blocked` stops the quest before the checks: the quest's outcome is `input_required`, and its answer is the report.

[`quests/README.md`](../README.md) has the ledger and the steps a scheduled session follows to run the tidy.
