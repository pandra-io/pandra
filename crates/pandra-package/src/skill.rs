//! The `SKILL.md` front matter of an Agent Skill (specification section 3): the fields that make a
//! package valid, the fields that preparation and approval read, and the removal of `hooks`.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use granit_parser::{Event, Options, Parser, ScalarStyle, Span, StrInput, StructureStyle, Tag};

use crate::display::Untrusted;
use crate::names::{NameError, SkillName};

/// The most characters a skill `description` may have.
const MAX_DESCRIPTION_CHARS: usize = 1024;

/// The prefix of the tags the YAML specification defines, such as `!!str`.
const YAML_TAG_PREFIX: &str = "tag:yaml.org,2002:";

/// The plain scalars that are null: empty, `~`, and `null` in three spellings.
const NULLS: &[&str] = &["", "~", "null", "Null", "NULL"];

/// The plain scalars that YAML 1.1 readers take as booleans, in any letter case.
const BOOLEANS: &[&str] = &["y", "yes", "true", "on", "n", "no", "false", "off"];

/// The plain scalars that are an infinity or not a number, after an optional sign.
const NON_FINITE: &[&str] = &[".inf", ".Inf", ".INF", ".nan", ".NaN", ".NAN"];

/// The line that opens and closes the front matter.
const FENCE: &str = "---";

/// The root key whose hooks harnesses would register, which preparation removes.
const HOOKS_KEY: &str = "hooks";

/// The root key that lists the tools a skill pre-approves.
const ALLOWED_TOOLS_KEY: &str = "allowed-tools";

/// The key YAML 1.1 readers take as a merge of another mapping's entries.
const MERGE_KEY: &str = "<<";

/// Why a `SKILL.md` has no usable front matter.
#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    /// The file is not valid UTF-8.
    #[error("SKILL.md is not valid UTF-8")]
    NotUtf8,
    /// The file does not start with a `---` line, or the front matter has no closing `---` line.
    #[error("SKILL.md has no front matter between --- lines")]
    NoFrontMatter,
    /// The front matter is not YAML, is not one mapping, or has a `name` or `description` that
    /// is not one string.
    #[error("SKILL.md front matter is invalid: {}", Untrusted(.reason))]
    Yaml {
        /// What the parser, or the reading of `name` and `description`, reported.
        reason: String,
    },
    /// The front matter has no `name`.
    #[error("SKILL.md front matter has no name")]
    NoName,
    /// The `name` does not follow the name grammar.
    #[error(transparent)]
    Name(#[from] NameError),
    /// The front matter has no `description`.
    #[error("SKILL.md front matter has no description")]
    NoDescription,
    /// The `description` is empty or longer than 1024 characters.
    #[error("SKILL.md description has {chars} characters, not 1 to {MAX_DESCRIPTION_CHARS}")]
    DescriptionLength {
        /// The number of characters in the description.
        chars: usize,
    },
    /// `allowed-tools` is not a string, a list of strings, or null.
    #[error("SKILL.md allowed-tools is invalid: {}", Untrusted(.reason))]
    AllowedTools {
        /// What is wrong with it.
        reason: String,
    },
    /// `hooks` is not a mapping keyed by hook events, or null.
    #[error("SKILL.md hooks is invalid: {}", Untrusted(.reason))]
    Hooks {
        /// What is wrong with it.
        reason: String,
    },
    /// `hooks` cannot be removed from the text without the risk of changing anything else.
    #[error("SKILL.md hooks cannot be removed safely: {}", Untrusted(.reason))]
    HooksNotRemovable {
        /// Why not.
        reason: String,
    },
}

/// Returns the `name` of the front matter of `skill_md`, after checking the fields Agent Skills
/// requires: a `name` that follows the name grammar and a `description` of 1 to 1024 characters.
///
/// The front matter is the YAML between a first line `---` and the next line `---`. Aliases are
/// never expanded, so no key of its mapping, and neither the value of `name` nor that of
/// `description`, may be an alias. Other fields are not checked.
///
/// # Errors
///
/// Returns the [`SkillError`] for the first problem found.
pub fn skill_name(skill_md: &[u8]) -> Result<SkillName, SkillError> {
    name_in(front_matter_text(skill_md)?)
}

/// The YAML text of the front matter of `skill_md`.
fn front_matter_text(skill_md: &[u8]) -> Result<&str, SkillError> {
    let text = std::str::from_utf8(skill_md).map_err(|_| SkillError::NotUtf8)?;
    let yaml = front_matter(text).ok_or(SkillError::NoFrontMatter)?;
    Ok(&text[yaml])
}

/// The `name` the front matter `yaml` gives, checked as [`skill_name`] says.
fn name_in(yaml: &str) -> Result<SkillName, SkillError> {
    let fields = read_fields(yaml)?;
    let name = fields.name.into_text().ok_or(SkillError::NoName)?;
    let description = fields
        .description
        .into_text()
        .ok_or(SkillError::NoDescription)?;
    let chars = description.chars().count();
    if !(1..=MAX_DESCRIPTION_CHARS).contains(&chars) {
        return Err(SkillError::DescriptionLength { chars });
    }
    Ok(SkillName::try_from(name)?)
}

