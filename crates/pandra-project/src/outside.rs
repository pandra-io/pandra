//! The references in a skill's Markdown to files outside the skill's directory, which a package
//! does not carry, so the installed skill does not find them.

use std::collections::HashMap;
use std::path::Path;

use pandra_package::{Node, Tree, is_scheme};
use pandra_protocol::OutsideReference;

/// What stands in for each byte of a code span, which no link destination can hold.
const MASK: u8 = 1;

/// The texts that refer to a plugin's root, whose files are not packaged.
const ROOT_REFERENCES: [&str; 2] = ["${CLAUDE_PLUGIN_ROOT}", "${PLUGIN_ROOT}"];

/// At most this many references of one skill are kept; the rest are counted.
const MAX_LISTED_REFERENCES: usize = 20;

/// A skill's references to files outside its directory: the first 20, and how many more there
/// are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutsideReferences {
    /// The first references, in the order of the files' paths and then of their lines.
    pub listed: Vec<OutsideReference>,
    /// How many more there are.
    pub more: u32,
}

impl OutsideReferences {
    /// Keeps the reference to `target` at `file`'s `line` while fewer than
    /// [`MAX_LISTED_REFERENCES`] are kept, and counts it otherwise, so that a crafted file holds
    /// no more memory than the limit.
    fn push(&mut self, file: &str, line: u32, target: &str) {
        if self.listed.len() < MAX_LISTED_REFERENCES {
            self.listed.push(OutsideReference {
                file: file.to_owned(),
                line,
                target: target.to_owned(),
            });
        } else {
            self.more = self.more.saturating_add(1);
        }
    }
}

/// The references of the `.md` files of the skill directory `tree` to files outside it: a
/// Markdown link, image, or reference definition outside fenced code and code spans whose
/// relative target leaves the directory or whose target is an absolute path, and every mention
/// of the plugin's root, code included, since a plugin's skills name its scripts in code.
#[must_use]
pub fn outside_references(tree: &Tree) -> OutsideReferences {
    let mut found = OutsideReferences::default();
    for (path, node) in tree.iter() {
        let Node::File(file) = node else {
            continue;
        };
        let markdown = Path::new(path.as_str())
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        if markdown {
            let text = String::from_utf8_lossy(file.contents());
            references_in(path.as_str(), &text, &mut found);
        }
    }
    found
}

/// Adds to `found` the references of the Markdown `text` of the skill's file `file`.
fn references_in(file: &str, text: &str, found: &mut OutsideReferences) {
    // How deep in the skill's directory the file's own directory is.
    let depth = file.matches('/').count();
    // The opening fence's character and length while inside a fenced code block.
    let mut fence: Option<(char, usize)> = None;
    // The `[`s of the paragraph not yet closed, since a link's text can wrap onto the next line.
    let mut open = 0_usize;
    for (index, line) in text.lines().enumerate() {
        let line_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let mut push = |target: &str| found.push(file, line_number, target);
        for root in ROOT_REFERENCES {
            for (at, _) in line.match_indices(root) {
                // Up to the next `$` at most, so that the scans of a line stay apart, and
                // without the punctuation of the sentence around it.
                let token = &line[at..];
                let end = token[1..]
                    .find(|c: char| c.is_whitespace() || "`'\"()[]<>$".contains(c))
                    .map_or(token.len(), |end| end + 1);
                push(token[..end].trim_end_matches(['.', ',', ';', ':']));
            }
        }
        let content = line.trim_start_matches(' ');
        if line.len() - content.len() <= 3
            && let Some((mark, length)) = fence_run(content)
        {
            match fence {
                None => {
                    fence = Some((mark, length));
                    open = 0;
                    continue;
                }
                Some((open, open_length))
                    if mark == open
                        && length >= open_length
                        && content[length..].trim().is_empty() =>
                {
                    fence = None;
                    continue;
                }
                Some(_) => {}
            }
        }
        if fence.is_some() {
            continue;
        }
        // A blank line, or one that starts another block, ends the paragraph and the link text
        // open in it.
        let block = line.len() - content.len() <= 3 && starts_block(content);
        if line.trim().is_empty() || block {
            open = 0;
        }
        let (masked, unclosed) = without_code_spans(line);
        link_targets(&masked, &mut open, |target| {
            if leaves(depth, target) {
                push(target);
            }
        });
        // A heading ends with its line, and a backtick that nothing on the line closes may open a
        // code span that holds the brackets of the next line.
        if unclosed || block && heading(content) {
            open = 0;
        }
    }
}

/// Whether `content`, a line without its indentation, starts a block that ends a paragraph: a
/// heading, a block quote, a list item, or a thematic break or heading underline.
fn starts_block(content: &str) -> bool {
    let rest = content.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = content.len() - rest.len();
    let line = content.trim_end();
    heading(content)
        || content.starts_with('>')
        || content
            .strip_prefix(['-', '*', '+'])
            .is_some_and(ends_marker)
        || (1..=9).contains(&digits) && rest.strip_prefix(['.', ')']).is_some_and(ends_marker)
        || !line.is_empty()
            && line
                .chars()
                .all(|c| matches!(c, '-' | '=' | '*' | '_' | ' '))
}

/// Whether `content`, a line without its indentation, is an ATX heading.
fn heading(content: &str) -> bool {
    let rest = content.trim_start_matches('#');
    (1..=6).contains(&(content.len() - rest.len())) && ends_marker(rest)
}

/// Whether `rest`, what follows a block's marker, leaves the marker standing alone.
fn ends_marker(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with([' ', '\t'])
}

