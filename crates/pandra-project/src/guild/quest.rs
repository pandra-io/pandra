//! The quests of a guild: each a quest file, `quest.toml` in the directory the guild file names,
//! holding an ordered list of steps that the guild's members or scripts carry out, with checks
//! that send a step back, an `ask-user` that stops the quest to ask the user, and a `next` that
//! ends the quest or skips ahead.
//!
//! A quest comes from a repository, so every rule is checked when the file is read: names, members,
//! templates and the steps they can name, the cases of `next` and `ask-user`, and schema paths.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use pandra_package::{AgentName, Digest, Untrusted};
use pandra_protocol::Rerun;
use toml_edit::TableLike;

pub(crate) mod cases;
mod digest;
mod scope;

use self::cases::{
    AskCase, Case, Compared, MAX_WHEN_PATH_BYTES, Next, RawNext, When, ask_case, case,
};
use super::QuestEntry;
use super::template::Template;
use crate::QUEST_FILE;
use crate::definition::{DefinitionErrors, Field, TableAt, Walker, parse_toml};
use crate::location::{Location, Locator};

/// The top-level keys of a quest file.
const QUEST_KEYS: &[&str] = &["description", "steps"];

/// The keys of a step.
const STEP_KEYS: &[&str] = &[
    "name",
    "member",
    "prompt",
    "output-schema",
    "checks",
    "max-retries",
    "run",
    "ask-user",
    "next",
];

/// The keys of a check.
const CHECK_KEYS: &[&str] = &[
    "name",
    "member",
    "prompt",
    "output-schema",
    "run",
    "needs",
    "rerun",
];

/// The names expressions and `to` give a meaning of their own, which no step or check takes.
const RESERVED_NAMES: [&str; 3] = ["previous", "end", "fail"];

/// How many times a step may be sent back when `max-retries` is absent.
const DEFAULT_MAX_RETRIES: u32 = 3;

/// One quest: a quest file, read as the guild file's `[quests.<name>]` table names it.
#[derive(Debug, Clone, PartialEq)]
pub struct Quest {
    /// The quest's name, the key of its table in the guild file.
    pub name: AgentName,
    /// The quest's directory as the guild file writes it, relative to the guild's directory.
    pub path: String,
    /// The text `guild list` shows.
    pub description: Option<String>,
    /// The steps in order, at least one.
    pub steps: Vec<Step>,
    /// The digest of the quest file's top-level table as TOML reads it, which a resume compares
    /// with the one the quest recorded when it started.
    pub digest: Digest,
}

/// What the field paths of one guild's `when` tables may still add up to, shared by every quest
/// file of the guild so that many small files cannot each take the whole bound.
#[derive(Debug)]
pub struct QuestBudget {
    /// The bytes left, or `None` once a `when` went past the bound, which is reported there.
    left: Option<usize>,
}

impl Default for QuestBudget {
    fn default() -> Self {
        Self {
            left: Some(MAX_WHEN_PATH_BYTES),
        }
    }
}

/// One step of a quest.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// The step's name, unique among its quest's steps and checks.
    pub name: AgentName,
    /// Who carries out the step.
    pub doer: Doer,
    /// The schema of the step's output: a relative path inside the quest's directory, without `..`
    /// segments.
    pub output_schema: Option<PathBuf>,
    /// The checks of the step's output, in file order; none for a command.
    pub checks: Vec<Check>,
    /// How many times the step may be sent back.
    pub max_retries: u32,
    /// The cases that stop the quest to ask the user, tried on the output of every turn of the
    /// step before its checks, in file order; only on a member's step with `output-schema`.
    pub ask_user: Vec<AskCase>,
    /// The cases that choose where the quest goes after the step, in file order.
    pub next: Vec<Case>,
    /// Where the step's table starts.
    pub location: Location,
}

/// One check of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The check's name, unique among its quest's steps and checks.
    pub name: AgentName,
    /// Who carries out the check.
    pub doer: Doer,
    /// The positions in the step's `checks` of the checks that must approve before this one
    /// starts, in the order written, each lower than its own.
    pub needs: Vec<usize>,
    /// When the check runs again after the step is sent back.
    pub rerun: Rerun,
    /// The schema of a member check's output in place of the built-in one: a relative path inside
    /// the quest's directory, without `..` segments.
    pub output_schema: Option<PathBuf>,
    /// Where the check's table starts.
    pub location: Location,
}

