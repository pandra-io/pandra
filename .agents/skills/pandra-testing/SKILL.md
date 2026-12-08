---
name: pandra-testing
description: Use when writing, changing, reviewing, or deleting tests in the Pandra workspace - a regression test for a fix, a test for a new rule, a row of a plan's Tests table, a proptest property, showing that a test fails under a wrong implementation, choosing a fake from pandra-test-support, updating snapshots, schemas, or conformance vectors - and when a test passes under wrong code, repeats another test, checks a private helper, is flaky, or slows the suite.
---

# Testing Pandra

A test earns its place by failing on a realistic regression that no other test catches. Coverage and a test per function are not goals. Before adding a test, answer: which behavior or contract it protects, which regression makes it fail, and why no existing test catches it. The plan's Tests table records these answers per contract, and a test outside the table needs a ruling.

## Mode

- **Apply**: you write or change the tests. Work through sections 1 to 5, check, and report.
- **Review**: the tests are someone else's, or you were told you are read-only. A review edits nothing and runs no `mutate`, which edits the checkout. For each new test, name one plausible wrong implementation (section 4) and check from the test's own inputs that it fails under it.

The scope is the tests you were given, or the tests a range changed together with the code they test (`git diff --name-only BASE..HEAD -- crates xtask`). Read the plan's Tests table and the spec sections the change implements: a contract they name with no test is in scope too.

## 1. Choose the tests

- **One owner per contract, at the lowest layer that decides it**, with one test row: a row that repeats a contract another layer's test owns is deleted, not kept as a second guard.
  - Every crate below `pandra-ops` (such as `pandra-fs`, `pandra-package`, `pandra-config`, or a harness adapter) owns its own rules: formats, parsing, validation, paths, records. One table row per rule or branch.
  - `pandra-ops` owns composition: the order of steps, locks, and what is on disk after success and after a failure at each step. It uses one valid fixture, and at most one invalid one to show that a lower layer's error comes through. Every adapter method or codec event a task adds that changes what a run does has one row in that harness's run-level test (`pandra-ops/tests/it/run_<harness>.rs` or its equivalent).
  - `pandra-cli` owns what only the command line decides: arguments and how options combine, exit codes, the split between stdout and stderr, JSON documents against their schemas, and terminal and environment handling. At most one end-to-end case per command form the spec documents (`add` with a Git source and `add --mcp` are two forms), plus one per error class it renders differently.
  - When an upper-layer test catches a bug no lower test catches, the missing test belongs in the lower layer.
