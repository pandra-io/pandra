//! The part of lines taller than their area that shows: kept from frame to frame, and moved only
//! as far as the lines that must stay in sight need, as the `ScrollState` of Codex's TUI keeps
//! its `scroll_top`. The tables and the question box share it.

use std::cell::Cell;
use std::ops::RangeInclusive;

/// What stays in sight of lines that must stay in sight but are taller than the area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Their last line, as a field being typed shows its end.
    End,
    /// Their first line, which a selected row's mark and name start.
    Start,
}

/// The first line shown, kept between frames.
#[derive(Debug, Default)]
pub(crate) struct Viewport {
    top: Cell<usize>,
}

impl Viewport {
    /// The first of `total` lines to show in `height` lines so that the lines `focus` stay in
    /// sight, moved as little as possible from the last frame's, and never leaving rows empty at
    /// the bottom that lines above could fill; when `focus` is taller than `height`, `keep` says
    /// which of its ends shows.
    pub(crate) fn follow(
        &self,
        total: usize,
        height: usize,
        focus: RangeInclusive<usize>,
        keep: Keep,
    ) -> usize {
        let (start, end) = focus.into_inner();
        let mut top = self.top.get().min(total.saturating_sub(height));
        if start < top {
            top = start;
        }
        if end >= top + height {
            top = end + 1 - height;
            if keep == Keep::Start {
                top = top.min(start);
            }
        }
        self.top.set(top);
        top
    }

    /// Shows the first line again, as for lines that replace the ones shown.
    pub(crate) fn reset(&self) {
        self.top.set(0);
    }
}
