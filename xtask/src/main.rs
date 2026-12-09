//! Development commands for the workspace, run as `cargo xtask <command>` locally and in CI.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::{env, fs};

mod build_vm;
mod disk;
mod platform;
mod run_requests;
mod sign;
mod stores;
mod sweep;

use platform::PLATFORM_TEST;

/// The exit code for a missing or unknown subcommand.
const USAGE_EXIT_CODE: u8 = 2;

/// The usage text printed for a missing or unknown subcommand.
const USAGE: &str = "usage: cargo xtask <command>

commands:
  fmt            check formatting with rustfmt
  harness-names  fail on a harness name outside the adapter in pandra-ops, the CLI, and ACP
  pandra-steps   fail on a step of a command that reads the configuration not built from its words
  deferred-phrases fail on a development phase or a later release named in the crates' code
  file-lengths   fail on a .rs file over 1,000 lines before its tests
  lint-tables    fail when pandra-vm's lint tables differ from the workspace's in more than
                 unsafe_code
  run-requests   fail on a RunRequest struct expression without a base in pandra-ops' integration
                 tests
  clippy         run clippy with warnings denied
  doc            build rustdoc with warnings denied
  lint           run harness-names, pandra-steps, deferred-phrases, file-lengths, run-requests,
                 lint-tables, fmt, clippy, and doc
  shear          fail on a dependency no crate uses (cargo-shear)
  test           build the binaries and the tests, then run the workspace tests with cargo-nextest
                 and the doctests; with --timings, cargo also writes build timing reports to
                 target/cargo-timings/
  test ARGS...   build the binaries, then run with every feature only the tests that
                 cargo-nextest's ARGS select, such as `-p pandra-state --lib store::` or
                 `-p pandra-ops --test it -E 'test(=guild::sync::NAME)'`; ARGS pick tests,
                 and another build directory is set with CARGO_TARGET_DIR, not --target-dir,
                 which only the test run would read
  platform-test  build the binaries, then run only the tests that check operating-system behavior
  sign [PATH]    sign PATH, target/debug/pandra by default, ad hoc with the virtualization
                 entitlement of vm/entitlements.plist (macOS only)
  check          run lint, shear, then test
  build-vm [--release]
                 build pandra and its Linux guest (cargo-zigbuild) with the checkout's commit,
                 then sign pandra as sign does (macOS only); the build finds the guest itself
  stores         start the real secret stores (crates/pandra-secrets/tests/stores), run the
                 ignored tests of pandra-secrets against them, and stop them

a command that builds first removes the workspace crates' build output (cargo clean --workspace)
when less than 6 GiB is free on the disk of the build directory; test and check first remove the
directories (pandra-PID-N) that tests whose process is gone left in the temporary directory and
in /tmp, such as tests nextest killed at their timeout";

/// A cargo subcommand that is not part of the toolchain, with the version CI installs.
struct Tool {
    subcommand: &'static str,
    version: &'static str,
}

/// The tools the steps below run. CI installs the same versions (`.github/workflows/ci.yml`).
const TOOLS: &[Tool] = &[
    Tool {
        subcommand: "nextest",
        version: "0.9.149",
    },
    Tool {
        subcommand: "shear",
        version: "1.14.0",
    },
];

/// One child command: its arguments after `cargo`, and extra environment variables.
struct Step {
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
}

/// The formatting check, which fails on any file rustfmt would change.
const FMT: &[Step] = &[Step {
    args: &["fmt", "--all", "--check"],
    env: &[],
}];

/// Clippy over every target with every feature, then over the libraries and binaries with their
/// default features, which is what the binary is built from: without dev-dependencies, so
/// `pandra-protocol` is linted without its `schema` feature.
const CLIPPY: &[Step] = &[
    Step {
        args: &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        env: &[],
    },
    Step {
        args: &["clippy", "--workspace", "--locked", "--", "-D", "warnings"],
        env: &[],
    },
];

/// Rustdoc for every crate with every feature, with warnings such as broken links denied.
const DOC: &[Step] = &[Step {
    args: &[
        "doc",
        "--no-deps",
        "--workspace",
        "--all-features",
        "--locked",
    ],
    env: &[("RUSTDOCFLAGS", "-D warnings")],
}];

