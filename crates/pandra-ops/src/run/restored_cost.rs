//! The cost a harness restores when it resumes a conversation, read from its record of the
//! conversation before the launch, so that a resumed run reports its own cost rather than the
//! conversation's total.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

use pandra_backend::FileLocations;
use pandra_fs::{Opened, open_regular_below};
use pandra_harness::{Adapter, ConversationStart, SkippingFramer};
use pandra_protocol::InteractionMode;

use crate::Context;

/// The longest line of the record that can set the cost; longer lines are skipped. Claude Code's
/// `cost-state` lines take under 1 KiB for each model the conversation used.
const MAX_LINE: usize = 64 << 10;

/// The size of each read of the record.
const CHUNK: usize = 64 << 10;

/// The cost the harness of `adapter` restores when the launch in `interaction` resumes
/// `conversation`: the last cost a line of the conversation's record in the session's home sets,
/// as [`Adapter::restored_cost`] reads it, among the whole lines of the record's last
/// [`OperationLimits::restored_cost_bytes`](crate::OperationLimits::restored_cost_bytes).
/// The harness writes the cost when a process ends, so the line it restores is near the end. 0.0
/// for a new conversation, a TUI launch, which reports no usage, a harness that restores no cost,
/// and a record that is missing, is not a regular file below the home, or sets none in its tail.
/// A read that fails part way gives the cost read before it; a wrong cost only misstates the run's.
pub(super) fn restored_cost(
    cx: &Context,
    adapter: &dyn Adapter,
    (conversation, interaction): (&ConversationStart, InteractionMode),
    locations: &FileLocations,
) -> f64 {
    let ConversationStart::Resume { native, .. } = conversation else {
        return 0.0;
    };
    if interaction == InteractionMode::Tui {
        return 0.0;
    }
    let (Some(cost_of), Some(file)) = (adapter.restored_cost(), adapter.conversation_file(native))
    else {
        return 0.0;
    };
    // The guest of a VM run can write the home, so the record is opened without following links.
    let opened = locations
        .place(&file)
        .ok()
        .and_then(|path| open_regular_below(&locations.home, &path).ok());
    let Some(Opened::File(mut record)) = opened else {
        return 0.0;
    };
    let Ok(metadata) = record.metadata() else {
        return 0.0;
    };
    let tail = u64::try_from(cx.limits().restored_cost_bytes).unwrap_or(u64::MAX);
    let start = metadata.len().saturating_sub(tail);
    let cut = start > 0;
    if record
        .seek(SeekFrom::Start(start.saturating_sub(1)))
        .is_err()
    {
        return 0.0;
    }
    // A record that grows during the read is still read no further than the tail.
    let mut record = BufReader::with_capacity(CHUNK, record.take(tail + u64::from(cut)));
    // The read starts at the byte before the tail and drops what comes before its first line end,
    // so a line that starts at the tail's first byte is kept and one cut by the tail is not.
    if cut && record.skip_until(b'\n').is_err() {
        return 0.0;
    }
    let mut framer = SkippingFramer::new(MAX_LINE);
    let mut chunk = vec![0; CHUNK];
    let mut cost = 0.0;
    while let Ok(read @ 1..) = record.read(&mut chunk) {
        for line in framer.push(&chunk[..read]) {
            if let Some(set) = cost_of(&line, native) {
                cost = set;
            }
        }
    }
    cost
}