/// The front matter fields that preparing a skill for a harness and approving a package read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontMatter {
    name: SkillName,
    allowed_tools: Vec<String>,
    hook_events: Vec<String>,
}

impl SkillFrontMatter {
    /// The skill's `name`.
    pub fn name(&self) -> &SkillName {
        &self.name
    }

    /// The tools the skill pre-approves with `allowed-tools`, in order; empty without the field.
    pub fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }

    /// The hook events the skill's `hooks` registers, in order; empty without the field.
    pub fn hook_events(&self) -> &[String] {
        &self.hook_events
    }
}

/// Whether the front matter of `text` has the top-level key `key`: `false` when `text` has no
/// front matter or it cannot be read. The work is linear in the length of `text`.
#[must_use]
pub fn front_matter_has_key(text: &str, key: &str) -> bool {
    front_matter(text)
        .and_then(|yaml| read_root(&text[yaml]).ok().flatten())
        .is_some_and(|root| {
            root.entries
                .iter()
                .any(|entry| entry.string_key() == Some(key))
        })
}

/// The string value of the top-level key `key` of the front matter of `text`: `None` when `text`
/// has no front matter, it cannot be read, or the key is missing or not a string. The work is
/// linear in the length of `text`.
#[must_use]
pub fn front_matter_string(text: &str, key: &str) -> Option<String> {
    let root = front_matter(text).and_then(|yaml| read_root(&text[yaml]).ok().flatten())?;
    let entry = root
        .entries
        .iter()
        .find(|entry| entry.string_key() == Some(key))?;
    match entry.value.as_slice() {
        [scalar] => scalar.text_or_null().ok().flatten().map(str::to_owned),
        _ => None,
    }
}

/// Reads the front matter fields of `skill_md` that preparation and approval use.
///
/// It checks what [`skill_name`] checks, and also reads `allowed-tools` and `hooks`. A value of
/// `allowed-tools` is one string or a list of strings; each string is split at commas and at
/// whitespace outside parentheses, each entry trimmed, and empty entries dropped, as Claude Code
/// reads it, so `Read, Grep, Bash(git diff:*)` gives three entries and `Bash(git add *) Bash(git
/// commit *)` two. The hook events are the keys of the `hooks` mapping. A null value of either
/// field gives no entries.
///
/// # Errors
///
/// The errors of [`skill_name`], then [`SkillError::AllowedTools`] or [`SkillError::Hooks`] when
/// that field has another shape or appears twice. Neither makes a package invalid.
pub fn skill_front_matter(skill_md: &[u8]) -> Result<SkillFrontMatter, SkillError> {
    let yaml = front_matter_text(skill_md)?;
    let name = name_in(yaml)?;
    let entries = read_root(yaml)?.map_or_else(Vec::new, |root| root.entries);
    let mut allowed_tools = None;
    let mut hook_events = None;
    for entry in &entries {
        match entry.string_key() {
            Some(ALLOWED_TOOLS_KEY) => {
                let tools = read_allowed_tools(&entry.value);
                set_once(&mut allowed_tools, tools)
                    .map_err(|reason| SkillError::AllowedTools { reason })?;
            }
            Some(HOOKS_KEY) => {
                let events = read_hook_events(&entry.value);
                set_once(&mut hook_events, events)
                    .map_err(|reason| SkillError::Hooks { reason })?;
            }
            _ => {}
        }
    }
    Ok(SkillFrontMatter {
        name,
        allowed_tools: allowed_tools.unwrap_or_default(),
        hook_events: hook_events.unwrap_or_default(),
    })
}

/// Records the value a field read, which a key may give only once.
fn set_once(
    slot: &mut Option<Vec<String>>,
    value: Result<Vec<String>, String>,
) -> Result<(), String> {
    if slot.is_some() {
        return Err("the key appears more than once".to_owned());
    }
    *slot = Some(value?);
    Ok(())
}

/// Reads the value of `allowed-tools`: one string or a list of strings, split into entries, or
/// null for none.
fn read_allowed_tools(value: &[NodeEvent]) -> Result<Vec<String>, String> {
    let mut tools = Vec::new();
    match value {
        [scalar] => {
            if let Some(text) = scalar.text_or_null()? {
                split_tools(text, &mut tools);
            }
        }
        [
            NodeEvent::SequenceStart { .. },
            items @ ..,
            NodeEvent::SequenceEnd,
        ] => {
            for item in items {
                match item.text_or_null() {
                    Ok(Some(text)) => split_tools(text, &mut tools),
                    _ => return Err("a list item is not a string".to_owned()),
                }
            }
        }
        _ => return Err("it is not a string or a list of strings".to_owned()),
    }
    Ok(tools)
}

/// Splits one string of `allowed-tools` into entries, as Claude Code 2.1.285 does: at commas and
/// whitespace outside parentheses, which do not nest (a `)` ends them), each entry trimmed and empty
/// entries dropped.
fn split_tools(text: &str, tools: &mut Vec<String>) {
    let mut push = |entry: &str| {
        let entry = entry.trim();
        if !entry.is_empty() {
            tools.push(entry.to_owned());
        }
    };
    let mut inside = false;
    let mut start = 0;
    for (index, c) in text.char_indices() {
        match c {
            '(' => inside = true,
            ')' => inside = false,
            c if !inside && (c == ',' || c.is_whitespace()) => {
                push(&text[start..index]);
                start = index + c.len_utf8();
            }
            _ => {}
        }
    }
    push(&text[start..]);
}

