//! The JSON Schemas of `pandra-guild.toml` and of a quest file, `quest.toml`, for editors and
//! agents that validate the files.
//!
//! It is generated from a model of the file as TOML writes it, with the source rules of
//! `pandra.toml`'s `[base]`. The model's comments are the descriptions editors show, so each is
//! one line.

use std::collections::BTreeMap;

use pandra_protocol::{Effort, HarnessKind, Rerun, toml_schema};
use schemars::JsonSchema;
use serde_json::Value;

use crate::definition::base_source_rules;

/// The grammar of a member, quest, step, and check name.
const NAME_PATTERN: &str = "^[a-z0-9]([a-z0-9-]{0,62}[a-z0-9])?$";

/// The guild file of a repository: its members, each under a short name, and the quests they carry out.
#[derive(JsonSchema)]
#[schemars(title = "pandra-guild.toml", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct GuildFileModel {
    /// The members, by name: 1 to 64 characters from `[a-z0-9-]`, starting and ending with a letter or digit, with no `--`.
    #[schemars(extend("propertyNames" = {"pattern": NAME_PATTERN, "not": {"pattern": "--"}}))]
    members: Option<BTreeMap<String, MemberTable>>,
    /// The quests, by name, with the grammar of a member name: each names the directory of its quest file.
    #[schemars(extend("propertyNames" = {"pattern": NAME_PATTERN, "not": {"pattern": "--"}}))]
    quests: Option<BTreeMap<String, QuestTable>>,
    /// The profiles, by name, with the grammar of a member name: a choice of some members' harness, model, and effort, applied only when a command names it.
    #[schemars(extend("propertyNames" = {"pattern": NAME_PATTERN, "not": {"pattern": "--"}}))]
    profiles: Option<BTreeMap<String, ProfileTable>>,
}

/// A profile: the members it chooses for.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct ProfileTable {
    /// The members the profile chooses for, by their names in `[members]`.
    members: Option<BTreeMap<String, ProfileMemberTable>>,
}

/// What a profile chooses for one member.
#[derive(JsonSchema)]
#[schemars(
    deny_unknown_fields,
    extend("dependentRequired" = {"model": ["harness"]})
)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct ProfileMemberTable {
    /// The harness the member runs on, as `--harness`.
    harness: Option<HarnessKind>,
    /// The model in the harness's own naming, as `--model`; it needs `harness` in the same table.
    model: Option<String>,
    /// The effort, as `--effort`, on whichever harness the member runs.
    effort: Option<Effort>,
}

/// A member: a project inside the guild file's directory (`path`), a project in a `git` repository, or a package by `oci`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields, transform = base_source_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct MemberTable {
    /// A project directory relative to the guild file's, without `..` segments, or the project's directory in a Git repository.
    path: Option<String>,
    /// A Git repository, an `https://` or `ssh://` URL.
    git: Option<String>,
    /// An agent's package in a registry, as an OCI reference with a tag, a digest, or both.
    oci: Option<String>,
    /// The Git tag to check out.
    tag: Option<String>,
    /// The Git branch to check out.
    branch: Option<String>,
    /// The Git commit to check out, in full.
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    rev: Option<String>,
    /// The skills whose whole `SKILL.md` goes into the instructions of a new session of the member, each a skill's name or `namespace:name`; the user's own `preload-skills` for the agent wins over it.
    #[schemars(rename = "preload-skills")]
    preload_skills: Option<Vec<String>>,
}

/// A quest of the guild: the directory of its quest file.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct QuestTable {
    /// The quest's directory, relative to the guild file's, without `..` segments: the quest is `quest.toml` in it.
    path: String,
}

/// A quest file: one quest of a guild, an ordered list of steps, each a turn of one member or a script.
#[derive(JsonSchema)]
#[schemars(title = "quest.toml", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct QuestFileModel {
    /// The text `guild list` shows.
    description: Option<String>,
    /// The steps in order, at least one.
    #[schemars(length(min = 1))]
    steps: Vec<StepTable>,
}