/// Who carries out a step or check: a member, or a script that Pandra runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doer {
    /// A member of the guild.
    Member {
        /// The member, a name in `[members]`.
        member: AgentName,
        /// What is sent to the member; without it, the previous output, or for a check the step's
        /// output, is sent as it is.
        prompt: Option<Template>,
    },
    /// A script, `run`, which has at least one character other than whitespace and no `${{`.
    Command {
        /// The script as written.
        run: String,
    },
}

impl Doer {
    /// Returns the member, when a member carries out the step or check.
    pub fn member(&self) -> Option<&AgentName> {
        match self {
            Self::Member { member, .. } => Some(member),
            Self::Command { .. } => None,
        }
    }

    /// Returns the prompt, when a member with a prompt carries out the step or check.
    pub fn prompt(&self) -> Option<&Template> {
        match self {
            Self::Member { prompt, .. } => prompt.as_ref(),
            Self::Command { .. } => None,
        }
    }

    /// Returns the script, when the step or check is a command.
    pub fn run(&self) -> Option<&str> {
        match self {
            Self::Member { .. } => None,
            Self::Command { run } => Some(run),
        }
    }
}

impl Quest {
    /// Parses and validates `text`, the quest file of `entry`, whose steps and checks may name
    /// the guild's `members`, charging its `when` tables to the guild's `budget`.
    ///
    /// # Errors
    ///
    /// Returns every problem in file order, each key named from the quest file's top level: text
    /// that is not TOML (that problem alone), unknown keys, and invalid steps, checks, templates,
    /// and the cases of `next`.
    pub fn parse(
        entry: &QuestEntry,
        text: &str,
        members: &BTreeSet<String>,
        budget: &mut QuestBudget,
    ) -> Result<Self, DefinitionErrors> {
        let document = parse_toml(text)?;
        let mut walker = Walker::new(Locator::new(text), QUEST_KEYS);
        let quest = quest(&mut walker, document.as_table(), members, &mut budget.left);
        match quest {
            Some((description, steps)) if walker.problem_count() == 0 => Ok(Self {
                name: entry.name.clone(),
                path: entry.path.clone(),
                description,
                steps,
                digest: digest::table_digest(document.as_table()),
            }),
            _ => Err(walker.into_errors()),
        }
    }

    /// The quest file, from the guild's directory.
    pub fn file(&self) -> PathBuf {
        Path::new(&self.path).join(QUEST_FILE)
    }

    /// Returns the index of the step named `name`, compared exactly.
    pub fn step(&self, name: &str) -> Option<usize> {
        self.steps
            .iter()
            .position(|step| step.name.as_str() == name)
    }
}

/// Where a value is written, for a problem found after its table was read.
struct Spot {
    offset: usize,
    key: String,
}

impl Spot {
    fn of(field: &Field<'_>) -> Self {
        Self {
            offset: field.value_offset(),
            key: field.path.clone(),
        }
    }
}

/// A step as read, before the names its cases go `to` are resolved and its prompts checked.
struct RawStep {
    step: Step,
    prompt: Option<Spot>,
    checks: Vec<Option<Spot>>,
    cases: Vec<(When, RawNext)>,
}

/// The keys a step and a check share, and where the keys that do not apply to a command are
/// written.
#[derive(Default)]
struct Head {
    name: Option<AgentName>,
    member: Option<AgentName>,
    prompt: Option<(Template, Spot)>,
    run: Option<String>,
    /// Whether `run` is written, even when invalid.
    command: bool,
    /// Where `member` is written.
    member_spot: Option<Spot>,
    members_only: Vec<Spot>,
}

/// Reads `text` as the name of a quest, step, or check: an agent name's grammar, reported as
/// `what`'s name, since "invalid agent name" would point at a member.
pub(super) fn named(what: &str, text: &str) -> Result<AgentName, String> {
    AgentName::from_str(text).map_err(|error| {
        format!(
            "invalid {what} name \"{}\": {}",
            Untrusted(&error.value),
            error.kind.rule()
        )
    })
}

/// A name in a check's `needs`, whose grammar error names a check rather than a member.
struct Needed(AgentName);

impl FromStr for Needed {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        named("check", text).map(Self)
    }
}