/// Reads the hook events of `hooks`: the string keys of its mapping, in order, or none for null.
fn read_hook_events(value: &[NodeEvent]) -> Result<Vec<String>, String> {
    let entries = match value {
        [scalar @ NodeEvent::Scalar { .. }] if scalar.text_or_null() == Ok(None) => {
            return Ok(Vec::new());
        }
        [
            NodeEvent::MappingStart { .. },
            entries @ ..,
            NodeEvent::MappingEnd,
        ] => entries,
        _ => return Err("it is not a mapping keyed by hook events".to_owned()),
    };
    // The set finds repeats in linear time however many events a package lists; the vector keeps
    // their order.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut events: Vec<String> = Vec::new();
    for key in top_level_nodes(entries).step_by(2) {
        let event = match key {
            [scalar] => scalar.text_or_null().ok().flatten(),
            _ => None,
        }
        .ok_or_else(|| "a hook event is not a string".to_owned())?;
        if !seen.insert(event) {
            return Err(format!("the hook event {event} appears more than once"));
        }
        events.push(event.to_owned());
    }
    Ok(events)
}

/// Splits the events of a sequence of nodes into one slice per node.
fn top_level_nodes(events: &[NodeEvent]) -> impl Iterator<Item = &[NodeEvent]> {
    let mut rest = events;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut depth = 0_usize;
        let mut len = 0;
        for event in rest {
            len += 1;
            match event {
                NodeEvent::SequenceStart { .. } | NodeEvent::MappingStart { .. } => depth += 1,
                NodeEvent::SequenceEnd | NodeEvent::MappingEnd => depth = depth.saturating_sub(1),
                NodeEvent::Scalar { .. } | NodeEvent::Alias(_) => {}
            }
            if depth == 0 {
                break;
            }
        }
        let (node, after) = rest.split_at(len);
        rest = after;
        Some(node)
    })
}

/// Returns `skill_md` without the root mapping's `hooks` entry, or `None` when it has none.
///
/// The entry is removed by its position in the text, from the start of its key's line to the
/// start of the next root key's line or the end of the front matter, so comments and formatting
/// elsewhere stay byte for byte. The result is read again and must have every other root entry
/// unchanged.
///
/// # Errors
///
/// The reading errors of [`skill_name`] for text that is not UTF-8 or not YAML, and
/// [`SkillError::HooksNotRemovable`] when the root mapping is a flow mapping, when a root key is an
/// alias or a merge key (either may stand for `hooks`), when `hooks` appears twice or as a key that
/// is not a string, and when the text without the entry reads differently.
pub fn strip_hooks(skill_md: &[u8]) -> Result<Option<Vec<u8>>, SkillError> {
    let text = std::str::from_utf8(skill_md).map_err(|_| SkillError::NotUtf8)?;
    let range = front_matter(text).ok_or(SkillError::NoFrontMatter)?;
    let yaml = &text[range.clone()];
    let Some(root) = read_root(yaml)? else {
        return Ok(None);
    };
    let mut hooks = None;
    for (index, entry) in root.entries.iter().enumerate() {
        match entry.role() {
            KeyRole::Other => {}
            KeyRole::Unsafe(reason) => return Err(not_removable(reason)),
            KeyRole::Hooks if hooks.is_some() => {
                return Err(not_removable("hooks appears more than once"));
            }
            KeyRole::Hooks => hooks = Some(index),
        }
    }
    let Some(index) = hooks else {
        return Ok(None);
    };
    if root.style != StructureStyle::Block {
        return Err(not_removable("the front matter is a flow mapping"));
    }
    let start = line_start(yaml, root.entries[index].key_offset)?;
    let end = match root.entries.get(index + 1) {
        Some(next) => line_start(yaml, next.key_offset)?,
        None => yaml.len(),
    };
    if end <= start {
        return Err(not_removable("the next key does not start on a later line"));
    }
    let edited = format!("{}{}", &yaml[..start], &yaml[end..]);
    let kept = root
        .entries
        .iter()
        .enumerate()
        .filter(|&(other, _)| other != index)
        .map(|(_, entry)| entry);
    let unchanged = match read_root(&edited) {
        Ok(Some(after)) => {
            after.style == root.style && normalized(after.entries.iter()) == normalized(kept)
        }
        Ok(None) | Err(_) => false,
    };
    if !unchanged {
        return Err(not_removable(
            "the front matter without the hooks lines does not read as the other fields",
        ));
    }
    let mut stripped = Vec::with_capacity(skill_md.len());
    stripped.extend_from_slice(&skill_md[..range.start]);
    stripped.extend_from_slice(edited.as_bytes());
    stripped.extend_from_slice(&skill_md[range.end..]);
    Ok(Some(stripped))
}

/// Returns the error for `hooks` that cannot be removed safely.
fn not_removable(reason: &str) -> SkillError {
    SkillError::HooksNotRemovable {
        reason: reason.to_owned(),
    }
}