/// A step of a quest, carried out by a member or by a script.
#[derive(JsonSchema)]
#[schemars(
    rename_all = "kebab-case",
    deny_unknown_fields,
    extend("oneOf" = [
        {"required": ["member"], "not": {"required": ["run"]}},
        {"required": ["run"], "not": {"anyOf": [{"required": ["member"]}, {"required": ["prompt"]}, {"required": ["checks"]}, {"required": ["max-retries"]}, {"required": ["ask-user"]}]}}
    ]),
    extend("dependentRequired" = {"ask-user": ["output-schema"]})
)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct StepTable {
    /// The step's name, with the grammar of a member name, unique among the quest's steps and checks, and not `previous`, `end`, or `fail`.
    #[schemars(extend("pattern" = NAME_PATTERN, "not" = {"anyOf": [{"pattern": "--"}, {"enum": ["previous", "end", "fail"]}]}))]
    name: String,
    /// The member that carries out the step, a name in the guild file's `[members]`; a step has `member` or `run`.
    member: Option<String>,
    /// A script that Pandra runs with bash instead of a member, one command per line; its output is what it writes on stdout. It is not a template, so it never contains `${{`.
    #[schemars(extend("pattern" = r"\S", "not" = {"pattern": r"\$\{\{"}))]
    run: Option<String>,
    /// What is sent to the member, in which `${{ quest.prompt }}`, `${{ steps.previous.output }}`, `${{ steps.<name>.output }}`, and `${{ steps.<name>.output.<field> }}` are replaced, and nothing else is sent; without it, the previous output is sent, which in the first step is the request.
    prompt: Option<String>,
    /// A JSON Schema the step's output must match: a relative path inside the quest's directory, without `..` segments.
    output_schema: Option<String>,
    /// The checks of the step's output, which send the step back until they approve.
    checks: Option<Vec<CheckTable>>,
    /// How many times the step can be sent back, with `checks` only; 3 by default.
    max_retries: Option<u32>,
    /// When the quest stops to ask the user, chosen by the output of each turn of the step before its checks, on a member's step with `output-schema` only: the first case that matches stops it.
    #[schemars(length(min = 1))]
    ask_user: Option<Vec<AskCaseTable>>,
    /// Where the quest goes after the step, chosen by its output, with `output-schema` or `run` only: the first case that matches decides.
    #[schemars(length(min = 1))]
    next: Option<Vec<CaseTable>>,
}

/// A check of a step's output, carried out by a member or by a script, which approves when it exits 0.
#[derive(JsonSchema)]
#[schemars(
    rename_all = "kebab-case",
    deny_unknown_fields,
    extend("oneOf" = [
        {"required": ["member"], "not": {"required": ["run"]}},
        {"required": ["run"], "not": {"anyOf": [{"required": ["member"]}, {"required": ["prompt"]}, {"required": ["output-schema"]}]}}
    ])
)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct CheckTable {
    /// The check's name, with the grammar of a member name, unique among the quest's steps and checks, and not `previous`, `end`, or `fail`.
    #[schemars(extend("pattern" = NAME_PATTERN, "not" = {"anyOf": [{"pattern": "--"}, {"enum": ["previous", "end", "fail"]}]}))]
    name: String,
    /// The member that carries out the check, a name in the guild file's `[members]`; a check has `member` or `run`.
    member: Option<String>,
    /// What is sent to the member, a template as a step's prompt is; without it, the step's output is sent.
    prompt: Option<String>,
    /// A JSON Schema the check's output must match in place of the built-in one, with `member` only: a relative path inside the quest's directory, without `..` segments. It keeps a boolean `approved` and `findings` whose items have an integer `priority` from 0 to 3 and a string `message`.
    output_schema: Option<String>,
    /// A script that Pandra runs with bash instead of a member, which approves when it exits 0. It is not a template, so it never contains `${{`.
    #[schemars(extend("pattern" = r"\S", "not" = {"pattern": r"\$\{\{"}))]
    run: Option<String>,
    /// The checks of the same step that must approve before this one starts: names of checks written before it, each once.
    needs: Option<Vec<String>>,
    /// When the check runs again after the step is sent back: `changes-requested`, the default, when it asked for changes, or `always`, after every send-back.
    rerun: Option<Rerun>,
}

/// A case of `next`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct CaseTable {
    /// What to compare: `output`, the step's output.
    when: WhenTable,
    /// Where the quest goes when every field matches: `end`, `fail`, or a later step's name.
    to: String,
}

/// A case of `ask-user`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct AskCaseTable {
    /// What to compare: `output`, the step's output.
    when: AskWhenTable,
}

/// The `when` of a case of `ask-user`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct AskWhenTable {
    /// The fields of the output to compare, each a string, integer, float, boolean, or table of further fields.
    #[schemars(extend("type" = "object", "minProperties" = 1))]
    output: Value,
}

/// The `when` of a case.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct WhenTable {
    /// On a step with `output-schema`, the fields of the output to compare, each a string, integer, float, boolean, or table of further fields; on a command step without it, the string the whole output must equal.
    #[schemars(extend("type" = ["string", "object"], "minProperties" = 1))]
    output: Value,
}

/// Returns the JSON Schema of `pandra-guild.toml`, draft 2020-12, identified by its `v0` URL.
///
/// # Panics
///
/// Never in practice: a generated schema is always JSON.
pub fn guild_schema() -> Value {
    toml_schema::<GuildFileModel>(crate::PANDRA_GUILD_TOML_SCHEMA_URL)
}

/// Returns the JSON Schema of a quest file, `quest.toml`, draft 2020-12, identified by its `v0`
/// URL.
///
/// # Panics
///
/// Never in practice: a generated schema is always JSON.
pub fn quest_schema() -> Value {
    toml_schema::<QuestFileModel>(crate::QUEST_TOML_SCHEMA_URL)
}
