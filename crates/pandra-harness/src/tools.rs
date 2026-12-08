//! The title of a tool call, which the progress line, ACP clients, and session logs show alike.

use std::borrow::Cow;
use std::collections::HashSet;

use shlex::Shlex;

/// The most characters a title has.
const TITLE_LIMIT: usize = 100;
/// What ends a title that was cut.
const ELLIPSIS: char = '…';
/// The name a title of a skill load starts with, as Claude Code's Skill tool is titled.
const SKILL_TOOL: &str = "Skill";
/// The characters that end a shell word where `shlex` keeps them in it, as in
/// `cat /h/skills/a/SKILL.md;` or `(cat /h/skills/a/SKILL.md)`.
const SHELL_OPERATORS: [char; 7] = [';', '&', '|', '(', ')', '<', '>'];

/// Returns the title of a call of the tool `name` whose main argument is `argument`: `name:
/// argument`, or the name alone when the argument is absent or empty.
///
/// A title is one line of at most 100 characters: only its first line is kept, and a title that
/// had more lines or more characters is cut so that it ends with `…`.
pub fn tool_title(name: &str, argument: Option<&str>) -> String {
    let full = match argument.filter(|argument| !argument.is_empty()) {
        Some(argument) => format!("{name}: {argument}"),
        None => name.to_owned(),
    };
    let mut lines = full.lines();
    let first = lines.next().unwrap_or_default();
    if lines.next().is_none() && first.chars().count() <= TITLE_LIMIT {
        return first.to_owned();
    }
    let mut title: String = first.chars().take(TITLE_LIMIT - 1).collect();
    title.push(ELLIPSIS);
    title
}

/// The title of a call of the tool `name` with its main `argument`, and the skills it loads:
/// `Skill: <names>` when `name` is `read_tool` reading a skill path or `command_tool` running a
/// shell command that reads skill paths (each resolved by `skill`), else
/// [`tool_title(name, argument)`](tool_title).
pub fn titled_tool(
    name: &str,
    argument: Option<&str>,
    read_tool: &str,
    command_tool: &str,
    skill: impl Fn(&str) -> Option<String>,
) -> (String, Vec<String>) {
    let read = argument.and_then(|argument| {
        if name == read_tool {
            skill_read([argument], &skill)
        } else if name == command_tool {
            command_skill_read(argument, BraceLists::Expand, &skill)
        } else {
            None
        }
    });
    match read {
        Some(read) => (read.title, read.names),
        None => (tool_title(name, argument), Vec::new()),
    }
}

/// What a call that reads skill documents reads: its title and the skills it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRead {
    /// `Skill: ` and the names, cut as [`tool_title`] cuts.
    pub title: String,
    /// Every skill the call names, each once, in the order of its words.
    pub names: Vec<String>,
}

/// Whether a command's brace lists are expanded before its words are matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BraceLists {
    /// The command is a shell script, whose shell expands them.
    Expand,
    /// The command is its arguments, which no shell expands.
    AsWritten,
}

/// The longest word whose brace lists are expanded: the longest path the system opens
/// (`PATH_MAX`), so a longer word names no file the shell could read.
const MAX_EXPANDED_WORD_BYTES: usize = 4096;

/// The most words the brace lists of one command give together. As an expanded word is never
/// longer than its word, the expansion of a command holds at most 256 times 4,096 bytes.
const MAX_EXPANDED_WORDS: usize = 256;

/// Returns what a call that reads the skill documents among `words` reads: the names `skill`
/// gives for them, each once, in the order of the words, and the title `Skill: ` and the names.
/// Each word is matched as given. `None` when no word names a skill.
pub fn skill_read<S: AsRef<str>>(
    words: impl IntoIterator<Item = S>,
    skill: impl Fn(&str) -> Option<String>,
) -> Option<SkillRead> {
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for word in words {
        if let Some(name) = skill(word.as_ref())
            && seen.insert(name.clone())
        {
            names.push(name);
        }
    }
    (!names.is_empty()).then(|| SkillRead {
        title: read_title(&names),
        names,
    })
}

/// The title of a read of the skills `names`, joined only until the title passes its length.
fn read_title(names: &[String]) -> String {
    let mut shown = String::new();
    let mut length = SKILL_TOOL.len() + 2;
    for name in names {
        if !shown.is_empty() {
            shown.push_str(", ");
            length += 2;
        }
        shown.push_str(name);
        length += name.chars().count();
        if length > TITLE_LIMIT {
            break;
        }
    }
    tool_title(SKILL_TOOL, Some(&shown))
}