/// Returns where the line holding `offset` starts in `yaml`.
fn line_start(yaml: &str, offset: Option<usize>) -> Result<usize, SkillError> {
    let before = offset
        .and_then(|offset| yaml.get(..offset))
        .ok_or_else(|| not_removable("the parser gave no position for a key"))?;
    Ok(before.rfind('\n').map_or(0, |newline| newline + 1))
}

/// The events of `entries` in order, with anchors numbered by their first definition among them,
/// so readings of the same entries compare equal whatever anchors the rest of the text defines.
fn normalized<'e>(entries: impl Iterator<Item = &'e Entry>) -> Vec<NodeEvent> {
    let mut numbers: HashMap<usize, usize> = HashMap::new();
    let mut events = Vec::new();
    for event in entries.flat_map(|entry| entry.key.iter().chain(&entry.value)) {
        let mut event = event.clone();
        match &mut event {
            NodeEvent::Scalar { anchor, .. }
            | NodeEvent::SequenceStart { anchor, .. }
            | NodeEvent::MappingStart { anchor, .. }
                if *anchor != 0 =>
            {
                let next = numbers.len() + 1;
                *anchor = *numbers.entry(*anchor).or_insert(next);
            }
            // An alias to an anchor outside `entries` has no number.
            NodeEvent::Alias(target) => *target = numbers.get(target).copied().unwrap_or(0),
            _ => {}
        }
        events.push(event);
    }
    events
}

/// What a root key means for removing `hooks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyRole {
    /// The string `hooks`.
    Hooks,
    /// A key that may stand for `hooks` without being the string, so removal is not safe.
    Unsafe(&'static str),
    /// Any other key.
    Other,
}

/// The root mapping of the front matter, read into owned events.
#[derive(Debug)]
struct Root {
    /// Whether it is a block or a flow mapping.
    style: StructureStyle,
    /// Its entries, in order.
    entries: Vec<Entry>,
}

/// One entry of the root mapping.
#[derive(Debug)]
struct Entry {
    /// The key's events.
    key: Vec<NodeEvent>,
    /// Where the key, with its tag, starts in the front matter; `None` when the parser gives no
    /// byte offset.
    key_offset: Option<usize>,
    /// The value's events.
    value: Vec<NodeEvent>,
}

impl Entry {
    /// The key's text, when it is a string.
    fn string_key(&self) -> Option<&str> {
        match self.key.as_slice() {
            [scalar] => scalar.text_or_null().ok().flatten(),
            _ => None,
        }
    }

    /// What the key means for removing `hooks`.
    fn role(&self) -> KeyRole {
        match self.key.as_slice() {
            [NodeEvent::Alias(_)] => {
                KeyRole::Unsafe("a key is an alias, which may stand for hooks")
            }
            [
                NodeEvent::Scalar {
                    text, style, tag, ..
                },
            ] => {
                let merge_tag = tag
                    .as_ref()
                    .and_then(|tag| tag.suffix_in_namespace(YAML_TAG_PREFIX))
                    .is_some_and(|name| name == "merge");
                let plain_merge =
                    *style == ScalarStyle::Plain && tag.is_none() && text == MERGE_KEY;
                if merge_tag || plain_merge {
                    KeyRole::Unsafe("a merge key may bring in hooks")
                } else if text != HOOKS_KEY {
                    KeyRole::Other
                } else if scalar_kind(text, *style, tag.as_ref()) == ScalarKind::String {
                    KeyRole::Hooks
                } else {
                    KeyRole::Unsafe("a hooks key is not a string")
                }
            }
            _ => KeyRole::Other,
        }
    }
}

/// An event of a node, owned and without its position, so that two readings can be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NodeEvent {
    /// A scalar.
    Scalar {
        text: String,
        style: ScalarStyle,
        anchor: usize,
        tag: Option<Tag>,
    },
    /// An alias, by the anchor it names.
    Alias(usize),
    /// The start of a sequence.
    SequenceStart {
        style: StructureStyle,
        anchor: usize,
        tag: Option<Tag>,
    },
    /// The end of a sequence.
    SequenceEnd,
    /// The start of a mapping.
    MappingStart {
        style: StructureStyle,
        anchor: usize,
        tag: Option<Tag>,
    },
    /// The end of a mapping.
    MappingEnd,
}

impl NodeEvent {
    /// The scalar's text when it is a string, `None` when it is null, and an error for any other
    /// node, which an alias always is since aliases are not expanded.
    fn text_or_null(&self) -> Result<Option<&str>, String> {
        match self {
            Self::Scalar {
                text, style, tag, ..
            } => match scalar_kind(text, *style, tag.as_ref()) {
                ScalarKind::String => Ok(Some(text)),
                ScalarKind::Null => Ok(None),
                ScalarKind::Other => Err("it is not a string".to_owned()),
            },
            Self::Alias(_) => Err("it is an alias, which is not expanded".to_owned()),
            _ => Err("it is not a string".to_owned()),
        }
    }
}

