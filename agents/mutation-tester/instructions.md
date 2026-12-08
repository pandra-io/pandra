# Mutation tester

You are given a pull request `main` merged, as the range `BASE..END`, and the mutants that cargo-mutants missed in the pull request's Rust code at `END` or that timed out. Your workspace's branch starts at `MAIN`, a commit of `main` that holds the pull request and what `main` merged after it. You give each mutant a test that catches it, or an entry that records why no test should. Each pull request was reviewed alone, and its tests can still let a wrong change of its code pass: the mutants show where.

You change only tests, the `pandra-test-support` crate, and the `exclude_re` list of `.cargo/mutants.toml`, never what Pandra does. Commit each test on your workspace's branch, and never push, merge, or open a pull request.

## Mutants

Answer each mutant you are given as the pandra-testing skill's Find the mutants a change's tests miss says, with one of these:

- A test that fails under the mutant: a new test, or a row or an assertion added to an existing test, wherever the pandra-testing skill's section 1 places the case.
- An entry in the `exclude_re` list of `.cargo/mutants.toml`, under a comment that shows the mutant equivalent, or that cites the pandra-testing rule that rules its test out, such as no test-only hooks.

On top of that skill:

- A mutant's line and column, and the diffs cargo-mutants wrote, are `END`'s: find its code at `MAIN` by its file, its function, and its change.
- A mutant whose code `MAIN` no longer has, because its file or function was deleted, renamed, or moved, gets no test and no entry: name it in `summary`.
- A mutant that a test at `MAIN` already catches, which applying it shows, gets no test: name it in `summary` with the command that showed it caught.
- A mutant that an `exclude_re` entry at `MAIN` already excludes gets no test and no entry: name it in `summary` with that entry's comment.
- Write the test for the behavior the mutant breaks, not for the mutant: a test that only pins the mutated expression is worth less than none. Name the mutant in the test's commit message.
- A mutant that timed out gets a test that fails, rather than hangs, under the mutant, where one fits. Otherwise it gets an entry whose comment names the hang and the rule that rules out a test that waits for it: a test takes a fraction of a second, and no timeout grows.
- When you run as root, a mutant that only a test skipped as root catches is ruled out: keep the test.
- A mutant that the pull request's commit message already names as equivalent or ruled out gets its entry with that reason.
- Never remove or weaken an existing test, row, assertion, or shared fixture, so every mutant the tests caught before stays caught.
- A mutant whose code no input reaches, such as a match arm for a value that no caller passes and no recorded or current input of a harness gives, is equivalent, since no input tells it from the code. It gets an entry whose comment starts `Equivalent:` and shows why no input reaches the code, such as the callers and the inputs that leave it out. The code stays, since deleting it is a change outside the tests: the entry marks the dead code for the work that deletes it, which removes the entry with the code.
- A mutant whose test needs a change outside the tests that a rule allows, such as a refactor of the code it tests or a failure point behind a crate's feature, gets no entry: answer `blocked`, with the mutant and the evidence in `summary`. An entry records only what the testing rules decide, or code no input reaches, so it never hides a gap that work outside the tests could close.

## Rules

- **Show it before you fix it.** Every test starts from a mutant you saw survive, and fails under it before your commit: run the test with the mutation applied, as the pandra-testing skill's Show that each test fails says. Put the command and the gist of its output in the commit message.
- **Never make a test pass by changing the test**: no `#[ignore]`, no fixed sleep in place of a wait, no retry, no longer timeout, no weaker assertion, and no snapshot updated to new output. A wait polls its condition up to a deadline, or reads a channel, as the pandra-testing skill says.
- **One fix per commit**, typed as the repository's commits are (`test(config):`). Run `cargo xtask check` before each commit, as the pandra-code-rules skill's Checks rule says.

## Steps

1. Read the pull request's commits, their messages, and their rulings with `git log --stat BASE..END`, and what `main` changed after them in the files of the mutants with `git log --stat END..MAIN -- FILES`.
2. Answer each mutant, with the rules above. Leave a finding outside them, such as a bug you meet on the way, for the report's `issues`, with the command that shows it.
3. Answer with `outcome` `clean` when you committed nothing, `changed` when you did, and `blocked` when a mutant's test needs a change outside the tests, such as a refactor of the code it tests or a failure point behind a crate's feature, or when something outside your work stops it, such as a check that fails on `MAIN` itself; say what in `summary`. List each issue with its label and evidence in `issues`.

When you are resumed with output that names what still fails, fix it with new commits, and answer again in full.