/// The workspace's binaries and test targets with every feature, built before any test runs.
///
/// Tests that start `pandra` or a fake program take whatever `target/debug` holds, so every
/// binary is built here, including those of crates without integration tests, which the test
/// build would leave stale. Building the test targets in the same run resolves the features with
/// the dev-dependencies once: `--bins` alone resolves them without, a second graph in which the
/// test build would compile the libraries again. Nextest then finds everything built.
const BUILD: &[Step] = &[Step {
    args: &[
        "build",
        "--workspace",
        "--all-features",
        "--locked",
        "--bins",
        "--tests",
    ],
    env: &[],
}];

/// The workspace's binaries with every feature, for `platform-test` and `test` with nextest's
/// arguments. The tests these run are built with other options (without `--all-features`, or for
/// the selected packages alone), so the workspace's test targets would be built for nothing.
const BUILD_BINS: &[Step] = &[Step {
    args: &[
        "build",
        "--workspace",
        "--all-features",
        "--locked",
        "--bins",
    ],
    env: &[],
}];

/// Dependencies that no crate uses, which cargo-shear finds from the code without compiling.
const SHEAR: &[Step] = &[Step {
    args: &["shear", "--locked", "--deny-warnings"],
    env: &[],
}];

/// Every test of the workspace with every feature, under nextest (`.config/nextest.toml`), then
/// the doctests, which nextest does not run.
const TEST: &[Step] = &[
    Step {
        args: &[
            "nextest",
            "run",
            "--workspace",
            "--all-features",
            "--locked",
        ],
        env: &[],
    },
    Step {
        args: &["test", "--doc", "--workspace", "--all-features", "--locked"],
        env: &[],
    },
];

/// The tests that the nextest arguments given to `test` select, with every feature.
const SELECTED_TEST: &[Step] = &[Step {
    args: &["nextest", "run", "--all-features", "--locked"],
    env: &[],
}];