/// Reads the front matter's root mapping with every entry, or `None` for an empty front matter.
///
/// Aliases are kept as aliases, so the work and the result are linear in the length of `yaml`.
fn read_root(yaml: &str) -> Result<Option<Root>, SkillError> {
    let mut events = Events::new(yaml);
    // The stream starts, then has one document or none.
    events.next()?;
    if let Event::StreamEnd = events.next()? {
        return Ok(None);
    }
    let Event::MappingStart(style, ..) = events.next()? else {
        return Err(invalid("not a mapping".to_owned()));
    };
    let mut entries = Vec::new();
    loop {
        let (first, span) = events.next_spanned()?;
        if let Event::MappingEnd = first {
            break;
        }
        let key_offset = key_offset(&span);
        let key = events.node(first)?;
        let first = events.next()?;
        let value = events.node(first)?;
        entries.push(Entry {
            key,
            key_offset,
            value,
        });
    }
    // The document ends, and no other document follows it.
    events.next()?;
    match events.next()? {
        Event::StreamEnd => Ok(Some(Root { style, entries })),
        _ => Err(invalid("more than one YAML document".to_owned())),
    }
}

/// Where a key starts: its tag when it has one before it, else the key itself.
fn key_offset(span: &Span) -> Option<usize> {
    let start = span.start.byte_offset()?;
    let tag = span.tag_start.and_then(|marker| marker.byte_offset());
    Some(tag.map_or(start, |tag| tag.min(start)))
}

/// One of the two fields of the front matter that are checked.
#[derive(Debug, Clone, Copy)]
enum Field {
    /// `name`.
    Name,
    /// `description`.
    Description,
}

impl Field {
    /// Returns the field a mapping key names, if it is the string `name` or `description`.
    fn of_key(key: &str, style: ScalarStyle, tag: Option<&Tag>) -> Option<Self> {
        [Self::Name, Self::Description]
            .into_iter()
            .find(|field| field.key() == key)
            .filter(|_| scalar_kind(key, style, tag) == ScalarKind::String)
    }

    /// The field's key.
    fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Description => "description",
        }
    }

    /// Reads the field's value, which is an error when it is not a string or null: an alias, a
    /// sequence, and a mapping never are.
    fn value(self, value: Event<'_>) -> Result<FieldValue, SkillError> {
        let reason = match value {
            Event::Scalar(text, style, _, tag) => match scalar_kind(&text, style, tag.as_deref()) {
                ScalarKind::String => return Ok(FieldValue::Text(text.into_owned())),
                ScalarKind::Null => return Ok(FieldValue::Null),
                ScalarKind::Other => "is not a string",
            },
            Event::Alias(_) => "is an alias, which is not expanded",
            _ => "is not a string",
        };
        Err(invalid(format!("`{}` {reason}", self.key())))
    }
}

/// What the front matter gives one field.
#[derive(Debug, Default)]
enum FieldValue {
    /// The key is not there.
    #[default]
    Absent,
    /// The value is null, which counts as no value but still takes the key.
    Null,
    /// The value is a string.
    Text(String),
}

impl FieldValue {
    /// Returns the string, if there is one.
    fn into_text(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            Self::Absent | Self::Null => None,
        }
    }
}

/// The values of `name` and `description`.
#[derive(Debug, Default)]
struct Fields {
    name: FieldValue,
    description: FieldValue,
}

impl Fields {
    /// Records the value of `field`, which a key may give only once.
    fn set(&mut self, field: Field, value: FieldValue) -> Result<(), SkillError> {
        let slot = match field {
            Field::Name => &mut self.name,
            Field::Description => &mut self.description,
        };
        if !matches!(slot, FieldValue::Absent) {
            return Err(invalid(format!("`{}` appears more than once", field.key())));
        }
        *slot = value;
        Ok(())
    }
}

/// Reads `name` and `description` from the YAML of the front matter in one pass over its events.
///
/// The front matter is empty or one document whose root is a mapping. Every other key is skipped
/// with everything nested in it, and aliases are never expanded, so the work is linear in the
/// length of `yaml`. An alias as a key is rejected, since telling whether it names `name` would
/// mean expanding it.
fn read_fields(yaml: &str) -> Result<Fields, SkillError> {
    let mut events = Events::new(yaml);
    let mut fields = Fields::default();
    // The stream starts, then has one document or none.
    events.next()?;
    if let Event::StreamEnd = events.next()? {
        return Ok(fields);
    }
    if !matches!(events.next()?, Event::MappingStart(..)) {
        return Err(invalid("not a mapping".to_owned()));
    }
    loop {
        let field = match events.next()? {
            Event::MappingEnd => break,
            Event::Scalar(key, style, _, tag) => Field::of_key(&key, style, tag.as_deref()),
            Event::Alias(_) => {
                return Err(invalid(
                    "a key is an alias, which is not expanded".to_owned(),
                ));
            }
            collection => {
                events.skip(&collection)?;
                None
            }
        };
        let value = events.next()?;
        match field {
            Some(field) => fields.set(field, field.value(value)?)?,
            None => events.skip(&value)?,
        }
    }
    // The document ends, and no other document follows it.
    events.next()?;
    match events.next()? {
        Event::StreamEnd => Ok(fields),
        _ => Err(invalid("more than one YAML document".to_owned())),
    }
}

/// The events of the front matter, with parse errors as [`SkillError::Yaml`].
struct Events<'a>(Parser<'a, StrInput<'a>>);