/// Returns the [`skill_read`] of the shell command `command`, over its words as a POSIX shell
/// splits them, each without the shell operators at its ends, and with its brace lists expanded
/// as `braces` says. A command that does not split, such as one with an open quote, is read again
/// by its whitespace, as Codex reads one.
///
/// The words are read one at a time in each pass, and the lists are counted before any word is
/// expanded, so the memory a command takes beyond one word is the at most 256 expanded words and
/// the names.
pub fn command_skill_read(
    command: &str,
    braces: BraceLists,
    skill: impl Fn(&str) -> Option<String>,
) -> Option<SkillRead> {
    let word_skill = |word: &str| skill(word.trim_matches(SHELL_OPERATORS));
    let mut lexer = Shlex::new(command);
    lexer.by_ref().for_each(drop);
    let splits = !lexer.had_error;
    let words = || -> Box<dyn Iterator<Item = Cow<'_, str>> + '_> {
        if splits {
            Box::new(Shlex::new(command).map(Cow::Owned))
        } else {
            Box::new(command.split_whitespace().map(Cow::Borrowed))
        }
    };
    if braces == BraceLists::Expand && expansions_fit(words()) {
        skill_read(words().flat_map(expanded), word_skill)
    } else {
        skill_read(words(), word_skill)
    }
}

/// A part of a word: text as written, or the body of a brace list, its items separated by `,`.
enum Part<'w> {
    Text(&'w str),
    List(&'w str),
}

/// Whether the brace lists of `words` give at most [`MAX_EXPANDED_WORDS`] words together, counted
/// word by word, stopping as soon as they give more.
fn expansions_fit<'w>(words: impl Iterator<Item = Cow<'w, str>>) -> bool {
    let mut made: usize = 0;
    for word in words {
        if let Some(parts) = brace_parts(&word) {
            made = made.saturating_add(expansion_count(&parts));
            if made > MAX_EXPANDED_WORDS {
                return false;
            }
        }
    }
    true
}

/// `word` with its brace lists expanded as the shell expands them, or `word` alone.
fn expanded(word: Cow<'_, str>) -> Vec<Cow<'_, str>> {
    if let Some(parts) = brace_parts(&word) {
        return expansion(&parts).into_iter().map(Cow::Owned).collect();
    }
    vec![word]
}

/// The parts of `word`, or `None` when it has no brace list to expand: a list is a `{`, items
/// separated by `,`, and a `}`, and holds no other list, so a word with a list inside a list, or
/// longer than [`MAX_EXPANDED_WORD_BYTES`], is matched as written. Braces around no `,`, such as
/// the range `{a..c}`, stay as written.
fn brace_parts(word: &str) -> Option<Vec<Part<'_>>> {
    if word.len() > MAX_EXPANDED_WORD_BYTES {
        return None;
    }
    let mut parts = Vec::new();
    let mut has_list = false;
    let mut rest = word;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(['{', '}']) else {
            break;
        };
        if after.as_bytes()[close] == b'{' {
            return None;
        }
        let body = &after[..close];
        if body.contains(',') {
            parts.push(Part::Text(&rest[..open]));
            parts.push(Part::List(body));
            has_list = true;
        } else {
            parts.push(Part::Text(&rest[..open + close + 2]));
        }
        rest = &after[close + 1..];
    }
    parts.push(Part::Text(rest));
    has_list.then_some(parts)
}

/// How many words `parts` expand to.
fn expansion_count(parts: &[Part<'_>]) -> usize {
    parts
        .iter()
        .map(|part| match part {
            Part::Text(_) => 1,
            Part::List(body) => body.split(',').count(),
        })
        .fold(1, usize::saturating_mul)
}

/// The words `parts` expand to, in the shell's order: the first list's items vary slowest.
fn expansion(parts: &[Part<'_>]) -> Vec<String> {
    let mut words = vec![String::new()];
    for part in parts {
        match part {
            Part::Text(text) => words.iter_mut().for_each(|word| word.push_str(text)),
            Part::List(body) => {
                words = words
                    .iter()
                    .flat_map(|word| body.split(',').map(move |item| format!("{word}{item}")))
                    .collect();
            }
        }
    }
    words
}
