//! Which run of a session each entry of its record belongs to, which the log and the skills a run
//! loaded decide alike.

use std::time::SystemTime;

use pandra_protocol::Timestamp;

/// The runs of a session by the times they were activated, and the place of the entries read so
/// far: an entry belongs to the last run, in record order, activated at or before the latest time
/// recorded so far, and never to an earlier run than the entry before it.
pub(crate) struct EntryRuns {
    /// The activations sorted by time, each with the highest record index among it and those
    /// before it, which is the last run in record order activated at or before its time.
    sorted: Vec<(Timestamp, usize)>,
    /// The latest time recorded so far.
    time: Option<SystemTime>,
    /// The run of the last entry placed.
    run: Option<usize>,
}

impl EntryRuns {
    /// The places among runs activated at `activated`, in record order. A clock that went back can
    /// leave them out of order, so a place is found by binary search over them sorted by time.
    pub(crate) fn new(activated: Vec<Timestamp>) -> Self {
        let mut sorted: Vec<(Timestamp, usize)> = activated.into_iter().zip(0..).collect();
        sorted.sort_by_key(|&(time, index)| (time, index));
        let mut highest = 0;
        for (_, index) in &mut sorted {
            highest = highest.max(*index);
            *index = highest;
        }
        Self {
            sorted,
            time: None,
            run: None,
        }
    }

    /// Takes the time of the next entry, which every entry gives when it has one.
    pub(crate) fn observe(&mut self, recorded_at: Option<SystemTime>) {
        if recorded_at.is_some() {
            self.time = recorded_at;
        }
    }

    /// The latest time recorded so far.
    pub(crate) fn time(&self) -> Option<SystemTime> {
        self.time
    }

    /// The run of the entry observed last, for an entry the log places under a run: `None` before
    /// the first run.
    pub(crate) fn place(&mut self) -> Option<usize> {
        let found = self.time.map(Timestamp::from_system_time).and_then(|time| {
            let below = self
                .sorted
                .partition_point(|&(activated, _)| activated <= time);
            below.checked_sub(1).map(|last| self.sorted[last].1)
        });
        self.run = self.run.max(found);
        self.run
    }
}