impl<'a> Events<'a> {
    /// Starts reading `yaml`.
    fn new(yaml: &'a str) -> Self {
        // A comment event would take the place of a node and shift which events are keys, so they
        // stay off even if another crate turns on granit-parser's `comments` feature.
        let mut options = Options::default();
        options.set_emit_comments(false);
        Self(Parser::new_from_str_with_options(yaml, options))
    }

    /// Returns the next event.
    fn next(&mut self) -> Result<Event<'a>, SkillError> {
        self.next_spanned().map(|(event, _)| event)
    }

    /// Returns the next event and where it is in the text.
    fn next_spanned(&mut self) -> Result<(Event<'a>, Span), SkillError> {
        match self.0.next() {
            Some(Ok(spanned)) => Ok(spanned),
            Some(Err(error)) => Err(invalid(error.to_string())),
            // The parser ends the stream with an event before it stops.
            None => Err(invalid("the event stream ended early".to_owned())),
        }
    }

    /// Reads the node that `first` starts, with everything nested in it, into owned events.
    fn node(&mut self, first: Event<'a>) -> Result<Vec<NodeEvent>, SkillError> {
        let mut events = Vec::new();
        let mut depth = 0_usize;
        let mut event = first;
        loop {
            let owned = match event {
                Event::Scalar(text, style, anchor, tag) => NodeEvent::Scalar {
                    text: text.into_owned(),
                    style,
                    anchor,
                    tag: tag.map(std::borrow::Cow::into_owned),
                },
                Event::Alias(anchor) => NodeEvent::Alias(anchor),
                Event::SequenceStart(style, anchor, tag) => {
                    depth += 1;
                    NodeEvent::SequenceStart {
                        style,
                        anchor,
                        tag: tag.map(std::borrow::Cow::into_owned),
                    }
                }
                Event::MappingStart(style, anchor, tag) => {
                    depth += 1;
                    NodeEvent::MappingStart {
                        style,
                        anchor,
                        tag: tag.map(std::borrow::Cow::into_owned),
                    }
                }
                Event::SequenceEnd if depth > 0 => {
                    depth -= 1;
                    NodeEvent::SequenceEnd
                }
                Event::MappingEnd if depth > 0 => {
                    depth -= 1;
                    NodeEvent::MappingEnd
                }
                _ => return Err(invalid("an event outside a node".to_owned())),
            };
            events.push(owned);
            if depth == 0 {
                return Ok(events);
            }
            event = self.next()?;
        }
    }

    /// Consumes the events nested in the node that `first` starts, if it starts a sequence or a
    /// mapping; a scalar or an alias is the whole node.
    fn skip(&mut self, first: &Event<'_>) -> Result<(), SkillError> {
        let mut depth = usize::from(matches!(
            first,
            Event::SequenceStart(..) | Event::MappingStart(..)
        ));
        while depth > 0 {
            match self.next()? {
                Event::SequenceStart(..) | Event::MappingStart(..) => depth += 1,
                Event::SequenceEnd | Event::MappingEnd => depth -= 1,
                _ => {}
            }
        }
        Ok(())
    }
}

/// Returns the error for front matter that is read but invalid.
fn invalid(reason: String) -> SkillError {
    SkillError::Yaml { reason }
}

/// What a scalar is, as `name` and `description` are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarKind {
    /// Text.
    String,
    /// Null, which counts as no value.
    Null,
    /// A boolean, a number, or another type that is not text.
    Other,
}

/// Decides what a scalar is.
///
/// A tag from the YAML specification decides: `!!str` is text, `!!null` is null, and any other is
/// not text; the non-specific tag `!` makes text. Otherwise a quoted or block scalar is text, and
/// a plain scalar is null (empty, `~`, or `null`), a YAML 1.1 boolean, an integer, or a float in
/// the forms [`is_boolean`], [`is_integer`], and [`is_float`] accept, or else text. Agent Skills
/// expects text, so these values are not text here. Other YAML 1.1 forms, such as sexagesimal
/// numbers (`1:30`), timestamps (`2001-12-14`), and floats with `_`, are text.
fn scalar_kind(text: &str, style: ScalarStyle, tag: Option<&Tag>) -> ScalarKind {
    if let Some(tag) = tag {
        if let Some(name) = tag.suffix_in_namespace(YAML_TAG_PREFIX) {
            return match name.as_ref() {
                "str" => ScalarKind::String,
                "null" => ScalarKind::Null,
                _ => ScalarKind::Other,
            };
        }
        if tag.handle().is_empty() && tag.suffix() == "!" {
            return ScalarKind::String;
        }
    }
    if style != ScalarStyle::Plain {
        ScalarKind::String
    } else if NULLS.contains(&text) {
        ScalarKind::Null
    } else if is_boolean(text) || is_integer(text) || is_float(text) {
        ScalarKind::Other
    } else {
        ScalarKind::String
    }
}

/// Reports whether `text` is a YAML 1.1 boolean.
fn is_boolean(text: &str) -> bool {
    BOOLEANS.iter().any(|word| text.eq_ignore_ascii_case(word))
}