/// Reads the top-level table of a quest file: its description and its steps, or `None` after
/// reporting why they are invalid.
fn quest(
    walker: &mut Walker<'_>,
    root: &dyn TableLike,
    members: &BTreeSet<String>,
    budget: &mut Option<usize>,
) -> Option<(Option<String>, Vec<Step>)> {
    let mut description = None;
    let mut raw = None;
    let mut names = BTreeSet::new();
    for field in walker.fields("", root, QUEST_KEYS) {
        if field.key.get() == "description" {
            description = walker.string(&field).map(str::to_owned);
            continue;
        }
        // `fields` returns only `description` and `steps`.
        if is_empty_array(&field) {
            walker.invalid_value(&field, "a quest needs at least one step");
        }
        let steps: Vec<Option<RawStep>> = walker
            .tables(&field)
            .iter()
            .map(|step_at| step(walker, step_at, members, &mut names, budget))
            .collect();
        raw = Some(steps);
    }
    let Some(raw) = raw else {
        walker.missing(0, "steps");
        return None;
    };
    // A step that could not be read would shift every index after it, so `to` and the prompts
    // are checked only when every step was read.
    let raw: Vec<RawStep> = raw.into_iter().collect::<Option<_>>()?;
    Some((description, resolve(walker, raw)))
}

/// Reads one step, or returns `None` when its name or member is missing or invalid.
fn step(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    members: &BTreeSet<String>,
    names: &mut BTreeSet<String>,
    budget: &mut Option<usize>,
) -> Option<RawStep> {
    let mut head = Head::default();
    let mut output_schema = None;
    let mut checks = Vec::new();
    // The position of each check read so far, which a later check's `needs` names.
    let mut positions = BTreeMap::new();
    let mut check_prompts = Vec::new();
    let mut has_checks = false;
    let mut has_schema = false;
    let mut max_retries = None;
    let mut ask = None;
    let mut next = None;
    for field in walker.fields(&at.path, at.table, STEP_KEYS) {
        if read_head(walker, &field, members, names, &mut head) {
            continue;
        }
        match field.key.get() {
            "output-schema" => {
                // Written, even when invalid: the problem is the path, not a missing key.
                has_schema = true;
                output_schema = walker.checked(&field, schema_path);
            }
            "checks" => {
                head.members_only.push(Spot::of(&field));
                // Written, even when not tables: only an empty array leaves the step without.
                has_checks = !is_empty_array(&field);
                for check_at in walker.tables(&field) {
                    if let Some((check, prompt)) =
                        check(walker, &check_at, members, names, &positions)
                    {
                        positions.insert(check.name.clone(), checks.len());
                        checks.push(check);
                        check_prompts.push(prompt);
                    }
                }
            }
            "max-retries" => {
                head.members_only.push(Spot::of(&field));
                max_retries = Some((retries(walker, &field), Spot::of(&field)));
            }
            "ask-user" => ask = Some(field),
            // `fields` returns only the step's keys, and `next` is the last.
            _ => next = Some(field),
        }
    }
    let command = head.command;
    if let Some((_, spot)) = &max_retries
        && !has_checks
        && !command
    {
        walker.invalid(
            spot.offset,
            &spot.key,
            "applies only to a step with `checks`",
        );
    }
    // A command step without `output-schema` compares its whole output, a string.
    let compared = if command && !has_schema {
        Compared::Whole
    } else {
        Compared::Fields
    };
    let cases = next.map_or_else(Vec::new, |field| {
        if !has_schema && !command {
            walker.invalid_value(
                &field,
                "applies only to a step with `output-schema` or `run`",
            );
        }
        if is_empty_array(&field) {
            walker.invalid_value(&field, "a `next` needs at least one case");
        }
        walker
            .tables(&field)
            .iter()
            .filter_map(|case_at| case(walker, case_at, compared, budget))
            .collect()
    });
    // A command step has no session to continue, and a step without a schema no fields.
    let refused = if command {
        Some(
            "applies only to a member's step with `output-schema`: a command step has no session to continue",
        )
    } else if has_schema {
        None
    } else {
        Some("applies only to a member's step with `output-schema`")
    };
    let ask_user = ask.map_or_else(Vec::new, |field| ask_cases(walker, &field, refused, budget));
    let (name, doer, prompt) = required(walker, at, head, "a step")?;
    Some(RawStep {
        step: Step {
            name,
            doer,
            output_schema,
            checks,
            max_retries: max_retries
                .and_then(|(retries, _)| retries)
                .unwrap_or(DEFAULT_MAX_RETRIES),
            ask_user,
            next: Vec::new(),
            location: walker.locate(at.offset),
        },
        prompt,
        checks: check_prompts,
        cases,
    })
}

