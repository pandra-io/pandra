//! The rows of a question pop-up's trail, drawn as
//! @clack/prompts draws its steps: the header of the part and the item asked about, each answered
//! step marked `◇` with its answer in a gutter, the oldest steps folded into one row, and the marks
//! that set the question asked now apart.

use pandra_ops::{ItemFraming, PartFraming};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{Answered, Context};
use crate::style::Styles;
use crate::text;

/// The mark of an answered step.
const DONE: &str = "◇ ";

/// The mark of the question asked now.
const ASKED: &str = "◆ ";

/// The gutter the rows of a step stand in, after its first.
pub(super) const GUTTER: &str = "│ ";

/// The row that ends the trail.
pub(super) const END: &str = "└";

/// The columns the marks and the gutter take before a row's text.
pub(super) const MARK: usize = 2;

/// Between the header's label, its name, its count, and its details.
const APART: &str = "  ";

/// Between two details, and between two answers of the folded row.
const DOT: &str = " · ";

/// The header's rows within `width` columns: `For` and `opener`, the title of the pop-up whose
/// picker opened the form, then one for `part` and one for `item`, each its label, dim and padded
/// to the wider of the two labels, its name in bold, then a part's count and both rows' details,
/// dim. A row wider than `width` is cut with `…` from its end, so its details go first, and a name
/// wider than what the label leaves is cut too.
pub(super) fn header(
    opener: Option<&str>,
    part: Option<&PartFraming>,
    item: Option<&ItemFraming>,
    width: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let rows: Vec<(&str, &str, Vec<Span<'static>>)> = part
        .map(|part| {
            let mut rest = Vec::new();
            if let Some((at, of)) = part.of {
                rest.push(Span::raw(format!("{APART}{at} of {of}")));
            }
            if !part.details.is_empty() {
                rest.push(Span::styled(
                    format!("{APART}{}", part.details.join(DOT)),
                    styles.secondary,
                ));
            }
            (part.label.as_str(), part.name.as_str(), rest)
        })
        .into_iter()
        .chain(item.map(|item| {
            let rest = item
                .hint
                .iter()
                .map(|hint| Span::styled(format!("{APART}{hint}"), styles.secondary))
                .collect();
            (item.kind.label(), item.name.as_str(), rest)
        }))
        .collect();
    let column = rows
        .iter()
        .map(|(label, _, _)| text::width(label))
        .max()
        .unwrap_or_default();
    let opener = opener.map(|opener| {
        cut(
            vec![
                Span::styled(format!("For{APART}"), styles.secondary),
                Span::styled(opener.to_owned(), styles.heading),
            ],
            width,
        )
    });
    opener
        .into_iter()
        .chain(rows.into_iter().map(|(label, name, rest)| {
            let label = format!("{label:<column$}{APART}");
            let room = width.saturating_sub(text::width(&label));
            let name = if text::width(name) > room {
                format!("{}…", text::start_within(name, room.saturating_sub(1)))
            } else {
                name.to_owned()
            };
            let spans = [
                Span::styled(label, styles.secondary),
                Span::styled(name, styles.heading),
            ]
            .into_iter()
            .chain(rest)
            .collect();
            cut(spans, width)
        }))
        .collect()
}

/// `spans` on one row of at most `width` columns, cut with `…` from the end when wider.
fn cut(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let total: usize = spans.iter().map(|span| text::width(&span.content)).sum();
    if total <= width {
        return Line::from(spans);
    }
    let mut room = width.saturating_sub(1);
    let mut kept = Vec::new();
    let mut last = Style::new();
    for span in spans {
        if room == 0 {
            break;
        }
        last = span.style;
        let shown = text::start_within(&span.content, room);
        room -= text::width(&shown);
        kept.push(Span::styled(shown, span.style));
    }
    kept.push(Span::styled("…", last));
    Line::from(kept)
}

/// The rows of the question asked now, `question`, wrapped within `room` columns: `◆` and the
/// question in its own style, then two spaces and `mark` dim when it has one, each later row after
/// the gutter.
pub(super) fn asked(
    question: String,
    mark: Option<&str>,
    room: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let mut spans = vec![Span::styled(question, styles.question)];
    if let Some(mark) = mark {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(mark.to_owned(), styles.secondary));
    }
    marked(
        text::wrap_words(Vec::new(), "", &spans, room),
        (
            Span::styled(ASKED, styles.question),
            Span::styled(GUTTER, styles.gutter),
        ),
    )
}

/// The rows of `lines`, the first after `first` and the others after `rest`.
pub(super) fn marked(
    lines: Vec<Line<'static>>,
    (first, rest): (Span<'static>, Span<'static>),
) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            let mark = if index == 0 {
                first.clone()
            } else {
                rest.clone()
            };
            line.spans.insert(0, mark);
            line
        })
        .collect()
}

/// The rows of `answered` within `width` columns: `◇` green, then `item`, another item's name
/// than the one asked now, in bold, and the question dim, then the answer in the terminal's own
/// color after the gutter, each going on in the gutter.
pub(super) fn step_rows(
    answered: &Answered,
    item: Option<&str>,
    width: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let room = width.saturating_sub(MARK);
    let mut spans = Vec::new();
    if let Some(item) = item {
        spans.push(Span::styled(item.to_owned(), styles.heading));
        spans.push(Span::raw(APART));
    }
    spans.push(Span::styled(answered.question.clone(), styles.secondary));
    let gutter = || Span::styled(GUTTER, styles.secondary);
    let mut rows = marked(
        text::wrap_words(Vec::new(), "", &spans, room),
        (Span::styled(DONE, styles.step_done), gutter()),
    );
    rows.extend(marked(
        text::wrap_words(Vec::new(), "", &[Span::raw(answered.answer.clone())], room),
        (gutter(), gutter()),
    ));
    rows
}

/// The name of the item `context` is about, by its exact key and as drawn.
pub(super) fn item_of(context: &Context) -> Option<&ItemFraming> {
    match context {
        Context::Framed { item, .. } => item.as_ref(),
        Context::Lines(_) => None,
    }
}

/// The row `◇ N answers  a · b · c` of the `count` oldest steps, whose answers are `answers`,
/// within `width` columns: written from the oldest answer and ended with `…` once the row is
/// full, so it reads no more answers than one row holds.
pub(super) fn folded<'a>(
    count: usize,
    answers: impl Iterator<Item = &'a Answered>,
    width: usize,
    styles: &Styles,
) -> Line<'static> {
    let noun = if count == 1 { "answer" } else { "answers" };
    let lead = format!("{count} {noun}{APART}");
    let mut room = width.saturating_sub(MARK + text::width(&lead));
    let mut listed = String::new();
    for (index, answered) in answers.enumerate() {
        let piece = if index == 0 {
            answered.answer.clone()
        } else {
            format!("{DOT}{}", answered.answer)
        };
        let columns = text::width(&piece);
        if columns > room {
            if room > 0 {
                listed.push_str(&text::start_within(&piece, room - 1));
                listed.push('…');
            }
            break;
        }
        room -= columns;
        listed.push_str(&piece);
    }
    Line::from(vec![
        Span::styled(DONE, styles.step_done),
        Span::styled(lead, styles.secondary),
        Span::raw(listed),
    ])
}
