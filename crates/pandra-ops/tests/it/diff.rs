//! The diff of two sides of a change: the order of its lines, alignment, indent, and color.

use pandra_ops::{Coloring, diff_lines};

/// The fields of one side of a diff.
type Side<'a> = Vec<(&'a str, String)>;

/// A row of the diff table: its name, both sides, the indent, and the expected lines.
type Row<'a> = (&'a str, (Side<'a>, Side<'a>), usize, &'a [&'a str]);

/// The fields of one side, from label and value literals.
fn side<'a>(fields: &[(&'a str, &str)]) -> Side<'a> {
    fields
        .iter()
        .map(|(label, value)| (*label, (*value).to_owned()))
        .collect()
}

#[test]
fn a_diff_lists_unchanged_then_old_then_new() {
    let moved = (
        side(&[("source", "S"), ("ref", "v1"), ("commit", "A")]),
        side(&[("source", "S"), ("ref", "main"), ("commit", "B")]),
    );
    let rows: [Row<'_>; 6] = [
        (
            "ref and commit moved",
            moved.clone(),
            2,
            &[
                "    source  S",
                "  - ref     v1",
                "  - commit  A",
                "  + ref     main",
                "  + commit  B",
            ],
        ),
        (
            "field on the old side only",
            (
                side(&[("source", "S"), ("ref", "v1"), ("commit", "A")]),
                side(&[("source", "S"), ("commit", "B")]),
            ),
            2,
            &[
                "    source  S",
                "  - ref     v1",
                "  - commit  A",
                "  + commit  B",
            ],
        ),
        (
            "field on the new side only",
            (
                side(&[("source", "S"), ("commit", "A")]),
                side(&[("source", "S"), ("ref", "v1"), ("commit", "B")]),
            ),
            2,
            &[
                "    source  S",
                "  - commit  A",
                "  + ref     v1",
                "  + commit  B",
            ],
        ),
        (
            "labels aligned to the longest",
            (
                side(&[("source", "N"), ("version", "1.3.0")]),
                side(&[("source", "N"), ("version", "1.4.0")]),
            ),
            2,
            &["    source   N", "  - version  1.3.0", "  + version  1.4.0"],
        ),
        (
            "indent",
            moved,
            4,
            &[
                "      source  S",
                "    - ref     v1",
                "    - commit  A",
                "    + ref     main",
                "    + commit  B",
            ],
        ),
        ("nothing on either side", (Vec::new(), Vec::new()), 2, &[]),
    ];
    for (name, (old, new), indent, expected) in rows {
        assert_eq!(
            diff_lines(&old, &new, indent, Coloring::Off),
            expected,
            "{name}"
        );
    }
}

#[test]
fn colored_lines_are_whole() {
    let old = side(&[("source", "S"), ("ref", "v1"), ("commit", "A")]);
    let new = side(&[("source", "S"), ("ref", "main"), ("commit", "B")]);

    assert_eq!(
        diff_lines(&old, &new, 2, Coloring::On),
        [
            "    source  S",
            "\u{1b}[31m  - ref     v1\u{1b}[0m",
            "\u{1b}[31m  - commit  A\u{1b}[0m",
            "\u{1b}[32m  + ref     main\u{1b}[0m",
            "\u{1b}[32m  + commit  B\u{1b}[0m",
        ]
    );
}
