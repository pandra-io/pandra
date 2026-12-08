---
name: pandra-simplify-code
description: Use when simplifying Rust code in the Pandra workspace or looking for code and tests to delete - after finishing a task or a workstream, when cleaning up a workstream or reviewing it for code to delete, or when reviewing a change for duplication, needless abstraction or nesting, hand-written code std or an existing helper covers, features or edge cases the spec does not ask for, or redundant tests.
---

# Simplifying Pandra code

A refactoring changes how the code does something, never what it does; a behavior cut (see Less behavior) removes only what the spec does not ask for. Of two changes that work, prefer the one that deletes code. The measure is how fast a reader understands the result, not how few lines it has.

Pandra's standards are the pandra-code-rules skill, the pandra-scope skill (what Pandra builds, with the comparable tools), and the pandra-testing skill's test policy. Read them first. Where your skills include ponytail, also load it (full level) and apply the lean findings of ponytail-review; an agent without them applies this skill alone.

## Mode

- **Apply**: you own the change, or the step that sent you here tells you to edit. You edit, check, and report.
- **Review**: the change is someone else's, or you were told you are read-only. You edit nothing and report numbered findings, so the author can answer "apply 2 and 5".

## Scope

- Given a range `BASE..HEAD`: the Rust files it changed under `crates/` and `xtask/` (`git diff --name-only BASE..HEAD -- 'crates/**/*.rs' 'xtask/**/*.rs'`), within the crate or module you were given, if any.
- Given no range: the same, from `git merge-base HEAD origin/main` to the working tree.
- Given a plan: read its Interfaces and the spec sections it names. Without one, the specification is the authority on what is required.

Read code outside the scope only to find a helper to reuse or to see the callers. Edit only inside the scope; a change a finding needs outside it goes in the report for the implementer.

## Same behavior, less code

| Look for | Change |
|---|---|
| Code that std, a crate already in `Cargo.lock`, or a workspace helper already does (search before keeping it) | Call the existing one |
| The same logic twice in scope | One function; two copies that only look alike and would change for different reasons stay apart |
| A helper with one caller, a wrapper that only passes through, a trait with one implementation, a generic used with one type | Inline it, unless it names a concept the reader needs or the plan's Interfaces name it |
| Nesting | Early return, `?`, `let ... else`, a `match` instead of an `if` chain |
| A needless `clone`, `to_string`, or `collect`, a second pass over the same data, the same file or command read twice | Borrow, iterate once, read once |
| Code at the wrong layer: a harness's specifics in shared code, a feature's logic in a hub file | Move it to the adapter or the feature's module, as pandra-code-rules says |
| Dead code, `#[allow(dead_code)]`, an unused parameter, a comment that restates the code, a stale TODO | Delete it |

A simplification makes the code easier to read. A dense one-liner, a long combinator chain where a `for` or a `match` reads better, two concerns merged into one function, and renamed or reformatted code outside the change all make it harder, whatever lines they save.

What stays identical: results, exit codes, error codes, messages, JSON output, the files written, the order of checks and side effects (a refusal still comes before the first change), and the public items the plan's Interfaces name. A helper that replaces several copies does no more passes, copies, or allocations than each copy did: it takes what a caller already parsed, scanned, or holds, as a parameter, instead of reading it again. Tests, generated schemas, conformance vectors, and `docs/` are not edited by this kind of change. A test that breaks under it was checking structure: leave that change out and report the test.

## Less behavior

These change what the code does. Before calling something unrequired, look for it in the specification and the plan; a behavior a spec sentence asks for is not a finding.

- **Scope the spec does not ask for**: a feature, option, error variant, configuration key, or abstraction that the spec does not require and comparable tools (the pandra-scope skill) do not have. A simpler approach to a whole task belongs here too.
- **Rare cases, by who can cause them**: handling of a case an attacker can cause through input Pandra does not trust stays (the pandra-scope skill's Security), and missing handling is a finding for the review. Only a rare case no attacker can cause, such as cleaning up after Pandra itself runs out of memory, is a deletion candidate.
- **Tests and test hooks the test policy rules out** (its section 1, and the `ruled out` and `layer` findings of its review mode), deleted as that section says.

In apply mode, list each cut in the report.

## Check (apply mode)

Run the check as pandra-code-rules' Checks rule says, which starts with `cargo fmt --all`, and read its `exit=` line. Undo a change that makes the check fail.

## Report

Apply mode, one line per change, then the tests left alone, then the check:

```
crates/pandra-cli/src/run.rs: inlined resolve_target_inner into resolve_target (inline)
crates/pandra-fs/src/lock.rs: replaced the hand-written retry loop with pandra_fs::with_lock (reuse)
Cut: --legacy-format option, which the spec does not name (scope)
Left alone: run::tests::splits_args checks a private helper's structure
exit=0
```

Review mode, numbered findings ordered by the lines they save, then what you checked:

```
1. inline - crates/pandra-cli/src/run.rs:120-148 - resolve_target_inner has one caller; inline it.
   Safe because: same body, same errors. Saves ~10 lines.
2. test - crates/pandra-oci/tests/it/pull.rs:88 - rejects_bad_digest takes the same branch as rejects_short_digest.
   Still guarded by: rejects_short_digest. Saves ~20 lines.

Checked, nothing found: pandra-fs, the error mapping in pandra-cli.
```

A finding is a change you recommend. Something you considered and would keep goes under Checked, nothing found, with the reason. A finding you could not confirm (it needs a build you could not run) starts with `Unconfirmed:` and says what would confirm it.

Each finding gives its kind (reuse, std, merge, inline, flatten, efficiency, layer, dead, scope, rare case, test, simpler approach), the location, one sentence on the change, why it is safe (the behavior that stays the same, the test that still guards the contract, or why nothing needs the deleted code), and the rough lines saved.