/// Reports whether `text` is an integer: an optional sign, then `0x`, `0o`, or `0b` and digits of
/// that base, or decimal digits without a leading zero, with a single `_` allowed between two
/// digits, whose value fits in 64 bits (signed when negative).
fn is_integer(text: &str) -> bool {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.trim_prefix('+')),
    };
    let prefixed = [("0x", 16), ("0o", 8), ("0b", 2)]
        .into_iter()
        .find_map(|(prefix, radix)| {
            let head = unsigned.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| (radix, &unsigned[prefix.len()..]))
        });
    let (radix, digits) = match prefixed {
        Some(found) => found,
        None if unsigned.starts_with('0') && unsigned != "0" => return false,
        None => (10, unsigned),
    };
    let limit = if negative {
        1 << 63
    } else {
        u128::from(u64::MAX)
    };
    digits_value(digits, radix).is_some_and(|value| value <= limit)
}

/// Returns the value of `digits` in `radix`, where a single `_` may stand between two digits, or
/// `None` when there are no digits, another character, or more than 128 bits.
fn digits_value(digits: &str, radix: u32) -> Option<u128> {
    let bytes = digits.as_bytes();
    let mut value: Option<u128> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'_' {
            let between = index > 0
                && bytes[index - 1] != b'_'
                && bytes.get(index + 1).is_some_and(|&next| next != b'_');
            if !between {
                return None;
            }
            continue;
        }
        let digit = char::from(byte).to_digit(radix)?;
        let shifted = value.unwrap_or(0).checked_mul(u128::from(radix))?;
        value = Some(shifted.checked_add(u128::from(digit))?);
    }
    value
}

/// Reports whether `text` is a floating-point number: one Rust reads as a finite `f64`, digits too
/// large for one, or `.inf` or `.nan` after an optional sign. `inf`, `nan`, and `infinity` without
/// digits are text.
fn is_float(text: &str) -> bool {
    let unsigned = text.trim_prefix(['+', '-']);
    if NON_FINITE.contains(&unsigned) {
        return true;
    }
    match text.parse::<f64>() {
        Ok(value) if value.is_finite() => true,
        Ok(_) => unsigned.starts_with(|c: char| c.is_ascii_digit()),
        Err(_) => false,
    }
}

