//! Parts of a configuration file a test compares whole.

/// The table of `text` whose header line is `header`, through its last line: up to the blank
/// line or the next header after it; `None` when `text` has no such table.
pub(crate) fn table(text: &str, header: &str) -> Option<String> {
    let mut lines = text.lines().skip_while(|line| *line != header);
    let mut table = format!("{}\n", lines.next()?);
    for line in lines.take_while(|line| !line.is_empty() && !line.starts_with('[')) {
        table.push_str(line);
        table.push('\n');
    }
    Some(table)
}