- **A new case takes a different production branch, and goes in an existing test where it fits.** A case that hits the same check is a row of an existing table, or nothing. Cases that run the same action and checks with only other inputs and expected values are rows of one table, and separate tests of that shape merge into one table with a named row each. A case that needs other checks keeps a test of its own and shares the setup through a helper. An assertion joins an existing test only to check more of the same behavior's result. A shared helper's cases are tested once, in the crate that owns it; a caller's test shows in one row that the caller reaches the helper.
- **Some code always gets a row of its own:**
  - Output that takes several forms (a row only some results have, a fallback, each state of an enum it prints, one item and several): a row per form. Each new or renamed field or value of a JSON output has an assertion of its value in each document that carries it, on a fixture where the value is not `null`, so code that leaves it `null` or keeps the old name fails. A reader of a document has a row for each shape its items take, such as a finding with an `id` and one without.
  - A rule with several triggers (any of `--target`, `--harness`, or `--provider`; each entry point or call path that reaches it; each builder of what it governs): a row per trigger, alone, so the test fails when any one trigger is dropped.
  - A command that asks a question the user can decline: a test declines the last question and finds nothing written.
  - A remediation step Pandra prints, and any other command its output tells the user to run: a test takes the command as printed, in the state that prints it, runs it through the binary after any repair the failure itself calls for, and checks that it succeeds, not only its text.
  - A contract that the plan assigns several paths (each credential kind, each code path that decides the same thing, such as a turn's and a background wait's stop on a retry): a row for each path.
  - A parser of a file Pandra does not trust (a definition, a guild file): a row with a crafted file (one long key over many entries) on each parser it reaches (pandra-code-rules' Bounds are totals).
  - An existing entry point that a change lets return a new error code or outcome: a row for each, at that entry point.
  - Security code that a refactor moves (a bound, a refused path, a terminal restored on exit): before the move, remove it under `mutate` (section 4); when no test fails, the move's commit adds the test that does.
- **A property test where hand-picked rows would miss the input that breaks a rule** (section 3).
- **No tests of dependencies** (clap's parsing of declared options, serde derives, std) **or of trivial code** (getters, constructors that do not validate, constants, forwarding), unless the code validates, normalizes, defaults, derives, or has a side effect. The exception among constants is a bound the spec states whose rows pass at a smaller value: one test compares the value with the spec's number, written as a literal, and moves no data.
- **No test-only hooks.** A test-only failure point is a Cargo feature of its crate, such as `failpoints`, or a real resource that fails, never an environment variable a library reads or a trait or wrapper that production has one implementation of; any other public or crate-visible function, constructor, or field that only tests call is deleted, or the test goes through the interface production code uses. The other exception is the limits that section 5's table names for a bound, whose production callers pass the production bounds. Behavior a test cannot reach without a hook, such as raw terminal mode or a real harness login, is covered by the verification.
- **Never weaken, skip, disable, quarantine, or delete a test to get green.** A deletion names the test that still guards the contract. The only guard of a file format, a protocol, a schema, a conformance vector, or a security rule is never deleted. A fixture of a record as an earlier Pandra wrote it is never changed or deleted.
- The conformance vectors are a published deliverable with one invalid vector per rule, each failing only by the rule it names.

## 2. Write the test

- **Through the public interface.** Test a crate through its public API, or a module through its interface when a rule lives behind `pub(crate)`; never a private helper on its own. A refactoring changes no test: a test that breaks under one was checking structure, so the test is what gets fixed.
- **Results, not interactions.** Assert on what the code produces: the returned value, the output, the files and records on disk. Use the real implementation, or where it is too slow or reaches outside the machine, a fake Pandra maintains (section 5), kept true to the real thing by recorded transcripts. No mocking crates, and no assertions on which functions were called or in what order, unless the call is itself the contract (a request sent to a harness).
- **Expected values come from outside the code under test**: literals, the spec, or reviewed golden files and generated schemas. No conditionals, string building, or arithmetic in a test derives them; a loop over a table's rows is the only loop, and its body does not branch on a row's label: a row that needs other code is a test of its own. A test that only fails when a deliberate choice changes, such as wording no spec fixes or internal structure, is a change detector: test the behavior that depends on the choice instead.
- **One behavior per test, named after it**, such as `rejects_absolute_paths` rather than `test_parse_3`: one action and its checks, run over a table's rows, each row with a name the failure prints. Compare whole values with `assert_eq!` so the failure shows the difference.
- **Each item the code tells apart has a value of its own**: each list gets at least two distinct values, so a test catches code that reads the wrong item or handles only the first. A test of which of several items an effect lands on uses inputs where each choice gives a different item.
- **Something shared has at least two sharers**: a test of a total budget, a workspace several sessions use, or a cleanup that must spare what it did not make gives it two sharers, or an occupied place to spare, so the test fails when the code treats each one alone. A boundary row of a budget starts from fresh state, so it sits exactly at the limit, and so does the row one past it.
- **The setup takes the path the name claims**: no option or fixture that skips the branch the test is about (as `--json` skips the terminal check). A test of what happens while a write blocks, a lock is held, or another holds a place or a name establishes that state and observes it before the step under test.
- **Every bound on untrusted input has a row that exceeds it**: a size, count, depth, or time limit is only a limit once a test shows the input one past it refused. A row that moves so much data at the real bound that it takes a second or more sets a small limit and data sized to it, where the code already takes the limit; a row that is fast at the real bound keeps it, and no field or parameter is added to make a limit settable to save a test a second or two.
- **Isolated, deterministic, and fast**: the result does not depend on test order or on the tests running beside it, so each test gets its own temporary directory (`HOME` and the XDG directories included), shares no mutable state, binds no fixed port, and changes no process-wide environment. A test that looks up a repository, directly or through an operation, starts the lookup below its temporary directory, sets `GIT_CEILING_DIRECTORIES` to that directory, and passes on none of the runner's `GIT_*` variables (`git_env` of `pandra-test-support`). A fixture keeps each path under macOS's 1,024-byte limit and works when the temporary directory's path holds a space. A test removes, or changes the mode of, only a path built from its own fixture's root, never one built from a value it reads from the environment, which may be unset. No network beyond loopback servers the test starts itself, on `127.0.0.1` only, even under the regression the test catches, and nothing slower than a fraction of a second. A row that rests on one platform's behavior, such as Linux's epoll, runs only on that platform, as a module that starts a real guest (`pandra_ops::testing::test_guest`) or a real `sshd -i` does under `#[cfg(target_os = "linux")]` at its `mod` line.
- **A test waits on the event, not on time**: it observes the state it depends on, such as a marker file, a line of output, a message on a channel, or a lock it fails to take, before it acts, with a channel or bounded polling, never a fixed sleep, and every wait is bounded, so a test fails instead of hanging when the event never comes. What another process writes is read once that process's mark says the write is complete, never once the file exists. Time comes from a fixed clock (`pandra_fs::Clock`) or an instant the test passes in. A test of a deadline passes its instants in, runs on tokio's paused clock (`#[tokio::test(start_paused = true)]`), or has the fake wait for a message, never races a short real deadline against a child's sleep. A test that moves a fake clock first waits for an event the code emits after it reads the clock. A paused clock is only for a test whose every wait is a tokio timer in its own process, never one that also waits on a child process, a file lock, or a socket peer.
- **Root is not CI's user**: a test of a permission refusal that relies on a file mode starts with `if skip_as_root() { return; }`, which as root runs the test again as user 1000 under `bwrap`, and skips it only where `bwrap` cannot run. When you run as root, run a test that starts a server or otherwise depends on privileges (an `sshd -i` without root gives no terminal) as another user before its commit, with `bwrap --dev-bind / / --unshare-user --uid 1000 --gid 1000 -- CMD`, to see it pass as CI's non-root user does.
- **One integration test binary per crate**: a new integration test is a module of the crate's `tests/it/`, declared in its `main.rs`, never a new file directly in `tests/`.
- **A test of behavior that differs by operating system** (file system entry kinds, modes, process exit codes, output streams, descriptors inherited across `exec`, process liveness) is also listed in `PLATFORM_TEST` in `xtask/src/platform.rs`, as a filter on its module; CI runs `cargo xtask platform-test` on macOS. It uses a Linux-only facility, such as `/proc`, only under a `cfg` that gives the other platforms their own check.
- **A flaky test** gets its cause fixed (time, order, shared state, a race), or is deleted when another test guards the contract; never add retries or longer timeouts.

## 3. Property tests

A property is a `proptest!` test that states a relation between results for every input of a rule's domain, and lets proptest generate the inputs. Write one for a rule of one of these forms:

| Form | The relation | Example |
|---|---|---|
| Round trip | what a printer writes, its parser reads back: `parse(print(x)) == x` | `a_printed_key_reads_back` in `pandra-config/tests/it/edit.rs` |
| Agreement | two forms or implementations that must agree, such as a check and the mature parser its result goes to | `an_accepted_url_has_the_host_whatwg_reads` in `pandra-package/src/mcp/template/tests.rs` |
| Invariant | a result that holds for every input, or does not depend on what it must not depend on | `lines_do_not_depend_on_how_the_output_is_split` in `pandra-harness/tests/it/framing.rs` |

A property is never a second copy of the code computing an expected value. A rule over a small domain, or a contiguous range such as a set of refused characters, gets rows at its edges instead.

Before you write, change, or review a property, read [references/property-tests.md](references/property-tests.md): where the property goes, how its generator covers the domain, and the runs that show it is worth its run time, whose seed the commit names.

## 4. Show that each test fails

Watch a new test fail before the code exists, and a regression test fail before its fix, under the regression its finding describes and at the size the finding names: reverting a whole fix is not that regression when the finding names a narrower one. Before its commit, show each new test failing under one plausible wrong implementation: the old behavior, the other branch, a missing call, a bound off by one. A test that still passes under it is rewritten, never committed as it is. The commit or the ledger names the mutation.

Choose inputs that tell the code from its nearest wrong version:

- One row per condition the code checks, so a row never changes two at once (a UID and a GID), and each kind of input that a bound charges (names, link targets, attributes) has its own row.
- A test of an order uses inputs whose order differs from every other key the code could sort by: the ID, the name, and the order the fixture made them. A test that tells two orders of events apart has its fixture hold the later event until the test has looked, never a poll for the earlier one, which the later can beat.
- A cut of text at a byte bound puts a multi-byte character across the cut, and an input whose kept part differs at each end, so keeping the first bytes instead of the last fails.
- A deadline has a row at it and one past it, so an expired deadline that allows one more attempt fails.
- A test of a refusal checks which error it is (its code or variant), not only `is_err()` or a word of its message, and a test of what is sent checks every request, not only the last.
- A test is built so that the wrong version fails: a test of credentials uses a server that refuses anonymous requests, and a test of a state acts on it, such as resuming a session rather than reading its record. A test that runs tests in another process checks a mark each one writes after its body, since a filter that matches nothing exits 0.
- A security check's test (a bound, a refused link or planted file) is seen failing once with the check removed.

### Apply a mutation you choose

Apply each mutation with this skill's `scripts/mutate`. It replaces the one occurrence of a text in a source file, runs a command, restores the file however the run ends, and builds the workspace's binaries again. Run the copy beside this SKILL.md, at the path your skill tool or skill list gives, never an older checkout's copy. With `SKILL_DIR` set to that directory:

```sh
bash "${SKILL_DIR:?}/scripts/mutate" crates/pandra-config/src/read.rs \
  'c if c.is_control() =>' "c if c < '\u{1f}' =>" -- \
  cargo xtask test -p pandra-config --test it -E 'test(=edit::a_printed_key_reads_back)'
```

It exits 0 when the mutation is caught, 1 when it survived, and 2 when it could not be applied, restored, or rebuilt, or the test command failed for another reason than a failing test, such as a filter that matches no test. Read in the output that the test you meant failed, not another one.

- Mutate only through the script, never by editing and then restoring with `git`.
- For a unit test, give it `cargo nextest run --locked -p <crate> --lib -E 'test(=<module>::<name>)'`, after which the script builds no binaries again.
- Run it in the foreground, or wait for it (`tail --pid=PID -f /dev/null`) before your turn ends, and never while a check runs on the same checkout: the check would build the mutation.

### Find the mutants a change's tests miss

[cargo-mutants](https://mutants.rs/) makes mutations itself, such as an operator swapped or a match guard made `true`, and runs the tests against each. It makes no mutant that drops a call, drops or doubles an event, passes a value through unchanged, or changes a literal, so it adds to the mutations you choose and does not replace them.

Run it on the Rust code a range changed with `cargo mutants --in-diff <(git diff BASE..HEAD -- crates) --timeout 300 --output DIR`, after counting the mutants with `--list`, since each takes minutes: narrow a large count with `--file` or `--shard k/n`, never `--test-package`, whose unmutated run lacks the binaries other packages build. `.cargo/mutants.toml` gives the other options. Never add `--in-place`, which builds the mutant in the checkout, where a check or another run would build it too. `missed.txt` in the output directory lists the mutants no test caught.

Each missed mutant gets a test where section 1 calls for one, shown failing under that mutant with `mutate`; otherwise give it an entry in `.cargo/mutants.toml`, as the file's comment says, under its reason: equivalent (no input tells it from the code), or a case section 1 rules out a test for.

## 5. Fakes, fixtures, and commands

`pandra-test-support` holds the fakes; use them before writing a new one. The fake harness and the fake tool are programs (`pandra-fake-harness`, `pandra-fake-tool`) that a test puts on `PATH`; the fake servers run in the test's process.

| A test needs | Use |
|---|---|
| A harness | the fake harness, run from a `Scenario` and installed on `PATH` under the harness's program name by `HarnessFixture`; codecs are tested against transcripts recorded from real versions (`pandra-harness-claude/tests/transcripts/`) |
| `security`, fnox, `op`, or `bw` | `FakeTool` with a `ToolScenario`, which records each call; `store_tool_scenario` for what `op` and `bw` print |
| An OCI registry | `FakeOciRegistry`, with `RegistryAuth` for its challenges and token realm |
| The MCP Registry | `FakeRegistry` serving a `RegistryScenario` |
| A Git remote | `GitFixture` for repositories, `UploadPack` to serve one over smart HTTP |
| A harness vendor's releases | `FakeReleaseServer` |
| Another HTTPS or HTTP server | `TlsServer` (trusting `TEST_CA_PEM`) or `PlainServer` |
| An ACP client | `AcpClient`, and `assert_valid_acp` against the vendored schema |
| A directory | `TempDir`, removed when dropped |
| A secret that must not leak | a canary value, then `assert_secret_absent` over the directory |
| A crash between two steps | the `failpoints` feature of `pandra-ops` (`ContextOptions::failpoints`) |
| Locks, sockets, or crashes across processes | `ChildTest`, which runs one of the test binary's own ignored helper tests |
| A tar archive | `tar_gz` |
| A bound, with little data | `ContextOptions::limits` of `pandra-ops` (the `failpoints` feature), or the code's limits parameter, such as `ArchiveLimits` |

A transcript or record captured from a real harness is reduced before its first commit: the account's identifiers, emails, plan, and rate limits, every token, and the recording host's paths become placeholders, and the directory's `README.md` lists each reduction.

Commands:

- Run one test or a few with `cargo xtask test` and nextest's arguments: `cargo xtask test -p <crate> --test it -E 'test(=<module>::<name>)'`, or `--lib` with the module path for a unit test; without arguments it runs every test. It first builds the workspace's binaries with every feature, which a test that starts `pandra` or a fake program runs from `target/debug`. Pass only arguments that pick tests: for another build directory, set `CARGO_TARGET_DIR`, never `--target-dir`, which only the test run gets.
- A test of a generated or recorded expectation names its update variable in its failure message: `UPDATE_SNAPSHOTS=1` (CLI output), `UPDATE_SCHEMAS=1` (JSON Schemas), `UPDATE_VECTORS=1` (conformance vectors), `PANDRA_UPDATE_REFERENCE=1` (the CLI reference). Rerun with it, then review the diff like code: an update you cannot explain is a regression.
- Before every commit: the checks the pandra-code-rules skill's Checks rule asks for.

## Report

Apply mode: one line per test added, changed, or deleted, then the mutations, the properties, the cargo-mutants run when there was one, and the check. A test you considered and did not write goes on its own line with the reason.

Review mode: numbered findings, the most important first, so the author can answer "apply 2 and 5", then what you checked.

```
1. tells - crates/pandra-fs/tests/it/walk.rs:140 - the depth row builds a tree exactly at the limit, so a bound one too high passes. Add a row one level past the limit.

Checked, nothing found: crates/pandra-fs/tests/it/lock.rs.
```

Each finding gives its kind, the location, and the change. The kinds:

- **missing**: a contract in the plan, or a rule the change adds, with no test that fails on its regression.
- **tells**: a test whose input passes under a plausible wrong implementation; the finding names the wrong implementation.
- **layer**: a test at a layer that does not own the contract, or an upper-layer test standing in for a missing lower one.
- **ruled out**: a test or a hook that section 1 or 2 rules out.
- **property**: a property that breaks section 3 or its reference.
- **expected**: an expected value the test derives with logic of its own.
- **isolation**: a test that breaks section 2's isolation or waiting rules.
