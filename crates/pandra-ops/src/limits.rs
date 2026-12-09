//! The bounds an operation holds its reads and messages to.

use std::time::Duration;

use pandra_package::Limits;

/// The most bytes `--prompt -` may read from standard input. The CLI reads one byte more, so
/// that the preflight can tell an input of exactly this size from a longer one.
pub const PROMPT_STDIN_MAX: usize = 16 * 1024 * 1024;

/// The run IDs one batch of a VM removal's pass over the leftover runs holds: 64 of 16 bytes,
/// 1 KiB.
const MAX_LEFTOVERS_HELD: usize = 64;

/// The bounds of an operation's reads and messages. `Default` is the bounds users get; only
/// tests set others, through `ContextOptions::limits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationLimits {
    /// The size of every budget an operation makes for its reads of sources and packages.
    pub read: Limits,
    /// What a session log's hold window, its `--tail` ring, and its remembered late calls each
    /// hold, in bytes.
    pub log_window_bytes: usize,
    /// The most bytes one session log reads of the harness's record of the conversation, in all,
    /// what `--follow` reads included; it reads one byte more to tell a record that goes on from
    /// one that ends there. Real records are a few MiB, and Claude Code stops its own whole reads
    /// of a transcript at 50 MiB, so 256 MiB is far above any real record. Measured on records of
    /// 170-byte messages, a release build read 256 MiB in about 3 seconds and a debug build 64 MiB
    /// in about 9; lines that cost more to parse or show take longer.
    pub log_record_bytes: usize,
    /// The most bytes of a quest step's or check's message, expanded or sent back.
    pub message_bytes: usize,
    /// The most bytes of conversation records, and of the session's earlier run records, that one
    /// run's end reads for the skills its sessions loaded.
    pub skill_report_bytes: usize,
    /// The most bytes the skills of a run's sessions take in its record, counted by
    /// `SessionSkills::record_bytes`.
    pub skill_lists_bytes: usize,
    /// How much of the end of a harness's record of a conversation a resume reads for the cost
    /// the harness restores, in bytes; a read that starts inside the record also reads the byte
    /// before, which tells whether the first line read is whole. Claude Code writes the line it
    /// restores when a process ends, so only the lines of later processes that ended without one
    /// lie past it, far less than 16 MiB in a real record, while the read of 16 MiB keeps a
    /// resume's start within a fraction of a second, whatever the record's size.
    pub restored_cost_bytes: usize,
    /// The most bytes one prune reads of the ends of the quests' outputs, in all.
    pub prune_tail_bytes: u64,
    /// The most bytes one prune reads of the lockfiles its pins name, in all.
    pub prune_lockfile_bytes: u64,
    /// The runs one batch of a VM removal's pass over the leftover runs gathers; 0 counts as 1.
    pub leftovers_held: usize,
    /// How long a run waits for the folders of the MCP servers of a harness that reports none, in
    /// place of the wait its servers get; `None` for that wait.
    pub server_wait: Option<Duration>,
    /// The most bytes of the guest's archive a VM run downloads from its release.
    pub guest_download_bytes: u64,
}

impl Default for OperationLimits {
    /// Returns the read budget's [`Limits::default`], a 64 MiB window, a 256 MiB read of a
    /// session log's record, a message of [`PROMPT_STDIN_MAX`], 256 MiB of records for the skills a
    /// run loaded, 1 MiB of their lists, a 16 MiB read of a restored cost, 64 MiB of the quests'
    /// outputs for a prune, batches of 64 leftover runs, the servers' own wait, and 512 MiB of the
    /// guest's archive.
    fn default() -> Self {
        Self {
            read: Limits::default(),
            log_window_bytes: 64 << 20,
            log_record_bytes: 256 << 20,
            message_bytes: PROMPT_STDIN_MAX,
            skill_report_bytes: 256 << 20,
            skill_lists_bytes: 1 << 20,
            restored_cost_bytes: 16 << 20,
            prune_tail_bytes: 64 << 20,
            prune_lockfile_bytes: 64 << 20,
            leftovers_held: MAX_LEFTOVERS_HELD,
            server_wait: None,
            guest_download_bytes: crate::vm::MAX_GUEST_BYTES,
        }
    }
}

/// Names a bound exactly: `N MiB` for a whole number of MiB, else `N KiB` for a whole number of
/// KiB, else `N bytes`.
#[must_use]
pub(crate) fn exact_size(bytes: usize) -> String {
    if bytes != 0 && bytes.is_multiple_of(1 << 20) {
        format!("{} MiB", bytes >> 20)
    } else if bytes != 0 && bytes.is_multiple_of(1 << 10) {
        format!("{} KiB", bytes >> 10)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_size_names_whole_units() {
        let rows = [
            ("64 MiB", 64 << 20, "64 MiB"),
            ("16 MiB", 16 << 20, "16 MiB"),
            ("1 MiB", 1 << 20, "1 MiB"),
            ("256 KiB", 256 << 10, "256 KiB"),
            ("a MiB and a KiB", (1 << 20) + 1024, "1025 KiB"),
            ("not whole KiB", 1000, "1000 bytes"),
            ("zero", 0, "0 bytes"),
        ];
        for (name, bytes, expected) in rows {
            assert_eq!(exact_size(bytes), expected, "{name}");
        }
    }
}
