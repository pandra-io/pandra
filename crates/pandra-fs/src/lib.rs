//! The foundation every other crate builds on: the environment snapshot, the user directories,
//! the clock, cancellation, the network mode, file writes that cannot leave a torn file, content-addressed blob
//! directories, advisory lock files, random bytes, a child process killed with its group, capped reads, tree removal, a bounded walk of directory trees that never follows a
//! symbolic link, and the lookup of a program on `PATH`.
//!
//! No other library crate reads the process environment or the clock; the frontend reads them once
//! and hands them down through these types. Messages here never contain caller-supplied text such
//! as paths: they are carried in fields, and the crate that wraps the error shows them escaped.

mod blob;
mod cancel;
mod clock;
mod dirs;
mod env;
mod lock;
mod network;
mod planted;
mod process;
mod program;
mod random;
mod read;
mod remove;
mod walk;
mod write;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    blob::{BlobDir, to_hex},
    cancel::{CancelToken, Cancelled, Writes},
    clock::Clock,
    dirs::{Dirs, DirsError},
    env::{EnvFlagError, EnvVars},
    lock::{ConfigLock, HeldLock, LockDir, NamedLock, StoreLock, try_lock_existing, try_lock_file},
    network::NetworkMode,
    planted::{OpenMode, Opened, check_own_dir, dirs_in_own_dir, open_regular, open_regular_below},
    process::{GroupChild, read_head},
    program::{find_program, is_executable_file},
    random::random_bytes,
    read::read_capped,
    remove::remove_tree,
    walk::{
        Budget, EntryType, FileRead, SpecialKind, Visit, WalkError, WalkItem, read_file_no_follow,
        walk,
    },
    write::{
        FsError, create_append, create_new, create_private_dirs, error_chain, flush_device,
        remove_file_if_present, sync_before_barrier, write_atomic, write_atomic_ordered,
        write_atomic_unsynced,
    },
};