/// The option of `test` that has cargo write an HTML report of where its build time went.
const TIMINGS: &str = "--timings";

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let command = args.next();
    let options: Vec<String> = args.collect();
    if command.as_deref() == Some("sign") && options.len() <= 1 {
        return exit(sign::sign(options.first().map(String::as_str)));
    }
    if command.as_deref() == Some("build-vm") {
        return exit(build_vm::build_vm(&options));
    }
    if command.as_deref() == Some("test") && !options.is_empty() && options != [TIMINGS] {
        return exit(test_selected(&options));
    }
    // The report must come from these very cargo runs: a separate build with other options or
    // another environment would be a different build.
    let extra: &[&str] = match (command.as_deref(), options.as_slice()) {
        (_, []) => &[],
        (Some("test"), [option]) if option == TIMINGS => &[TIMINGS],
        _ => {
            say(USAGE);
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    let groups: &[&[Step]] = match command.as_deref() {
        Some("fmt") => &[FMT],
        Some("clippy") => &[CLIPPY],
        Some("doc") => &[DOC],
        Some("harness-names") => return exit(harness_names()),
        Some("pandra-steps") => return exit(pandra_steps()),
        Some("deferred-phrases") => return exit(deferred_phrases()),
        Some("file-lengths") => return exit(file_lengths()),
        Some("lint-tables") => return exit(lint_tables()),
        Some("run-requests") => return exit(run_requests::run_requests()),
        Some("stores") => return exit(stores::stores()),
        Some("lint") => &[FMT, CLIPPY, DOC],
        Some("shear") => &[SHEAR],
        Some("test") => &[BUILD, TEST],
        Some("platform-test") => &[BUILD_BINS, PLATFORM_TEST],
        Some("check") => &[FMT, CLIPPY, DOC, SHEAR, BUILD, TEST],
        _ => {
            say(USAGE);
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    if matches!(command.as_deref(), Some("lint" | "check"))
        && let Err(code) = harness_names()
            .and_then(|()| pandra_steps())
            .and_then(|()| deferred_phrases())
            .and_then(|()| owner_rulings())
            .and_then(|()| server_rows())
            .and_then(|()| file_lengths())
            .and_then(|()| run_requests::run_requests())
            .and_then(|()| lint_tables())
    {
        return ExitCode::from(code);
    }
    if let Err(code) = require_tools(groups) {
        return ExitCode::from(code);
    }
    if matches!(command.as_deref(), Some("test" | "check")) {
        sweep_test_dirs();
    }
    // Every step but the formatting check and cargo-shear builds.
    if groups
        .iter()
        .copied()
        .flatten()
        .any(|step| !matches!(step.args.first(), Some(&("fmt" | "shear"))))
    {
        disk::make_room();
    }
    for step in groups.iter().copied().flatten() {
        if let Err(code) = run(step, extra) {
            return ExitCode::from(code);
        }
    }
    ExitCode::SUCCESS
}

/// Builds the binaries the tests start, then runs the tests that nextest's `filters` select.
fn test_selected(filters: &[String]) -> Result<(), u8> {
    require_tools(&[SELECTED_TEST])?;
    sweep_test_dirs();
    disk::make_room();
    let filters: Vec<&str> = filters.iter().map(String::as_str).collect();
    for step in BUILD_BINS {
        run(step, &[])?;
    }
    for step in SELECTED_TEST {
        run(step, &filters)?;
    }
    Ok(())
}

/// Removes the directories that killed tests left in the temporary directory and in `/tmp`,
/// before the free-space check, which counts the space they held.
fn sweep_test_dirs() {
    sweep::sweep(&[env::temp_dir(), PathBuf::from("/tmp")]);
}

/// The source trees where code may not name a harness: what differs by harness is a method or a
/// constant of the adapter.
const HARNESS_NAME_TREES: &[&str] = &[
    "crates/pandra-ops/src",
    "crates/pandra-cli/src",
    "crates/pandra-acp/src",
];

/// The file that registers the adapters, the one place in those trees that names them.
const HARNESS_REGISTRY: &str = "crates/pandra-ops/src/harness/registry.rs";

/// The examples `--help` shows, which are text for the user and decide nothing: like the user
/// guide, they name the harnesses a reader types.
const HELP_EXAMPLES: &[&str] = &[
    "crates/pandra-cli/src/help/examples.rs",
    "crates/pandra-cli/src/help/examples/config.rs",
];

/// Words that look like a harness name but are not one: the example version in the usage text of
/// `pandra harness`, the example name in the usage error of a command that takes `NAME`, and the
/// example variable in the question of a secret's source, which the spec gives.
const HARNESS_NAME_EXCEPTIONS: &[&str] = &[
    "such as claude-code@",
    "` takes NAME, such as claude-code",
    "(e.g. ANTHROPIC_API_KEY)",
];

/// Fails when a line of code in [`HARNESS_NAME_TREES`] names a harness (`claude` or `anthropic` in
/// any letter case) or compares a `HarnessKind` variant, outside the registry, the help's examples,
/// tests, and comments.
fn harness_names() -> Result<(), u8> {
    fail_on_lines(
        HARNESS_NAME_TREES,
        &[&[HARNESS_REGISTRY], HELP_EXAMPLES].concat(),
        |lines, index| names_a_harness(lines[index]),
        "harness names outside the adapter: move them behind the Adapter trait (the pandra-code-rules skill, \"Harness facts live in the adapter\")",
    )
}

/// Fails on a line of the crates' code, outside comments and tests, that names a development
/// phase (`phase` followed by a space and a digit) or a `later release`, in any letter case: a
/// message says what does not work and what the user can do, never when it changes.
fn deferred_phrases() -> Result<(), u8> {
    let trees = crate_sources()?;
    let trees: Vec<&str> = trees.iter().map(String::as_str).collect();
    fail_on_lines(
        &trees,
        &[],
        |lines, index| names_a_phase(lines[index]),
        "messages that name a development phase or a later release: say what does not work and what the user can do instead",
    )
}

/// The `src` directory of every crate, each from the workspace root.
fn crate_sources() -> Result<Vec<String>, u8> {
    let crates = workspace_root().join("crates");
    match fs::read_dir(&crates) {
        Ok(entries) => Ok(entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("src"))
            .filter(|src| src.is_dir())
            .filter_map(|src| {
                src.strip_prefix(workspace_root())
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .collect()),
        Err(error) => {
            say(&format!("xtask: cannot read crates: {error}"));
            Err(1)
        }
    }
}

/// The labels of a server's rows, which only the server block module writes.
const SERVER_ROW_LABELS: &[&str] = &[
    "Withheld:",
    "Server:",
    "Registry:",
    "URL:",
    "Command:",
    "Args:",
    "Method:",
    "Required:",
    "Methods:",
    "Inputs:",
    "Input:",
    "Secrets:",
    "Configuration:",
    "Allowed:",
];

/// The module that writes them.
const SERVER_BLOCK_FILE: &str = "crates/pandra-ops/src/server_block.rs";

/// The console's `Package` tab, which lays a server out for its pane rather than as the commands
/// print it, since the console shares the commands' documents and not their text.
const CONSOLE_PACKAGE_FILE: &str = "crates/pandra-console/src/screens/package.rs";

/// Lines that use such a label for something other than a server's row: a build's secrets,
/// `add --mcp`'s method line, and the input prompt's question for a command.
const SERVER_ROW_EXCEPTIONS: &[&str] = &[
    "(\"Secrets:\", &package.secrets)",
    "\"Method: {}, {} ({}), {how}\"",
    "(\"Command\", \"Command:\")",
];

/// Fails on a line of the crates' code, outside comments, tests, and the server block module,
/// that writes a label of a server's row at the start of a line of text, so every output shows
/// a server in the one layout that module builds.
fn server_rows() -> Result<(), u8> {
    let trees = crate_sources()?;
    let trees: Vec<&str> = trees.iter().map(String::as_str).collect();
    fail_on_lines(
        &trees,
        &[SERVER_BLOCK_FILE, CONSOLE_PACKAGE_FILE],
        |lines, index| server_row_label(lines[index]),
        "a server's row written outside the server block module: build it with pandra_ops::ServerRows and server_lines or section_text",
    )
}

/// Whether `line`, unless it is a comment or holds an exception, has a string literal one of
/// whose lines (split at `\n` escapes) starts, after spaces and format placeholders, with a
/// label of [`SERVER_ROW_LABELS`]. A literal is read on its source line alone, so a label inside
/// a string that spans several source lines is not seen.
fn server_row_label(line: &str) -> bool {
    if line.trim_start().starts_with("//")
        || SERVER_ROW_EXCEPTIONS
            .iter()
            .any(|exception| line.contains(exception))
    {
        return false;
    }
    string_literals(line)
        .flat_map(|literal| literal.split("\\n"))
        .any(|text| {
            let mut text = text.trim_start();
            // A placeholder such as `{indent}` or `{:6}` before the label only pads it.
            while let Some((_, rest)) = text.strip_prefix('{').and_then(|rest| rest.split_once('}'))
            {
                text = rest.trim_start();
            }
            SERVER_ROW_LABELS
                .iter()
                .any(|label| text.starts_with(label))
        })
}

/// Fails on a line of the Rust files under `crates/` and `xtask/`, tests included, that says who
/// decided something and when: `owner, ` followed by a year of this century and a `-`. A comment
/// states the rule or its reason, and the record of who decided it stays in `docs/`.
fn owner_rulings() -> Result<(), u8> {
    check_rust_files(
        &["crates", "xtask"],
        |_| false,
        |relative, text, found| {
            for (index, line) in text.lines().enumerate() {
                if names_an_owner_ruling(line) {
                    found.push(format!(
                        "{}:{}: {}",
                        relative.display(),
                        index + 1,
                        line.trim()
                    ));
                }
            }
        },
        "code that names who decided and when: state the rule or its reason, and keep the ruling in docs/",
    )
}

/// Whether `line` holds `owner, ` followed by `20`, two digits, and a `-`, as a dated ruling does.
fn names_an_owner_ruling(line: &str) -> bool {
    line.split("owner, 20").skip(1).any(|rest| {
        matches!(rest.as_bytes(), [a, b, b'-', ..] if a.is_ascii_digit() && b.is_ascii_digit())
    })
}

/// Whether `line`, unless it is a comment, contains `phase` followed by a space and a digit, or
/// `later release`, in any letter case.
fn names_a_phase(line: &str) -> bool {
    if line.trim_start().starts_with("//") {
        return false;
    }
    let lowered = line.to_ascii_lowercase();
    lowered.contains("later release")
        || lowered
            .split("phase ")
            .skip(1)
            .any(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// The tree whose remediation steps [`pandra_steps`] checks.
const PANDRA_STEP_TREES: &[&str] = &["crates/pandra-ops/src"];

/// The file that builds the first words, `pandra` and `--config-file FILE`, of every step that
/// runs a command reading the configuration.
const PANDRA_WORDS_FILE: &str = "crates/pandra-ops/src/remedy.rs";

/// The subcommands that never read the configuration, whose steps may start with a bare `pandra`
/// (a step built with `pandra_command` repeats `--config-file`, which they ignore). When
/// one of them starts reading it (calls `load`, `load_lenient`, or `config_path`), it leaves this
/// list and its steps take their first words from `pandra_words`. A command in
/// [`SUBCOMMANDS_READING_CONFIG`] is on it for every subcommand but those listed there.
const SUBCOMMANDS_WITHOUT_CONFIG: &[&str] = &[
    "schema", "ps", "session", "init", "lock", "pull", "push", "add", "remove", "auth", "system",
    "agent", "search",
];

/// The subcommands, of a command on [`SUBCOMMANDS_WITHOUT_CONFIG`], that read the configuration:
/// `agent list` and `agent load`, and `session run` and `session resume`, which run.
const SUBCOMMANDS_READING_CONFIG: &[(&str, &[&str])] = &[
    ("agent", &["list", "ls", "load"]),
    ("session", &["run", "resume"]),
];

/// Constants whose value is the word `pandra` but that name no command: the keychain service, the
/// skill's directory, the file of the guest Cargo builds, which a development build looks for, and
/// the guest's host name.
const PANDRA_NOT_A_COMMAND: &[&str] = &[
    "KEYCHAIN_SERVICE",
    "SKILL_DIRECTORY",
    "GUEST_FILE",
    "GUEST_HOSTNAME",
];

/// How many lines after the `"pandra"` literal may hold the subcommand, for a step formatted one
/// word per line.
const PANDRA_STEP_LOOKAHEAD: usize = 3;

/// Fails when a line of non-test code in [`PANDRA_STEP_TREES`] starts a `pandra` command line with
/// the literal `"pandra"` for a subcommand that reads the configuration: such a step is built with
/// `pandra_command` or `config_command`, or from the words `pandra_words` gives, so it repeats
/// `--config-file`.
fn pandra_steps() -> Result<(), u8> {
    fail_on_lines(
        PANDRA_STEP_TREES,
        &[PANDRA_WORDS_FILE],
        starts_a_config_step,
        "steps that start with a bare \"pandra\" for a command that reads the configuration: build them with pandra_command or config_command, or from pandra_words (the pandra-code-rules skill, \"Remediation that works\")",
    )
}

/// Whether line `index` of `lines` holds the literal `"pandra"` followed, on it or within
/// [`PANDRA_STEP_LOOKAHEAD`] lines, by a subcommand that reads the configuration, or by none.
fn starts_a_config_step(lines: &[&str], index: usize) -> bool {
    const PANDRA: &str = "\"pandra\"";
    let line = lines[index];
    let Some(at) = line.find(PANDRA) else {
        return false;
    };
    if line.trim_start().starts_with("//")
        || PANDRA_NOT_A_COMMAND.iter().any(|name| line.contains(name))
    {
        return false;
    }
    let mut rest = line[at + PANDRA.len()..].to_owned();
    for next in lines.iter().skip(index + 1).take(PANDRA_STEP_LOOKAHEAD) {
        rest.push('\n');
        rest.push_str(next);
    }
    let mut words = string_literals(&rest);
    let Some(word) = words.next() else {
        return true;
    };
    if let Some((_, reading)) = SUBCOMMANDS_READING_CONFIG
        .iter()
        .find(|(command, _)| *command == word)
    {
        return words.next().is_none_or(|sub| reading.contains(&sub));
    }
    !SUBCOMMANDS_WITHOUT_CONFIG.contains(&word)
}

/// The exit code of a check that failed with `code`, or success.
fn exit(result: Result<(), u8>) -> ExitCode {
    result.map_or_else(ExitCode::from, |()| ExitCode::SUCCESS)
}

/// The string literals of `code`, in order, without their quotes; escapes are not decoded.
fn string_literals(code: &str) -> impl Iterator<Item = &str> {
    code.split('"').skip(1).step_by(2)
}

/// Fails, saying `file:line: text` for each and then `advice`, when `flag` marks a line of non-test
/// code in the `.rs` files under `trees`, except in the `exempt` files, in `tests.rs` modules, and in
/// the files of a `tests` directory, the parts a `tests.rs` module is split into.
/// `flag` gets the file's lines and the line's index.
fn fail_on_lines(
    trees: &[&str],
    exempt: &[&str],
    flag: impl Fn(&[&str], usize) -> bool,
    advice: &str,
) -> Result<(), u8> {
    let skip = |relative: &Path| {
        exempt.iter().any(|path| relative == Path::new(path))
            || relative.file_name() == Some("tests.rs".as_ref())
            || relative
                .parent()
                .is_some_and(|dir| dir.components().any(|part| part.as_os_str() == "tests"))
    };
    let check = |relative: &Path, text: &str, found: &mut Vec<String>| {
        let lines: Vec<&str> = text.lines().collect();
        for index in 0..lines.len() {
            // An inline test module ends its file, so the rest of the file is test code.
            if lines[index] == "#[cfg(test)]"
                && lines
                    .get(index + 1)
                    .is_some_and(|next| matches!(*next, "mod tests {" | "pub(super) mod tests {"))
            {
                break;
            }
            if flag(&lines, index) {
                found.push(format!(
                    "{}:{}: {}",
                    relative.display(),
                    index + 1,
                    lines[index].trim()
                ));
            }
        }
    };
    check_rust_files(trees, skip, check, advice)
}

/// Fails, saying each problem `check` finds and then `advice`, when it finds one in the sorted
/// `.rs` files under `trees` other than those `skip` names. Both get each file's path from the
/// workspace root; `check` also gets its text, and adds a line for each problem to the list.
fn check_rust_files(
    trees: &[&str],
    skip: impl Fn(&Path) -> bool,
    mut check: impl FnMut(&Path, &str, &mut Vec<String>),
    advice: &str,
) -> Result<(), u8> {
    let root = workspace_root();
    let mut files = Vec::new();
    for tree in trees {
        if let Err(error) = rust_files(&root.join(tree), &mut files) {
            say(&format!("xtask: cannot read {tree}: {error}"));
            return Err(1);
        }
    }
    files.sort();
    let mut found = Vec::new();
    for file in files {
        let relative = file.trim_prefix(root);
        if skip(relative) {
            continue;
        }
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                say(&format!(
                    "xtask: cannot read {}: {error}",
                    relative.display()
                ));
                return Err(1);
            }
        };
        check(relative, &text, &mut found);
    }
    if found.is_empty() {
        return Ok(());
    }
    for line in &found {
        say(line);
    }
    say(advice);
    Err(1)
}

/// Whether `line` is code that names a harness or a `HarnessKind` variant.
fn names_a_harness(line: &str) -> bool {
    if line.trim_start().starts_with("//") {
        return false;
    }
    let mut code = line.to_owned();
    for exception in HARNESS_NAME_EXCEPTIONS {
        code = code.replace(exception, "");
    }
    let lower = code.to_lowercase();
    lower.contains("claude")
        || lower.contains("anthropic")
        || code.split("HarnessKind::").skip(1).any(|rest| {
            // A variant, or a glob or a group that would let bare variant names follow.
            rest.starts_with(|c: char| c.is_ascii_uppercase() || c == '{' || c == '*')
                && !rest.starts_with("ALL")
        })
}

/// The most lines a `.rs` file may have before its first `#[cfg(test)]` (all of them in a file
/// without one): an agent reads a file whole before it edits it, and a file past this fills its
/// context.
const LINE_LIMIT: usize = 1000;

/// Fails on a `.rs` file under `crates/` or `xtask/` with more than [`LINE_LIMIT`] lines before
/// its first `#[cfg(test)]`.
fn file_lengths() -> Result<(), u8> {
    let check = |relative: &Path, text: &str, found: &mut Vec<String>| {
        let lines = code_lines(text);
        if lines > LINE_LIMIT {
            found.push(format!(
                "{}: {lines} lines before its tests",
                relative.display()
            ));
        }
    };
    check_rust_files(
        &["crates", "xtask"],
        |_| false,
        check,
        &format!(
            "files over {LINE_LIMIT} lines before their tests: split them where a module does more than one thing, and move a long inline test module to a sibling tests.rs (the pandra-code-rules skill, \"Files stay small\")"
        ),
    )
}

/// The crate that restates the workspace's lint tables, since it alone may use `unsafe`.
const UNSAFE_CRATE_MANIFEST: &str = "crates/pandra-vm/Cargo.toml";

/// Fails when [`UNSAFE_CRATE_MANIFEST`]'s `[lints.rust]` and `[lints.clippy]` differ from the
/// workspace's `[workspace.lints.rust]` and `[workspace.lints.clippy]` in anything but the
/// `unsafe_code` line, comments, and whitespace: Cargo cannot override one lint of the workspace's
/// tables, so the crate copies them.
fn lint_tables() -> Result<(), u8> {
    let read = |relative: &str| {
        fs::read_to_string(workspace_root().join(relative)).map_err(|error| {
            say(&format!("xtask: cannot read {relative}: {error}"));
            1
        })
    };
    let workspace = read("Cargo.toml")?;
    let unsafe_crate = read(UNSAFE_CRATE_MANIFEST)?;
    for (ours, theirs) in [
        ("[workspace.lints.rust]", "[lints.rust]"),
        ("[workspace.lints.clippy]", "[lints.clippy]"),
    ] {
        // The one crate with `unsafe` denies it where the workspace forbids it.
        let expected: Vec<String> = lint_lines(&workspace, ours)
            .into_iter()
            .map(|line| {
                if line == "unsafe_code=\"forbid\"" {
                    "unsafe_code=\"deny\"".to_owned()
                } else {
                    line
                }
            })
            .collect();
        let got = lint_lines(&unsafe_crate, theirs);
        let differing = (0..expected.len().max(got.len())).find(|&i| expected.get(i) != got.get(i));
        if let Some(i) = differing {
            say(&format!(
                "{UNSAFE_CRATE_MANIFEST}'s {theirs} differs from the workspace's {ours}: expected {}, found {}; copy the workspace's table, with unsafe_code = \"deny\"",
                expected.get(i).map_or("nothing", String::as_str),
                got.get(i).map_or("nothing", String::as_str),
            ));
            return Err(1);
        }
    }
    Ok(())
}

/// The lines of the TOML table `header` in `text`, each without its comment and whitespace,
/// leaving out empty lines.
fn lint_lines(text: &str, header: &str) -> Vec<String> {
    text.lines()
        .skip_while(|line| line.trim() != header)
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .map(|line| {
            let code = line.split_once('#').map_or(line, |(code, _)| code);
            code.split_whitespace().collect::<String>()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

/// The number of lines of `text` before its first `#[cfg(test)]` line, or all of them.
fn code_lines(text: &str) -> usize {
    text.lines()
        .position(|line| line == "#[cfg(test)]")
        .unwrap_or_else(|| text.lines().count())
}

/// Adds the `.rs` files under `dir` to `files`.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

/// Fails before any step runs when a step needs a tool from [`TOOLS`] that is not installed, naming
/// the command that installs it.
fn require_tools(groups: &[&[Step]]) -> Result<(), u8> {
    let cargo = cargo();
    let mut missing = false;
    for tool in TOOLS {
        let needed = groups
            .iter()
            .copied()
            .flatten()
            .any(|step| step.args.first() == Some(&tool.subcommand));
        if !needed {
            continue;
        }
        let installed = Command::new(&cargo)
            .args([tool.subcommand, "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !installed {
            say(&format!(
                "xtask: cargo-{0} is not installed; install it with `cargo install --locked cargo-{0} --version {1}`",
                tool.subcommand, tool.version
            ));
            missing = true;
        }
    }
    if missing { Err(1) } else { Ok(()) }
}

/// Runs `step` with `extra` after its arguments in the workspace root, returning the exit code to
/// use if it fails.
fn run(step: &Step, extra: &[&str]) -> Result<(), u8> {
    let mut stderr = io::stderr();
    let _ = write!(stderr, "$ ");
    for (key, value) in step.env {
        let _ = write!(stderr, "{key}=\"{value}\" ");
    }
    let _ = writeln!(stderr, "cargo {}", [step.args, extra].concat().join(" "));
    let status = Command::new(cargo())
        .args(step.args)
        .args(extra)
        .envs(step.env.iter().copied())
        .current_dir(workspace_root())
        .status();
    exit_status(status, "cargo")
}

/// The exit code to use when the child `what` failed, from how it ended.
fn exit_status(status: io::Result<ExitStatus>, what: &str) -> Result<(), u8> {
    match status {
        Ok(status) if status.success() => Ok(()),
        // A child killed by a signal has no exit code.
        Ok(status) => Err(status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1)),
        Err(error) => {
            say(&format!("xtask: cannot run {what}: {error}"));
            Err(1)
        }
    }
}

/// The cargo that runs xtask, or `cargo` on PATH.
fn cargo() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

/// The workspace root, which is the parent of this crate's directory.
///
/// It is read from the `CARGO_MANIFEST_DIR` that `cargo run` sets, not from `env!`: a `target/`
/// copied from another checkout holds an xtask Cargo does not rebuild, whose compile-time path
/// names that other checkout.
fn workspace_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let Some(manifest_dir) = env::var_os("CARGO_MANIFEST_DIR") else {
            say("xtask: CARGO_MANIFEST_DIR is not set: run xtask as `cargo xtask`");
            process::exit(1);
        };
        Path::new(&manifest_dir)
            .parent()
            .expect("the xtask crate lives in a subdirectory of the workspace root")
            .to_path_buf()
    })
}

/// Writes `message` and a newline to stderr, ignoring a closed stderr.
fn say(message: &str) {
    let _ = writeln!(io::stderr(), "{message}");
}

#[cfg(test)]
mod tests {
    use super::{names_a_phase, names_an_owner_ruling, server_row_label, starts_a_config_step};

    #[test]
    fn a_server_row_label_is_flagged_outside_comments_and_exceptions() {
        let rows = [
            (r#"format!("Server:  {}", x)"#, true),
            (r#""\n  URL:     {url}""#, true),
            (r#"push_rows(lines, 6, "Args:", items)"#, true),
            (r#"format!("{indent}Server:  {}", x)"#, true),
            (r#"format!("{:6}{}URL:  {}", "", x, y)"#, true),
            (r#"format!("{name}: Server: {x}")"#, false),
            ("// Server: what it is", false),
            (r#"("Secrets:", &package.secrets),"#, false),
            (r#""Method: {}, {} ({}), {how}","#, false),
            (r#"("Command", "Command:"),"#, false),
            (r#"format!("Allowed {field}:")"#, false),
            (r#""Withheld:""#, true),
            (r#""Server:""#, true),
            (r#""Registry:  {}""#, true),
            (r#""URL:""#, true),
            (r#""Command:""#, true),
            (r#""Args:""#, true),
            (r#""Method:""#, true),
            (r#""Required:  {}""#, true),
            (r#""Methods:""#, true),
            (r#""Inputs:""#, true),
            (r#""Input:   {}""#, true),
            (r#""Secrets:""#, true),
            (r#""Configuration:  {}""#, true),
            (r#""Allowed:""#, true),
        ];
        for (line, flagged) in rows {
            assert_eq!(server_row_label(line), flagged, "{line}");
        }
    }

    #[test]
    fn an_owner_ruling_with_its_date_is_flagged() {
        // Split, so that the check does not find its own rows in this file.
        let rows = [
            (
                concat!("// The bound is 64 KiB (owner, 20", "26-12-06)."),
                true,
            ),
            (
                concat!("    /// Kept apart (Q3, owner, 20", "31-01-02)."),
                true,
            ),
            ("\"(owner, 1999-01-02)\"", false),
            ("// The owner, 2026 edition", false),
            ("// owner, 20", false),
            ("// The package's owner decides.", false),
        ];
        for (line, flagged) in rows {
            assert_eq!(names_an_owner_ruling(line), flagged, "{line}");
        }
    }

    #[test]
    fn a_phase_is_flagged_only_outside_comments() {
        let rows = [
            ("\"does not receive through phase 3\"", true),
            ("\"arrives in a Later Release\"", true),
            ("\"the first phase of the run\"", false),
            ("\"phase one\"", false),
            ("// through phase 3", false),
            ("    /// Through phase 3 nesting adds nothing.", false),
        ];
        for (line, flagged) in rows {
            assert_eq!(names_a_phase(line), flagged, "{line}");
        }
    }

    #[test]
    fn a_bare_pandra_step_is_flagged_only_for_commands_that_read_the_configuration() {
        let rows: &[(&str, &[&str], bool)] = &[
            (
                "harness",
                &[r#"CommandLine::new(["pandra", "harness", "install", name])"#],
                true,
            ),
            (
                "session remove",
                &[r#"CommandLine::new(["pandra", "session", "remove", id])"#],
                false,
            ),
            (
                "session run",
                &[r#"CommandLine::new(["pandra", "session", "run", reference])"#],
                true,
            ),
            (
                "session resume",
                &[r#"CommandLine::new(["pandra", "session", "resume", id])"#],
                true,
            ),
            (
                "agent trust",
                &[r#"["pandra", "agent", "trust", input]"#],
                false,
            ),
            (
                "agent load",
                &[r#"["pandra", "agent", "load", input]"#],
                true,
            ),
            (
                "one word per line",
                &[r#"    "pandra".to_owned(),"#, r#"    "build".to_owned(),"#],
                true,
            ),
            ("no subcommand", &[r#"["pandra"]"#], true),
            (
                "not a command",
                &[r#"const KEYCHAIN_SERVICE: &str = "pandra";"#],
                false,
            ),
        ];
        for (row, lines, flagged) in rows {
            assert_eq!(starts_a_config_step(lines, 0), *flagged, "{row}");
        }
    }
}
