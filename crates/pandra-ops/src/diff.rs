//! Two sides of a change as a diff, in the style of `git diff`: the values both sides share
//! unmarked, then the old values on `-` lines and the new ones on `+` lines.

/// The space between a diff's longest label and the values.
const LABEL_GAP: usize = 2;

/// The escape sequence that colors a removed line red, as `git diff` does.
const RED: &str = "\u{1b}[31m";

/// The escape sequence that colors an added line green, as `git diff` does.
const GREEN: &str = "\u{1b}[32m";

/// The escape sequence that ends a color.
const RESET: &str = "\u{1b}[0m";

/// Whether text on a stream is colored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coloring {
    /// Colored.
    On,
    /// Plain.
    Off,
}

/// The lines of a diff between the labelled fields `old` and `new`, without newlines: a field
/// whose label and value both sides have is one unmarked line, in `old`'s order; the other old
/// fields follow on `-` lines in `old`'s order, then the other new fields on `+` lines in `new`'s
/// order. Each line is `indent` spaces, the mark or two spaces, and the label padded to the
/// longest label plus two before the value. With [`Coloring::On`], each whole `-` line is red
/// and each whole `+` line green. The values are written as given, so a caller shows text a
/// package or a server chose through `Untrusted` first.
pub fn diff_lines(
    old: &[(&str, String)],
    new: &[(&str, String)],
    indent: usize,
    coloring: Coloring,
) -> Vec<String> {
    let shared = |field: &(&str, String), other: &[(&str, String)]| other.contains(field);
    let width = old
        .iter()
        .chain(new)
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0)
        + LABEL_GAP;
    let line = |mark: &str, (label, value): &(&str, String)| {
        format!("{:indent$}{mark}{label:<width$}{value}", "")
    };
    let painted = |color: &str, text: String| match coloring {
        Coloring::On => format!("{color}{text}{RESET}"),
        Coloring::Off => text,
    };
    let unchanged = old
        .iter()
        .filter(|field| shared(field, new))
        .map(|field| line("  ", field));
    let removed = old
        .iter()
        .filter(|field| !shared(field, new))
        .map(|field| painted(RED, line("- ", field)));
    let added = new
        .iter()
        .filter(|field| !shared(field, old))
        .map(|field| painted(GREEN, line("+ ", field)));
    unchanged.chain(removed).chain(added).collect()
}
