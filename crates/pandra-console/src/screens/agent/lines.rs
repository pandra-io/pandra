//! The lines an agent's parts take in its pane: each row's mark, its label, and its value wrapped
//! under the value column, so a long value, such as a blocker's message, reads whole.

use pandra_protocol::{ValueOrigin, ValueOriginKind};
use ratatui::text::{Line, Span};

use crate::forms::mcp::key_segment;
use crate::screens::agent::TreeRow;
use crate::style::{Styles, Tone};
use crate::text::{width, wrap_words};

/// The lines of `rows` within `width` columns, and the row each line belongs to: each row's `!`
/// or blank mark, its label padded to the labels' widest, and its value wrapped under the value
/// column, underlined on a link row; the summary row, the first, and a row that blocks a run are
/// drawn whole in their tone in `tones`.
pub(crate) fn parts_lines(
    rows: &[TreeRow],
    tones: &[Tone],
    width: usize,
    styles: &Styles,
) -> (Vec<Line<'static>>, Vec<usize>) {
    let widest = rows.iter().map(|row| self::width(&row.label)).max();
    // The mark's two columns, the labels, and two spaces; at most half the pane, so a long
    // server's name leaves its value room, its own value then starting after it.
    let column = (2 + widest.unwrap_or_default() + 2).min(width / 2);
    let indent = " ".repeat(column);
    let mut lines = Vec::new();
    let mut owners = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let tone = tones.get(index).copied().unwrap_or(Tone::Plain);
        let whole = index == 0 || row.blocks;
        let mark = if row.blocks { "! " } else { "  " };
        let label = format!("{mark}{}", row.label);
        let pad = column.saturating_sub(self::width(&label)).max(2);
        let lead = vec![Span::raw(format!("{label}{}", " ".repeat(pad)))];
        let mut value = Span::raw(row.value.clone());
        if row.link.opens_a_part() {
            value = value.style(styles.link);
        }
        if !whole {
            value = value.patch_style(styles.tone(tone));
        }
        let wrapped = wrap_words(lead, &indent, &[value], width);
        lines.extend(wrapped.into_iter().map(|line| {
            if whole {
                line.patch_style(styles.tone(tone))
            } else {
                line
            }
        }));
        owners.resize(lines.len(), index);
    }
    (lines, owners)
}

/// The key that selects the backend `origin` says set it, such as `defaults.backend`, or its
/// words for an origin that is no key of the file.
pub(crate) fn backend_key(origin: &ValueOrigin) -> String {
    match (origin.kind, &origin.key) {
        (ValueOriginKind::Defaults, _) => "defaults.backend".to_owned(),
        (ValueOriginKind::Agent, Some(identity)) => {
            format!("agents.{}.backend", key_segment(identity))
        }
        _ => origin.word(),
    }
}