/// Reads the cases of a step's `ask-user`, reporting it with `refused`, why it does not apply to
/// the step, when it does not.
fn ask_cases(
    walker: &mut Walker<'_>,
    field: &Field<'_>,
    refused: Option<&str>,
    budget: &mut Option<usize>,
) -> Vec<AskCase> {
    if let Some(reason) = refused {
        walker.invalid_value(field, reason);
    }
    if is_empty_array(field) {
        walker.invalid_value(field, "an `ask-user` needs at least one case");
    }
    walker
        .tables(field)
        .iter()
        .filter_map(|case_at| ask_case(walker, case_at, budget))
        .collect()
}

/// Reads one check, with where its prompt is written; `earlier` holds the position of each check
/// of the step read before it.
fn check(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    members: &BTreeSet<String>,
    names: &mut BTreeSet<String>,
    earlier: &BTreeMap<AgentName, usize>,
) -> Option<(Check, Option<Spot>)> {
    let mut head = Head::default();
    let mut needs = Vec::new();
    let mut rerun = Rerun::default();
    let mut output_schema = None;
    for field in walker.fields(&at.path, at.table, CHECK_KEYS) {
        match field.key.get() {
            "output-schema" => {
                head.members_only.push(Spot::of(&field));
                output_schema = walker.checked(&field, schema_path);
            }
            "needs" => {
                let written = walker.exclusions(&field, |needed: &Needed| needed.0.clone());
                for Needed(name) in written.map_or_default(|written| written.names) {
                    match earlier.get(&name) {
                        Some(&position) => needs.push(position),
                        None => walker.invalid_value(
                            &field,
                            format!("`{name}` is not a check of this step written before this one"),
                        ),
                    }
                }
            }
            "rerun" => {
                rerun = walker
                    .checked(&field, |text| match text {
                        "always" => Ok(Rerun::Always),
                        "changes-requested" => Ok(Rerun::ChangesRequested),
                        _ => Err(r#"must be "always" or "changes-requested""#.to_owned()),
                    })
                    .unwrap_or_default();
            }
            // `fields` returns only the check's keys: `read_head` reads the other four.
            _ => {
                read_head(walker, &field, members, names, &mut head);
            }
        }
    }
    let (name, doer, spot) = required(walker, at, head, "a check")?;
    let check = Check {
        name,
        doer,
        needs,
        rerun,
        output_schema,
        location: walker.locate(at.offset),
    };
    Some((check, spot))
}

/// Reads `field` into `head` when it is `name`, `member`, `prompt`, or `run`, and reports whether
/// it was.
fn read_head(
    walker: &mut Walker<'_>,
    field: &Field<'_>,
    members: &BTreeSet<String>,
    names: &mut BTreeSet<String>,
    head: &mut Head,
) -> bool {
    match field.key.get() {
        "name" => {
            head.name = walker.checked(field, |text| {
                let name = named("step or check", text)?;
                if RESERVED_NAMES.contains(&text) {
                    return Err(format!(
                        "`{text}` is reserved: expressions and `to` give it a meaning of its own"
                    ));
                }
                if !names.insert(text.to_owned()) {
                    return Err(format!(
                        "`{text}` is taken by another step or check of this quest"
                    ));
                }
                Ok(name)
            });
        }
        "member" => {
            head.member_spot = Some(Spot::of(field));
            head.member = walker.checked(field, |text| {
                let name = AgentName::from_str(text).map_err(|error| error.to_string())?;
                if members.contains(text) {
                    Ok(name)
                } else {
                    Err(format!("`{text}` is not a member in `[members]`"))
                }
            });
        }
        "prompt" => {
            head.members_only.push(Spot::of(field));
            head.prompt = walker
                .checked(field, Template::parse)
                .map(|template| (template, Spot::of(field)));
        }
        "run" => {
            head.command = true;
            head.run = walker.checked(field, script);
        }
        _ => return false,
    }
    true
}

/// Checks a `run`: a script with a character other than whitespace, and no expression.
fn script(text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("must hold a command".to_owned());
    }
    if text.contains("${{") {
        return Err(
            "must not contain `${{`: a script is not a template and takes nothing from the quest"
                .to_owned(),
        );
    }
    Ok(text.to_owned())
}

