//! The rows of an approval question, laid out as an agent's pane lays out its package's fields and
//! sections: the changes since the approval, the package's source and digest, each part of the
//! summary, and the note on later revisions.

use pandra_ops::{ApprovalView, LATER_REVISION_NOTE, SkillNamespaces, SummaryPart, summary_parts};
use pandra_package::Untrusted;

use crate::screens::package::{
    PackageRow, Piece, change_rows, field, field_column, line, listed, plain,
};

/// The rows of `view`, every text escaped as the command line's approval escapes it.
pub(super) fn approval_rows(view: &ApprovalView) -> Vec<PackageRow> {
    let mut rows = Vec::new();
    change_rows(
        &mut rows,
        &view.changes,
        &SkillNamespaces::from_summary(&view.summary),
    );
    // The changes open the pop-up when there are any, with no blank line above them.
    if rows.first() == Some(&PackageRow::Blank) {
        rows.remove(0);
        rows.push(PackageRow::Blank);
    }
    let parts = summary_parts(&view.summary, view.backend, view.policy);
    let labels = parts.iter().filter_map(|part| match part {
        SummaryPart::Row { label, .. } => Some(unlabeled(label)),
        SummaryPart::Servers(_) => None,
    });
    let column = field_column(["Source", "Digest"].into_iter().chain(labels));
    field(
        &mut rows,
        "Source",
        vec![plain(Untrusted(&view.source).to_string())],
        column,
    );
    field(
        &mut rows,
        "Digest",
        vec![plain(view.digest.to_string())],
        column,
    );
    for part in parts {
        match part {
            SummaryPart::Row { label, items, .. } => {
                let items: Vec<Vec<Piece>> = items.into_iter().map(plain).collect();
                field(&mut rows, unlabeled(label), items, column);
            }
            SummaryPart::Servers(blocks) => {
                rows.extend([
                    PackageRow::Blank,
                    PackageRow::Title("MCP servers".to_owned()),
                ]);
                for block in blocks {
                    let note = block.note.unwrap_or_default();
                    rows.push(line(2, format!("{}{note}", Untrusted(&block.name))));
                    for row in block.rows.shown() {
                        let items = row.items.into_iter().map(plain).collect();
                        listed(&mut rows, unlabeled(row.label.text()), items);
                    }
                }
                rows.push(PackageRow::Blank);
            }
        }
    }
    if view.later_revisions {
        if rows.last() != Some(&PackageRow::Blank) {
            rows.push(PackageRow::Blank);
        }
        // The operation breaks the note where it fits 80 columns; the pop-up wraps it.
        rows.push(line(0, LATER_REVISION_NOTE.replace('\n', " ")));
    }
    rows
}

/// `label` without the colon the command line writes after it.
fn unlabeled(label: &'static str) -> &'static str {
    label.trim_end_matches(':')
}
