//! The steps of `cargo xtask platform-test`.

use crate::Step;

/// A step that runs `cargo nextest run --locked -p CRATE` with the rest of the arguments.
macro_rules! nextest {
    ($krate:literal $(, $arg:literal)* $(,)?) => {
        Step {
            args: &["nextest", "run", "--locked", "-p", $krate $(, $arg)*],
            env: &[],
        }
    };
}

/// The tests that check behavior differing by operating system, run on macOS in CI.
///
/// Everything else is verified on Linux only. A new test that checks operating-system
/// behavior (file system entry kinds, modes, process exit codes, output streams) is added here,
/// as a filter on its module of the crate's `tests/it/` binary.
pub(crate) const PLATFORM_TEST: &[Step] = &[
    // File system entry kinds, modes, and names.
    nextest!("pandra-package", "--test", "it", "tree_from_directory::"),
    // The hook wrappers run by the system's `/bin/sh`, with their exit codes, file modes, and a
    // home path with a space and a quote.
    nextest!("pandra-harness", "--test", "it", "hooks::"),
    // A directory name the file system keeps in NFD, which Git on macOS lists in NFC.
    nextest!(
        "pandra-git",
        "--test",
        "it",
        "local::a_directory_spelled_in_nfd_gets_what_git_finds_there"
    ),
    // A file name the index holds in NFC, asked about in NFD.
    nextest!(
        "pandra-git",
        "--test",
        "it",
        "local::a_name_spelled_in_nfd_reads_as_the_index_holds_it_in_nfc"
    ),
    // File modes set at creation, and the directory sync.
    nextest!("pandra-fs", "--lib", "write::"),
    // Claude Code's Console key, which is read from a file on Linux and is in the keychain on
    // macOS.
    nextest!("pandra-harness-claude", "--test", "it", "console_key::"),
    // The keychain's messages and steps, which name the Secret Service's attributes on Linux and
    // not on macOS.
    nextest!("pandra-ops", "--lib", "run::secrets::tests::"),
    // The keychain's deletion through `security`, the host's keychain program on macOS, and the
    // steps that name `security` on macOS and `secret-tool` on Linux.
    nextest!("pandra-secrets", "--lib", "keychain::macos::tests::"),
    nextest!("pandra-ops", "--test", "it", "config_secret::keychain::"),
    nextest!(
        "pandra-console",
        "--lib",
        "screens::parts::tests::a_failed_keychain_deletion"
    ),
    // A harness's instruction files: links followed one path component at a time, FIFOs, and the
    // walk of a rules directory.
    nextest!("pandra-ops", "--lib", "run::added::instruction_files::"),
    // A workspace file `agy` opens by name, spelled in another case on a file system that
    // ignores case, and one spelled with a code point that file system keeps.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "run_antigravity::workspace_scan::a_file_is_found_on_macos_as_its_file_system_finds_it"
    ),
    // A skill directory reached through links, below a temporary directory that is itself below
    // one on macOS.
    nextest!(
        "pandra-ops",
        "--lib",
        "run::roots::tests::a_linked_skill_dir"
    ),
    // Links, special files, and modes seen by the bounded walk; removal of read-only directories,
    // and links left alone; the errors an open that follows no link below a directory gets;
    // flock between two opens in one process, and the configuration lock's canonical key; and the
    // mode of every level a private directory creation makes.
    nextest!(
        "pandra-fs",
        "--test",
        "it",
        "walk::",
        "remove::",
        "planted::",
        "lock::",
        "private_dirs::"
    ),
    // An image's layers read through a FIFO, files created new with mode 0600 and removed after a
    // cancellation, and a sparse binary of 4 GiB refused for the initial RAM disk.
    nextest!("pandra-image", "--lib", "layers::"),
    nextest!("pandra-image", "--test", "it", "initrd::"),
    // Exclusive creation, read-only modes, and renames of read-only directories in the store.
    nextest!("pandra-state", "--lib"),
    nextest!("pandra-state", "--test", "it", "store::"),
    // A VM disk cloned with fclonefileat on the runner's APFS volume.
    nextest!("pandra-state", "--test", "it", "vm_store::"),
    // flock between two opens of a session's lock file, exclusive lock file creation, the owner
    // and mode checks of the fallback socket directory, a run's kept events: their mode, and a
    // FIFO refused without blocking, and a quest's files and lock: their modes and links refused.
    nextest!(
        "pandra-state",
        "--test",
        "it",
        "-E",
        "test(/^locks::/) | test(/^sessions::/) | test(/^quests::/)"
    ),
    // Renaming a workspace whose top directory is read-only, and removing read-only directories.
    nextest!("pandra-state", "--test", "it", "workspaces::"),
    // Read-only generations, renames of read-only directories, and planted links in harness homes
    // replaced instead of followed.
    nextest!("pandra-state", "--test", "it", "environments::"),
    // Pandra's own credential file: a FIFO there refused without blocking.
    nextest!("pandra-oci", "--test", "it", "credentials::"),
    // The platform's trust store: macOS's platform verifier unless a variable names a store.
    nextest!("pandra-http", "--test", "it", "policy::"),
    // Discovery through linked temporary directories, and executable bits as `git status` sees them.
    nextest!("pandra-git", "--test", "it", "local::"),
    // The repository root: `.git` links followed for their kind, FIFOs, unlistable directories,
    // and ceilings reached through links.
    nextest!("pandra-git", "--test", "it", "repository_root::"),
    // Execute bits, directories, and linked directories seen by the program lookup on PATH.
    nextest!("pandra-fs", "--lib", "program::"),
    // The launched harness: process groups, signals, pipes, and the private launch files.
    nextest!("pandra-backend", "--test", "it", "launch::"),
    // A quest's bash script: its process group, its stop and drain, and its pipes.
    nextest!("pandra-backend", "--test", "it", "script::"),
    // Command steps and checks in a quest: the script's directory, its stop, its output, and
    // the input file and the file-size limit of the scripts' input files.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "-E",
        "test(/^quest::commands::/) | test(/^quest::input::/)"
    ),
    // A harness on the terminal: its process group, a forwarded stop, and the restored modes.
    nextest!("pandra-backend", "--test", "it", "terminal::"),
    // The bridge to the guest's server: its socket's mode and the errors of its connections.
    nextest!("pandra-backend", "--test", "it", "bridge::"),
    // The microVM's network stack over a datagram socket pair, and its published ports, whose
    // buffers and ENOBUFS differ on macOS, where the VM runs.
    nextest!("pandra-net", "--test", "it", "stack::", "publish::"),
    // The guest's internal mode, which only Linux runs and every other platform refuses.
    nextest!("pandra-cli", "--test", "it", "guest::"),
    // A session whose record is of an older form: a link at its workspace refused, and removals
    // stopped by a directory's mode.
    nextest!("pandra-ops", "--test", "it", "remove_unreadable::"),
    // A VM session's removal, which stops a leftover harness by its start time, read from /proc on
    // Linux and from ps elsewhere.
    nextest!("pandra-ops", "--test", "it", "remove_vm::"),
    // Prune's pins of a lockfile that is a FIFO or whose mode refuses its read, which stay.
    nextest!("pandra-ops", "--test", "it", "system_prune::pins::"),
    // A stored package whose directory's mode keeps it from being read, which stays an I/O error
    // and is not fetched again, and is not read at all once its tag or branch has moved.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "unreadable::a_package_that_cannot_be_opened_stays_an_io_error",
        "pull_git::a_package_that_cannot_be_opened_is_not_fetched_again",
        "pull_oci::a_stored_copy_that_cannot_be_opened_is_not_downloaded_again",
        "pull_git::a_moved_branch_reads_nothing_of_the_package_it_named",
        "pull_oci::a_moved_tag_reads_nothing_of_the_package_it_named"
    ),
    // Owners in other processes: a killed owner, a stop through the socket, and interrupted removals.
    nextest!("pandra-ops", "--test", "it", "owners::"),
    // `y`'s clipboard program, `pbcopy` on macOS and `xclip` among others on Linux: its process
    // group stopped at the deadline, and the server it leaves kept.
    nextest!("pandra-console", "--lib", "clipboard::"),
    // The current directory compared by its canonical path, which the temporary directory's link
    // on macOS makes differ from the path as given.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "project::project_not_found_has_a_step_only_in_the_current_directory"
    ),
    // An add that dies between its two writes, read by how the child process ended.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "guild::members::an_interrupted_add"
    ),
    // A killed owner's accepted link socket, which macOS marks close-on-exec apart from accept.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "-E",
        "test(=nested_detach::a_process_started_after_a_link_s_admission_does_not_hold_it)"
    ),
    // An agent's own hooks: the owner's execute bit, and links refused where the build reads the
    // hooks' files and where `add --hook` checks one.
    nextest!("pandra-project", "--test", "it", "build::hooks::"),
    nextest!("pandra-ops", "--test", "it", "edit_hook::"),
    // Worktrees in the user's repository: executable hooks and filter drivers that must not run.
    nextest!("pandra-git", "--test", "it", "worktree::"),
    // Process exit codes and output streams, the session commands' included.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "-E",
        "test(/^version::/) | test(/^sessions::/)"
    ),
    // A run end to end: signals and the exit codes they give, closed streams, and the harness's,
    // and SIGINT to a run that waits for background work with its stderr on a terminal.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "-E",
        "(test(run::) & !test(dry_run::)) | test(/^background::/)"
    ),
    // A cancelled fetch: Git's process group, its transport included, stopped and reaped.
    nextest!("pandra-git", "--test", "it", "fetch::cancellation_stops"),
    // A fetch stopped by a signal, in a dry run and in a command that ends at once: the `git`
    // process group gone, read from `ps`.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "-E",
        "test(=dry_run_fetch::a_dry_run_stopped_by_a_signal_leaves_no_fetch_behind) | test(=dry_run_fetch::a_lock_ended_by_a_signal_stops_its_ssh_fetch)"
    ),
    // Detached runs and quests: the owner's own session and moved streams, a terminal's hangup,
    // and the signals the command passes on or keeps.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "-E",
        "test(detach::) | test(quest::detached::)"
    ),
    // The install script under the platform's own sh, tar, and SHA-256 tool.
    nextest!("pandra-cli", "--test", "it", "dist::"),
    // The terminal modes a hidden password prompt changes, put back on a pseudo-terminal.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "distribution::a_cancelled_password_prompt_restores_the_terminal"
    ),
    // The console on a pseudo-terminal: raw mode, the alternate screen, the signals that restore
    // the terminal, and the terminal handed to a command.
    nextest!("pandra-cli", "--test", "it", "console::"),
    // Standard input polled without waiting: a pipe left open, a pipe that holds a value, a file.
    nextest!("pandra-cli", "--test", "it", "config::secret_set_"),
    // The session log's record opened through links and FIFOs planted in the harness home.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "logs::planted_",
        "logs::a_record_spelled_under_the_resolved_home"
    ),
    // A guild file located without opening it, and a quest file read: a directory or a FIFO at
    // its path refused.
    nextest!(
        "pandra-project",
        "--test",
        "it",
        "guild::locate_",
        "quest_file::a_quest_file_that_is_not_a_regular_file_is_refused"
    ),
    // A quest's record or output whose mode forbids reading it, listed with a warning, and still
    // failing a lookup and the sweep, prune's included.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "quest::list::an_unreadable_",
        "quest::detached::an_unreadable_",
        "quest::record::prune_keeps_"
    ),
    // A write to a socket whose peer closed it, and a quest path near the platform's path limit.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "session_send::command::an_owner_that_ends_as_the_request_goes_out_is_not_running",
        "quest::resume_changes::a_changed_quest_names_its_directory_once"
    ),
    // A server's directory that fits the platform's longest looked-up path, a path at that limit
    // and one past it, and a bundle's paths that pass the budget Git's question and answer share
    // below it.
    nextest!(
        "pandra-ops",
        "--test",
        "it",
        "add_mcpb::refusals::refuses_what_it_cannot_convert",
        "add_mcpb::refusals::bounds_the_longest_path_at_what_the_system_looks_up"
    ),
    // A step interrupted under the platform's `/bin/sh`, and a configuration directory whose name
    // a step escapes, which only Linux may also make not UTF-8.
    nextest!(
        "pandra-cli",
        "--test",
        "it",
        "quest::resume::a_resume_is_interrupted_as_a_quest_is",
        "dry_run_fetch::an_offline_step_keeps_the_option_of_a_value_it_cannot_show"
    ),
    // A linked worktree's main worktree, read through canonical paths and links.
    nextest!("pandra-git", "main_worktree::"),
    // The share validators and socket buffers of Virtualization.framework, and the release of a
    // result on its machine's dispatch queue.
    nextest!("pandra-vm", "--lib", "framework::", "queue::"),
];