/// Returns the name and doer of the step or check `what` at `at`, with where its prompt is
/// written, reporting a name or a member that is absent and the keys that do not apply to a
/// command.
fn required(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    head: Head,
    what: &str,
) -> Option<(AgentName, Doer, Option<Spot>)> {
    let command = head.command;
    report_absent(
        walker,
        at,
        [
            ("name", head.name.is_some()),
            ("member", head.member.is_some() || command),
        ],
    );
    if command {
        if let Some(spot) = &head.member_spot {
            walker.invalid(
                spot.offset,
                &spot.key,
                format!("{what} has `member` or `run`, not both"),
            );
        }
        for spot in &head.members_only {
            walker.invalid(
                spot.offset,
                &spot.key,
                format!("does not apply to {what} with `run`"),
            );
        }
    }
    let name = head.name?;
    if command {
        return Some((name, Doer::Command { run: head.run? }, None));
    }
    let (prompt, spot) = head.prompt.unzip();
    let member = head.member?;
    Some((name, Doer::Member { member, prompt }, spot))
}

/// Reports each key that was not read and is absent from the table at `at`; a key written with an
/// invalid value was reported where it is written.
fn report_absent<const N: usize>(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    keys: [(&str, bool); N],
) {
    for (key, read) in keys {
        if !read && !at.table.contains_key(key) {
            walker.missing(at.offset, &format!("{}.{key}", at.path));
        }
    }
}

/// Reports whether the value of `field` is an empty array.
fn is_empty_array(field: &Field<'_>) -> bool {
    field
        .item
        .as_array()
        .is_some_and(toml_edit::Array::is_empty)
}

/// Checks an `output-schema` path: relative, and without `..` segments.
fn schema_path(text: &str) -> Result<PathBuf, String> {
    if text.is_empty() || text.starts_with('/') || text.split('/').any(|segment| segment == "..") {
        return Err(
            "must be a relative path inside the quest's directory, without `..`".to_owned(),
        );
    }
    Ok(PathBuf::from(text))
}

/// Reads `max-retries`: an integer of 0 or more.
fn retries(walker: &mut Walker<'_>, field: &Field<'_>) -> Option<u32> {
    let value = walker.integer(field)?;
    u32::try_from(value)
        .map_err(|_| walker.invalid_value(field, format!("must be from 0 to {}", u32::MAX)))
        .ok()
}

/// Resolves each case's `to` to a later step's index and checks every prompt against the steps it can
/// name.
fn resolve(walker: &mut Walker<'_>, raw: Vec<RawStep>) -> Vec<Step> {
    let index: BTreeMap<String, usize> = raw
        .iter()
        .enumerate()
        .map(|(i, step)| (step.step.name.as_str().to_owned(), i))
        .collect();
    let mut steps = Vec::with_capacity(raw.len());
    let mut prompts = Vec::with_capacity(raw.len());
    for (i, mut step) in raw.into_iter().enumerate() {
        for (when, to) in step.cases {
            let to = match to {
                RawNext::End => Next::End,
                RawNext::Fail => Next::Fail,
                RawNext::Named(name, spot) => match index.get(&name) {
                    Some(&target) if target > i => Next::Step(target),
                    Some(_) => {
                        let reason = format!(
                            "`{}` is not after this step; `to` names only later steps",
                            Untrusted(&name)
                        );
                        walker.invalid(spot.offset, &spot.key, reason);
                        continue;
                    }
                    None => {
                        let reason = format!(
                            "`{}` is not a step of this quest; `to` takes `end`, `fail`, or a later step's name",
                            Untrusted(&name)
                        );
                        walker.invalid(spot.offset, &spot.key, reason);
                        continue;
                    }
                },
            };
            step.step.next.push(Case { when, to });
        }
        prompts.push((step.prompt, step.checks));
        steps.push(step.step);
    }
    scope::check_prompts(walker, &steps, &index, prompts);
    steps
}