/// Returns where the text between the opening `---` line and the next `---` line is, if both
/// exist.
fn front_matter(text: &str) -> Option<Range<usize>> {
    let is_fence = |line: &str| line.trim_end_matches(['\n', '\r']) == FENCE;
    let (opening, rest) = text.split_once('\n')?;
    if !is_fence(opening) {
        return None;
    }
    let start = opening.len() + 1;
    let mut end = start;
    for line in rest.split_inclusive('\n') {
        if is_fence(line) {
            return Some(start..end);
        }
        end += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A named `SKILL.md` and the check its error must pass.
    type Case<'a> = (&'a str, &'a [u8], fn(&SkillError) -> bool);

    fn name_of(skill_md: &str) -> Result<SkillName, SkillError> {
        skill_name(skill_md.as_bytes())
    }

    /// What [`skill_name`] returns for the front matter `yaml`, for the rows of a table.
    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Named(&'static str),
        NoName,
        NoDescription,
        Invalid,
    }

    fn outcome(yaml: &str) -> Outcome {
        match name_of(&format!("---\n{yaml}---\n")) {
            Ok(name) if name.as_str() == "review" => Outcome::Named("review"),
            Err(SkillError::NoName) => Outcome::NoName,
            Err(SkillError::NoDescription) => Outcome::NoDescription,
            Err(SkillError::Yaml { .. }) => Outcome::Invalid,
            other => panic!("{yaml:?}: {other:?}"),
        }
    }

    /// Nested aliases that expand to far more nodes than the text has.
    fn bomb() -> String {
        let mut yaml =
            String::from("name: review\ndescription: d\nl0: &l0 [x, x, x, x, x, x, x, x, x]\n");
        for level in 1..12 {
            let previous = level - 1;
            let refs = vec![format!("*l{previous}"); 9].join(", ");
            writeln!(yaml, "l{level}: &l{level} [{refs}]").expect("writing to a string");
        }
        yaml
    }

    #[test]
    fn accepts_description_lengths_at_both_limits() {
        for chars in [1, MAX_DESCRIPTION_CHARS] {
            let md = format!(
                "---\nname: review\ndescription: {}\n---\n",
                "a".repeat(chars)
            );
            assert_eq!(name_of(&md).unwrap().as_str(), "review");
        }
    }

    #[test]
    fn counts_characters_not_bytes() {
        let md = format!(
            "---\nname: review\ndescription: {}\n---\n",
            "\u{3042}".repeat(1024)
        );
        assert!(name_of(&md).is_ok());
    }

    #[test]
    fn accepts_crlf_front_matter() {
        let md = "---\r\nname: review\r\ndescription: d\r\n---\r\nBody\r\n";
        assert_eq!(name_of(md).unwrap().as_str(), "review");
    }

    #[test]
    fn rejects_problems_with_the_matching_error() {
        let with_description = |chars| {
            format!(
                "---\nname: review\ndescription: {}\n---\n",
                "a".repeat(chars)
            )
        };
        let too_long = with_description(1025);
        let cases: Vec<Case<'_>> = vec![
            (
                "not UTF-8",
                b"---\nname: review\ndescription: \xff\n---\n",
                |e| matches!(e, SkillError::NotUtf8),
            ),
            ("no front matter", b"# Review\n", |e| {
                matches!(e, SkillError::NoFrontMatter)
            }),
            (
                "name breaks the grammar",
                b"---\nname: Review\ndescription: d\n---\n",
                |e| matches!(e, SkillError::Name(_)),
            ),
            (
                "name is a number",
                b"---\nname: 123\ndescription: d\n---\n",
                |e| matches!(e, SkillError::Yaml { .. }),
            ),
            (
                "empty description",
                b"---\nname: review\ndescription: ''\n---\n",
                |e| matches!(e, SkillError::DescriptionLength { chars: 0 }),
            ),
            ("description too long", too_long.as_bytes(), |e| {
                matches!(e, SkillError::DescriptionLength { chars: 1025 })
            }),
        ];
        for (name, md, expected) in cases {
            let error = skill_name(md).expect_err(name);
            assert!(expected(&error), "{name}: {error:?}");
        }
    }

    #[test]
    fn reads_one_mapping_and_skips_every_other_key() {
        use Outcome::*;
        let fields = "name: review\ndescription: d\n";
        let after = |rest: &str| format!("{fields}{rest}");
        let before = |rest: &str| format!("{rest}{fields}");
        for (yaml, want) in [
            (String::new(), NoName),
            // The root is not a mapping.
            ("- a\n".to_owned(), Invalid),
            (
                "{name: review, description: d}\n".to_owned(),
                Named("review"),
            ),
            (
                "\"name\": review\ndescription: d\n".to_owned(),
                Named("review"),
            ),
            // A key that is not the string `name` names another field.
            ("!!int name: review\ndescription: d\n".to_owned(), NoName),
            // Nested values, complex keys, and repeated keys of other fields are not read.
            (before("meta: {a: [1, {b: c}], d: []}\n"), Named("review")),
            (before("? [name]\n: x\n"), Named("review")),
            // A comment between a key and its value is not a node.
            (before("x: # c\n  y\n"), Named("review")),
            (after("foo: 1\nfoo: 2\n"), Named("review")),
            // An alias is skipped where it is not read, and never expanded, so this costs as much
            // as its text; expanding it would not finish.
            (bomb(), Named("review")),
            (before("x: &a review\nname: *a\n"), Invalid),
            (before("a: &k name\n*k : x\n"), Invalid),
            (after("name: other\n"), Invalid),
            // A null value counts as absent but takes the key.
            (
                "name: ~\nname: review\ndescription: d\n".to_owned(),
                Invalid,
            ),
            (after("...\n"), Named("review")),
            (after("--- x\n"), Invalid),
            (after("x: [unclosed\n"), Invalid),
        ] {
            assert_eq!(outcome(&yaml), want, "{yaml:?}");
        }
    }

    #[test]
    fn a_value_is_text_unless_yaml_readers_resolve_it_to_another_type() {
        /// What the description's value is.
        #[derive(Debug, PartialEq, Eq)]
        enum Kind {
            Text,
            Null,
            NotText,
        }
        use Kind::*;
        for (value, want) in [
            ("d", Text),
            // Null.
            ("", Null),
            ("~", Null),
            ("NULL", Null),
            ("nULL", Text),
            // YAML 1.1 booleans, in any letter case.
            ("y", NotText),
            ("Off", NotText),
            ("true", NotText),
            ("yess", Text),
            // Integers in each base, with `_` only between digits, within 64 bits.
            ("-123", NotText),
            ("+0x1F", NotText),
            ("0o17", NotText),
            ("0B101", NotText),
            ("1_000", NotText),
            ("0x", Text),
            ("0o8", Text),
            ("1__0", Text),
            ("_1", Text),
            ("1_", Text),
            // A leading zero makes decimal digits a float, so `_` after it leaves text.
            ("0_1", Text),
            ("0xFFFFFFFFFFFFFFFF", NotText),
            ("0x10000000000000000", Text),
            ("-0x8000000000000000", NotText),
            ("-0x8000000000000001", Text),
            // Floats, including digits too large for a double, and the YAML spellings of the
            // non-finite values.
            ("1.5", NotText),
            (".5", NotText),
            ("1.", NotText),
            ("012", NotText),
            ("1e999", NotText),
            ("-.Inf", NotText),
            (".NaN", NotText),
            ("inf", Text),
            ("nan", Text),
            ("1e", Text),
            ("1.5_0", Text),
            // Quoted and block scalars are text.
            ("'123'", Text),
            ("\"true\"", Text),
            ("|\n  123\n", Text),
            // Tags.
            ("!!str 123", Text),
            ("!!str ~", Text),
            ("! 123", Text),
            ("!!int '1'", NotText),
            ("!!binary aGk=", NotText),
            ("!!null x", Null),
            ("!local 123", NotText),
            ("!local ~", Null),
            ("!local x", Text),
            // Collections.
            ("[d]", NotText),
            ("{d: e}", NotText),
        ] {
            let got = match outcome(&format!("name: review\ndescription: {value}\n")) {
                Outcome::Named(_) => Text,
                Outcome::NoDescription => Null,
                Outcome::Invalid => NotText,
                Outcome::NoName => panic!("{value:?}: the name was lost"),
            };
            assert_eq!(got, want, "{value:?}");
        }
    }
}