/// The fence character and the length of its run when `content` opens or closes a fenced code
/// block: three or more backticks, whose info string has none, or three or more tildes.
fn fence_run(content: &str) -> Option<(char, usize)> {
    let mark = content.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = content.len() - content.trim_start_matches(mark).len();
    let fits = length >= 3 && (mark == '~' || !content[length..].contains('`'));
    fits.then_some((mark, length))
}

/// `line` with each byte of each code span, a run of backticks up to the next run of the same
/// length, replaced by [`MASK`], in time linear in the line, and whether a run is left that no
/// later run closes.
fn without_code_spans(line: &str) -> (String, bool) {
    let bytes = line.as_bytes();
    // Each run of backticks as its start and length.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let length = bytes[at..].iter().take_while(|byte| **byte == b'`').count();
        if length > 0 {
            runs.push((at, length));
        }
        at += length.max(1);
    }
    // For each run, the index of the next run of the same length, which closes its span.
    let mut next_of_length: HashMap<usize, usize> = HashMap::new();
    let mut closing = vec![None; runs.len()];
    for (index, (_, length)) in runs.iter().enumerate().rev() {
        closing[index] = next_of_length.insert(*length, index);
    }
    let mut masked = bytes.to_vec();
    let mut unclosed = false;
    let mut index = 0;
    while let Some(&(start, length)) = runs.get(index) {
        if let Some(close) = closing[index] {
            masked[start..runs[close].0 + length].fill(MASK);
            index = close + 1;
        } else {
            unclosed = true;
            index += 1;
        }
    }
    // Only whole runs of ASCII backticks and what lies between them were replaced.
    (String::from_utf8(masked).unwrap_or_default(), unclosed)
}

/// Calls `found` with the target of each inline link and image of `line`, and of the reference
/// definition it is, where `open` counts the `[`s that earlier lines of the paragraph left open,
/// and is left counting those this line leaves open. Each part of the line is read a bounded
/// number of times.
fn link_targets(line: &str, open: &mut usize, mut found: impl FnMut(&str)) {
    // Past this byte no `>` closes a destination that `<` opens.
    let closes_before = line.rfind('>').unwrap_or(0);
    let content = line.trim_start_matches(' ');
    if line.len() - content.len() <= 3
        && let Some(label) = content.strip_prefix('[')
        && let Some(end) = label_end(label)
        && label[end + 1..].starts_with(':')
    {
        let text = label[end + 2..].trim_start();
        if let (_, Some(target)) = destination(text, line.len() - text.len(), closes_before) {
            found(target);
        }
    }
    // A `]` with no `[` open, as in `example](x.md)`, ends no link text.
    let bytes = line.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            // An escaped `[` opens no link text, and an escaped `]` ends none.
            b'\\' => at += 2,
            b'[' => {
                *open += 1;
                at += 1;
            }
            b']' if *open > 0 => {
                *open -= 1;
                at += 1;
                if bytes.get(at) != Some(&b'(') {
                    continue;
                }
                let rest = &line[at + 1..];
                let text = rest.trim_start();
                // Past the destination, which a link's text cannot continue.
                at += 1 + rest.len() - text.len();
                let (consumed, target) = destination(text, at, closes_before);
                at += consumed;
                if let Some(target) = target {
                    found(target);
                }
            }
            _ => at += 1,
        }
    }
}

/// Where the `]` that ends a reference definition's `label` is, the label following its `[`: the
/// first `]` no backslash escapes, unless an unescaped `[` comes before it.
fn label_end(label: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, byte) in label.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'[' => return None,
            b']' => return Some(at),
            _ => {}
        }
    }
    None
}

/// How many bytes the link destination at the start of `text` takes, `text` starting at byte
/// `offset` of its line, and the destination, if it is one: up to `>` when it starts with `<` and
/// the line has a `>` after it (at byte `closes_before`), otherwise up to whitespace, a code span,
/// or a `)` that closes no `(` of its own.
fn destination(text: &str, offset: usize, closes_before: usize) -> (usize, Option<&str>) {
    if let Some(inner) = text.strip_prefix('<') {
        if offset >= closes_before {
            return (0, None);
        }
        let Some(end) = inner.find('>') else {
            return (0, None);
        };
        let target = &inner[..end];
        let valid = !target.is_empty() && !target.contains(char::from(MASK));
        return (end + 2, valid.then_some(target));
    }
    let mut depth = 0_u32;
    let mut escaped = false;
    let mut end = text.len();
    for (at, c) in text.char_indices() {
        match c {
            // A backslash escapes only punctuation, never what ends a destination.
            c if c.is_whitespace() || c == char::from(MASK) => {
                end = at;
                break;
            }
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => {
                end = at;
                break;
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    (end, (end > 0).then(|| &text[..end]))
}

/// Whether `target`, resolved against a directory `depth` levels deep inside the skill, lies
/// outside the skill's directory. A URL with a scheme or an authority and a fragment alone stay.
fn leaves(depth: usize, target: &str) -> bool {
    if target.starts_with('#') || target.starts_with("//") || has_scheme(target) {
        return false;
    }
    let path = target.split(['#', '?']).next().unwrap_or_default();
    if path.starts_with('/') {
        return true;
    }
    let mut depth = depth;
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." if depth == 0 => return true,
            ".." => depth -= 1,
            _ => depth += 1,
        }
    }
    false
}

/// Whether `target` starts with a URI scheme and its colon (RFC 3986, section 3.1).
fn has_scheme(target: &str) -> bool {
    target
        .split_once(':')
        .is_some_and(|(scheme, _)| is_scheme(scheme))
}
