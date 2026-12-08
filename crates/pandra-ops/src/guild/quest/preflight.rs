//! The quest's preflight: every member the quest uses resolved, loaded, and planned once, every
//! schema read and compiled once, the request read and the workspace checked, all under one
//! budget and before anything is created; then the remote members approved, when they may be.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_config::{MemberPreload, MemberProfile};
use pandra_fs::{Budget, find_program};
use pandra_package::{AgentName, Digest, Escaped, Package, ShownCommand};
use pandra_project::{
    Doer, Guild, GuildError, LockedBase, MAX_PROJECT_FILE_BYTES, Member, ProjectError, Quest,
    charge_content,
};
use pandra_protocol::{
    ErrorCode, Event, InteractionMode, Issue, IssueCode, ProfileInUse, QuestId, QuestMember,
    QuestNotice, RunId, SessionId, verdict_schema,
};
use pandra_state::{QuestDefinition, QuestRecord, WorkspaceRecord};
use serde_json::{Value, json};

use self::backend::vm_member;
use super::attempt::Asked;
use super::check_schema::check_schema_issue;
use super::{QuestRequest, resume, workspace};
use crate::config::load::load;
use crate::config::nested::invocation;
use crate::error::over_budget;
use crate::guild::profile::member_preload;
use crate::guild::run::member_reference_in;
use crate::guild::trust::{approve_pinned, pinned_of, trust_command};
use crate::guild::{
    AppliedProfile, OpenedGuild, Pins, blockers, guild_path, is_approval, named, require_member,
    require_quest,
};
use crate::harness::HARNESS_PLACEHOLDER;
use crate::problems::Problems;
use crate::remedy::{config_command, config_command_elsewhere};
use crate::run::dry_run::placeholder_ids;
use crate::run::{
    AnswerValidator, DryPlan, Install, OutputSchema, OutputSchemaSource, PreflightMode,
    Preflighted, PromptChoice, RemoveOnExit, ResumePrompt, RunOptions, RunRequest, WorkspaceChoice,
    load_agent, parse_output_schema, preflight_loaded, read_prompt_choice, schema_issue,
    without_runs,
};
use crate::session::ancestry::is_nested;
use crate::{
    Confirmations, Context, Interaction, Invocation, LockfileMode, OpError, Remediation,
    resolve_agent,
};

/// What the preflight found ready: the quest, each member's reference, each step's and check's
/// schema, and the request's text.
pub(super) struct Prepared {
    /// The guild file's absolute path, as the quest's labels record it.
    pub(super) guild: String,
    /// The guild file's identity, as the quest's labels and record keep it.
    pub(super) identity: String,
    pub(super) quest: Quest,
    /// Every member the quest uses, in the order it first names them.
    pub(super) members: Vec<QuestMember>,
    /// Each step's schema, one value per distinct schema that every step naming it shares, so
    /// many steps naming one large file hold it once.
    pub(super) schemas: Vec<Option<Arc<Value>>>,
    /// Each check's schema, by step index and then the check's position: its own, or the
    /// built-in one; checks that name one schema share its value.
    pub(super) check_schemas: Vec<Vec<Arc<Value>>>,
    /// Each step's compiled schema, as `schemas` holds them, for a command step's output.
    pub(super) validators: Vec<Option<Arc<AnswerValidator>>>,
    /// The request: for a resume given a message, the request the quest kept with the message
    /// added.
    pub(super) request: String,
    /// The message a resume was given, alone; `None` for a run and a resume without one.
    pub(super) message: Option<String>,
    /// The `bash` that runs the quest's commands; `None` when it has none.
    pub(super) shell: Option<PathBuf>,
    /// The guild profile the quest applies, as its labels and record keep it.
    pub(super) profile: Option<AgentName>,
    /// Each member's values of that profile, which every run and resume of the member takes.
    pub(super) member_profiles: BTreeMap<AgentName, MemberProfile>,
    /// Each member's `preload-skills`, which a new session of the member takes.
    pub(super) member_preloads: BTreeMap<AgentName, MemberPreload>,
    /// The workspace planned for the quest, which it creates once it has its record.
    pub(super) workspace: WorkspaceRecord,
    /// The digest of the quest's definition, which the quest records for a resume to compare.
    pub(super) definition: QuestDefinition,
}

impl Prepared {
    /// The reference that runs the member `name`.
    pub(super) fn reference(&self, name: &AgentName) -> &str {
        self.members
            .iter()
            .find(|member| member.name == name.as_str())
            .map(|member| member.reference.as_str())
            .expect("the preflight planned every member the quest names")
    }

    /// The profile's values for the member `name`, if the profile has an entry for it.
    pub(super) fn profile_of(&self, name: &AgentName) -> Option<MemberProfile> {
        self.member_profiles.get(name).cloned()
    }

    /// The `preload-skills` of the member `name`, if it has the key.
    pub(super) fn preload_of(&self, name: &AgentName) -> Option<MemberPreload> {
        self.member_preloads.get(name).cloned()
    }
}

/// The prompt each member is planned with: every run of a quest sends its expanded prompt as text.
const PLANNED_PROMPT: &str = "quest";

/// The request every run of a quest's member takes: a headless run of `reference` that keeps its
/// session, in the mode the configuration gives the member, with the member's `profile` values and
/// its `preload`.
pub(super) fn member_request(
    reference: String,
    prompt: PromptChoice,
    workspace: WorkspaceChoice,
    output_schema: Option<OutputSchemaSource>,
    profile: Option<MemberProfile>,
    preload: Option<MemberPreload>,
) -> RunRequest {
    RunRequest {
        reference,
        prompt,
        prompt_append: Vec::new(),
        workspace,
        name: None,
        remove: RemoveOnExit::Keep,
        target: None,
        harness: None,
        provider: None,
        output_schema,
        lockfile: LockfileMode::Frozen,
        interaction: InteractionMode::Headless,
        options: RunOptions {
            profile,
            member_preload: preload,
            ..RunOptions::default()
        },
    }
}

/// What a preflight prepares a quest from.
#[derive(Clone, Copy)]
pub(super) enum Preparing<'a> {
    /// A new quest `id`, from the guild file found from the current directory.
    Run {
        request: &'a QuestRequest,
        id: &'a QuestId,
    },
    /// A quest carried out again, from the guild file, the definition, and the workspace its
    /// record names, and `request`, the request it keeps, with the message `prompt` gives, which
    /// the turn `waiting` asked for when the quest waits for the user.
    Resume {
        record: &'a QuestRecord,
        request: &'a str,
        prompt: Option<&'a ResumePrompt>,
        waiting: Option<&'a Asked>,
    },
}

/// The preflight of a quest, which creates nothing.
///
/// # Errors
///
/// The errors of opening the guild, `quest_not_found`, `guild_invalid` for a schema that leads out
/// of the quest's directory, `lockfile_invalid`, `package_too_large` when what the preflight reads
/// exceeds its budget, errors no issue can show, and `preflight_failed` listing every problem
/// found; then, when it asks, `interrupted` after a no.
mod backend;

pub(super) async fn prepare(cx: &Context, preparing: Preparing<'_>) -> Result<Prepared, OpError> {
    // The member checks share their builds; the quest's runs, made from the caller's context,
    // build their members again, since a step can change a project.
    let cx = &cx.keeping_builds();
    let QuestGuild {
        guild,
        file,
        identity,
        quest,
        applied,
    } = guild_and_quest(cx, preparing)?;
    // First, so whatever the preflight shows or asks follows the name and the guild file.
    announce(cx, &guild, &quest, applied.in_use(&guild));
    let mut problems = Problems::default();
    let budget = &mut cx.read_budget();
    // A resumed quest is compared with its whole definition before its members are looked up, so
    // a changed quest is refused as changed; a new quest reads its schemas after its pins, so its
    // problems are listed in that order.
    let compared = match preparing {
        Preparing::Resume { record, .. } => {
            let schemas = Schemas::read(&guild, &quest, budget, &mut problems);
            let reads = schemas.as_ref().map(|schemas| &schemas.reads).ok();
            resume::compare_definition(record, &quest, reads)?;
            Some(schemas?)
        }
        Preparing::Run { .. } => None,
    };
    let members = quest_members(&guild, &quest)?;
    let pins = read_pins(cx, &guild, &members, &mut problems)?;
    let schemas = match compared {
        Some(schemas) => schemas,
        None => Schemas::read(&guild, &quest, budget, &mut problems)?,
    };
    let (text, message, workspace) = request_and_workspace(cx, preparing, &mut problems)?;
    let (run_id, session) = placeholder_ids()?;
    let shell = command_problems(cx, &quest, &mut problems);
    let planning = Planning {
        guild: &guild,
        profile: &applied,
        run_id: &run_id,
        session: &session,
    };

    let mut listed = Vec::new();
    let mut found: Vec<(Issue, Vec<Remediation>)> = Vec::new();
    let mut unapproved: Vec<(&Member, &LockedBase, Package)> = Vec::new();
    // The read each member's planning makes too.
    let config = load(cx)?;
    for member in &members {
        // Before anything of the member is looked up, so nothing of its code runs on the host.
        if let Some((issue, steps)) = vm_member(cx, &guild, member, config.configuration()) {
            found.extend(
                named(member, [issue])
                    .into_iter()
                    .map(|issue| (issue, steps.clone())),
            );
            continue;
        }
        let pin = match &pins {
            Some(pins) => pins.of(member),
            None if member.source.is_external() => continue,
            None => None,
        };
        let planned = plan_member(cx, &planning, member, pin, budget).await;
        let (reference, plan) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                let steps = error.remediation().to_vec();
                for issue in named(member, blockers(error)?) {
                    found.push((issue, steps.clone()));
                }
                continue;
            }
        };
        listed.extend(quest_member(member, &plan, reference));
        let approval = member_issues(member, &plan, &schemas, &quest, &mut found);
        if approval && let Some(pin) = pin {
            unapproved.push((member, pin, *plan.package));
        }
    }

    settle(cx, &quest, problems, found, unapproved).await?;
    let shared = schemas.shared();
    let definition = schemas.definition(quest.digest);
    Ok(Prepared {
        guild: file,
        identity,
        quest,
        members: listed,
        schemas: schemas.values(&shared),
        check_schemas: schemas.check_values(&shared),
        validators: schemas.validators(),
        request: text,
        message,
        shell,
        profile: applied.name,
        member_profiles: applied.members,
        member_preloads: members
            .iter()
            .filter_map(|member| Some((member.name.clone(), member_preload(&guild, member)?)))
            .collect(),
        workspace: workspace.expect("a workspace that could not be planned is a problem"),
        definition,
    })
}

/// Settles what the preflight found: approves the `unapproved` members when approval is all it
/// lacks and the command may ask, and otherwise fails with `problems` and every issue `found`,
/// with the step that approves the members' packages.
///
/// # Errors
///
/// `preflight_failed` listing every problem, and the errors of asking for the approvals.
async fn settle(
    cx: &Context,
    quest: &Quest,
    mut problems: Problems,
    found: Vec<(Issue, Vec<Remediation>)>,
    unapproved: Vec<(&Member, &LockedBase, Package)>,
) -> Result<(), OpError> {
    let only_approval =
        problems.is_empty() && found.iter().all(|(issue, _)| is_approval(issue.code));
    let names: Vec<String> = unapproved
        .iter()
        .map(|(member, ..)| member.name.to_string())
        .collect();
    if only_approval && !unapproved.is_empty() && may_approve(cx) {
        let shown: Vec<&Member> = unapproved.iter().map(|(member, ..)| *member).collect();
        let mut pinned = Vec::new();
        for (member, pin, package) in unapproved {
            pinned.push(pinned_of(cx, member, pin, package)?);
        }
        approve_pinned(cx, &shown, &pinned, &names).await?;
    } else if !problems.is_empty() || !found.is_empty() {
        let trust = (!names.is_empty()).then(|| Remediation {
            command: trust_command(cx, trust_flags(cx), &names),
            needs_user: true,
            description: "approve the members' packages once you have looked at them".to_owned(),
        });
        for (issue, mut steps) in found {
            if is_approval(issue.code) {
                steps.extend(trust.clone());
            }
            problems.add(issue, steps);
        }
        let error = problems.into_error(&format!("quest {}", quest.name), Vec::new());
        return Err(without_runs(cx, error));
    }
    Ok(())
}

/// The guild file a quest's preflight opened, with the quest and the profile it applies.
struct QuestGuild {
    guild: Guild,
    /// The guild file's path, as the quest's labels and record keep it.
    file: String,
    /// The guild file's identity, as the quest's labels and record keep it.
    identity: String,
    quest: Quest,
    applied: AppliedProfile,
}

/// The guild file `preparing` names, the quest, and the profile the quest applies: for a new
/// quest, the one `--profile` names, else `PANDRA_GUILD_PROFILE`; for a resume, the one its record
/// keeps, whatever the environment names now, so every attempt runs its members as the first did.
///
/// # Errors
///
/// The errors of opening the guild, `quest_not_found`, and `profile_not_found` for a name the
/// guild does not declare; for a resume, the errors of finding its guild file and quest, and
/// `quest_changed` when the guild file no longer declares the quest or its profile.
fn guild_and_quest(cx: &Context, preparing: Preparing<'_>) -> Result<QuestGuild, OpError> {
    match preparing {
        Preparing::Run { request, .. } => {
            let opened = OpenedGuild::open(cx, &request.guild)?;
            let file = guild_path(&opened.guild)?;
            let identity = cx.guild_identity(opened.guild.dir())?;
            let quest = require_quest(&opened.guild, &request.name)?.clone();
            let applied = opened.profile(cx)?;
            Ok(QuestGuild {
                guild: opened.guild,
                file,
                identity,
                quest,
                applied,
            })
        }
        Preparing::Resume { record, .. } => {
            let guild = resume::recorded_guild(record)?;
            let quest = resume::recorded_quest(&guild, record)?;
            let chosen = record
                .profile
                .as_ref()
                .map(|name| {
                    guild
                        .file()
                        .profile(name.as_str())
                        .ok_or_else(|| resume::profile_gone(record, name))
                })
                .transpose()?;
            let applied = AppliedProfile::new(&guild, chosen);
            Ok(QuestGuild {
                guild,
                file: record.guild.clone(),
                identity: record.guild_identity.clone(),
                quest,
                applied,
            })
        }
    }
}

/// The request's text, a resume's message, and the workspace of the quest `preparing` names: a
/// new quest's read and planned, adding their problems to `problems`, and a resumed quest's as
/// its record keeps them, with the message added.
fn request_and_workspace(
    cx: &Context,
    preparing: Preparing<'_>,
    problems: &mut Problems,
) -> Result<(String, Option<String>, Option<WorkspaceRecord>), OpError> {
    match preparing {
        Preparing::Run { request, id } => {
            let text = read_request(request, problems);
            // Before any approval is written, so a workspace that cannot be planned refuses the
            // quest with nothing changed.
            let workspace = workspace::plan(cx, id, &request.workspace, problems)?;
            Ok((text, None, workspace))
        }
        Preparing::Resume {
            record,
            request,
            prompt,
            waiting,
        } => resume::recorded_request_and_workspace(cx, record, request, prompt, waiting, problems),
    }
}

/// Adds the problem of a quest that runs commands when `bash` is not on `PATH`
/// (`shell_not_found`); the `bash` found for a quest that runs commands.
fn command_problems(cx: &Context, quest: &Quest, problems: &mut Problems) -> Option<PathBuf> {
    let runs_commands = doers(quest).any(|doer| doer.member().is_none());
    let shell = runs_commands
        .then(|| find_program("bash", cx.env_vars()))
        .flatten();
    if runs_commands && shell.is_none() {
        let message = "the quest runs commands, which need bash, and bash is not on PATH";
        problems.add(bare_issue(IssueCode::ShellNotFound, message), []);
    }
    shell
}

/// An issue without details.
fn bare_issue(code: IssueCode, message: &str) -> Issue {
    Issue {
        code,
        message: message.to_owned(),
        details: None,
    }
}

/// The pins of `members`; a lockfile that is missing or stale holds back every remote member, as
/// `guild list` does, and is added to `problems`, so the `path` members and the schemas are still
/// checked.
fn read_pins(
    cx: &Context,
    guild: &Guild,
    members: &[&Member],
    problems: &mut Problems,
) -> Result<Option<Pins>, OpError> {
    match Pins::read(cx, guild, members) {
        Ok(pins) => Ok(Some(pins)),
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::LockfileMissing | ErrorCode::LockfileStale
            ) =>
        {
            let steps = error.remediation().to_vec();
            for issue in blockers(error)? {
                problems.add(issue, steps.clone());
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The request's text, read as `pandra run` reads its prompt; none is an empty request.
fn read_request(request: &QuestRequest, problems: &mut Problems) -> String {
    let Some(prompt) = request.prompt.clone() else {
        return String::new();
    };
    match read_prompt_choice(&prompt.into(), None) {
        Ok(text) => text.unwrap_or_default(),
        Err(issue) => {
            problems.add(issue, []);
            String::new()
        }
    }
}

/// Adds to `found` the problems of `member`'s `plan`, approval issues without their steps, and
/// the problem of each schema it answers with that its harness cannot take, each named and listed
/// once; whether its package needs approval.
fn member_issues(
    member: &Member,
    plan: &DryPlan,
    schemas: &Schemas,
    quest: &Quest,
    found: &mut Vec<(Issue, Vec<Remediation>)>,
) -> bool {
    let mut issues = Vec::new();
    let mut approval = false;
    for (issue, steps) in &plan.problems {
        let approves = is_approval(issue.code);
        approval |= approves;
        let steps = if approves { Vec::new() } else { steps.clone() };
        issues.push((issue.clone(), steps));
    }
    if let Some(harness) = &plan.harness {
        issues.extend(
            schemas
                .answered_by(quest, &member.name)
                .filter_map(|schema| schema_issue(harness, schema))
                .map(|issue| (issue, Vec::new())),
        );
    }
    let start = found.len();
    for (issue, steps) in issues {
        let issue = named(member, [issue]).remove(0);
        if !found[start..].iter().any(|(listed, _)| *listed == issue) {
            found.push((issue, steps));
        }
    }
    approval
}

/// `member` as the quest lists it, with the harness its `plan` runs on and the model it requests;
/// `None` when the plan has no harness, which is a problem that fails the preflight.
fn quest_member(member: &Member, plan: &DryPlan, reference: String) -> Option<QuestMember> {
    Some(QuestMember {
        name: member.name.to_string(),
        harness: plan.harness.as_ref()?.adapter.kind(),
        model: plan
            .settings
            .model
            .as_ref()
            .map(|model| model.value.clone()),
        reference,
    })
}

/// Who does the quest's steps and checks, each step before its checks.
fn doers(quest: &Quest) -> impl Iterator<Item = &Doer> {
    quest.steps.iter().flat_map(|step| {
        std::iter::once(&step.doer).chain(step.checks.iter().map(|check| &check.doer))
    })
}

/// The members the quest's steps and checks name, each once, in the order they first appear.
fn quest_members<'g>(guild: &'g Guild, quest: &Quest) -> Result<Vec<&'g Member>, OpError> {
    let mut seen = BTreeSet::new();
    let mut members = Vec::new();
    for name in doers(quest).filter_map(Doer::member) {
        if seen.insert(name.as_str()) {
            members.push(require_member(guild, name.as_str())?);
        }
    }
    Ok(members)
}

/// What every member of a quest is planned with.
struct Planning<'a> {
    guild: &'a Guild,
    /// The profile the quest applies.
    profile: &'a AppliedProfile,
    /// The placeholder IDs of the planned runs.
    run_id: &'a RunId,
    session: &'a SessionId,
}

/// Resolves, loads, and plans `member` once, charging what it reads to `budget`: its reference,
/// and the dry plan of a headless run of it with the profile's values for it.
async fn plan_member(
    cx: &Context,
    planning: &Planning<'_>,
    member: &Member,
    pin: Option<&LockedBase>,
    budget: &mut Budget,
) -> Result<(String, DryPlan), OpError> {
    let reference = member_reference_in(cx, planning.guild, member, pin, budget).await?;
    let resolved = resolve_agent(cx, &reference).await?;
    let agent = load_agent(
        cx,
        LockfileMode::Frozen,
        resolved,
        &reference,
        PreflightMode::DryRun,
        Install::No,
        budget,
    )
    .await?;
    let request = member_request(
        reference.clone(),
        PromptChoice::Text(PLANNED_PROMPT.to_owned()),
        WorkspaceChoice::Generated,
        None,
        planning.profile.of(&member.name).cloned(),
        member_preload(planning.guild, member),
    );
    let planned = Box::pin(preflight_loaded(
        &cx.for_planning(),
        &request,
        planning.run_id,
        planning.session,
        crate::config::load::load(cx)?,
        Problems::default(),
        agent,
        PreflightMode::DryRun,
    ))
    .await
    // A quest's runs take no command line of their own.
    .map_err(|error| harness_in_configuration(cx, without_runs(cx, error), member, &reference))?;
    let Preflighted::Dry(plan) = planned else {
        unreachable!("a dry run makes a dry plan");
    };
    Ok((reference, *plan))
}

/// The quest's schemas: each step's and check's value, and each distinct schema compiled once,
/// the built-in check schema among them.
struct Schemas {
    /// Each step's distinct schema, by step index; `None` for a step without one or whose schema
    /// has a problem.
    of_step: Vec<Option<usize>>,
    /// Each check's distinct schema, by step index and then the check's position: the built-in
    /// one, 0, for a check without its own and a command check; `None` for a check whose schema
    /// has a problem.
    of_check: Vec<Vec<Option<usize>>>,
    /// The distinct schemas that parse and compile, each with its compiled validator; the
    /// built-in check schema is the first.
    distinct: Vec<(OutputSchema, Arc<AnswerValidator>)>,
    /// What reading each schema file gave, by its path as the quest file writes it.
    reads: BTreeMap<PathBuf, SchemaRead>,
}

/// What reading one schema file gave, which the quest's definition is compared on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SchemaRead {
    /// The digest of the file's bytes.
    Bytes(Digest),
    /// No file is at its path.
    Missing,
    /// The file cannot be read: not a regular file, not UTF-8, too large, or an error of the
    /// operating system.
    Unreadable,
}

/// What reading one relative path gave: the distinct schema and the file's canonical path, or
/// `None` when it has a problem.
type ReadPath = Option<(usize, PathBuf)>;

impl Schemas {
    /// Reads each schema file once per path the quest file writes, charging each read to `budget`,
    /// and parses and compiles each distinct schema; a schema with a problem adds it to `problems`.
    /// A schema a check names is also held, once per path, to the fields a verdict is read from.
    fn read(
        guild: &Guild,
        quest: &Quest,
        budget: &mut Budget,
        problems: &mut Problems,
    ) -> Result<Self, OpError> {
        let verdict = serde_json::to_vec(&verdict_schema()).expect("a JSON value serializes");
        let verdict = parse_output_schema(Path::new("the check schema"), &verdict)
            .expect("the check schema is valid");
        let compiled = AnswerValidator::new(&verdict).expect("the check schema compiles");
        let mut schemas = Self {
            of_step: Vec::new(),
            of_check: Vec::new(),
            distinct: vec![(verdict, Arc::new(compiled))],
            reads: BTreeMap::new(),
        };
        // By the path as the quest file writes it, so a file many steps and checks name is read
        // once; two spellings of one file are two reads, each charged, so the bound stays a total.
        let mut read: BTreeMap<&Path, ReadPath> = BTreeMap::new();
        // The paths checks name, with whether they keep the verdict's fields, so each is checked
        // and reported once.
        let mut checked: BTreeMap<&Path, Option<usize>> = BTreeMap::new();
        for step in &quest.steps {
            let index = match step.output_schema.as_deref() {
                Some(relative) => schemas
                    .read_once(relative, &mut read, budget, problems, || {
                        guild.read_schema(quest, step)
                    })?
                    .map(|(index, _)| index),
                None => None,
            };
            schemas.of_step.push(index);
            let mut of_check = Vec::with_capacity(step.checks.len());
            for check in &step.checks {
                let Some(relative) = check.output_schema.as_deref() else {
                    of_check.push(Some(0));
                    continue;
                };
                let index = if let Some(index) = checked.get(relative) {
                    *index
                } else {
                    let found = schemas.read_once(relative, &mut read, budget, problems, || {
                        guild.read_check_schema(quest, step, check)
                    })?;
                    let index = found.and_then(|(index, path)| {
                        match check_schema_issue(&path, &schemas.distinct[index].0.value) {
                            Some(issue) => {
                                problems.add(issue, []);
                                None
                            }
                            None => Some(index),
                        }
                    });
                    checked.insert(relative, index);
                    index
                };
                of_check.push(index);
            }
            schemas.of_check.push(of_check);
        }
        Ok(schemas)
    }

    /// Reads the schema file at `relative` with `read_file`, unless an earlier step or check
    /// read it, and charges the read to `budget`.
    fn read_once<'q>(
        &mut self,
        relative: &'q Path,
        read: &mut BTreeMap<&'q Path, ReadPath>,
        budget: &mut Budget,
        problems: &mut Problems,
        read_file: impl FnOnce() -> Result<Option<(PathBuf, String)>, GuildError>,
    ) -> Result<ReadPath, OpError> {
        if let Some(found) = read.get(relative) {
            return Ok(found.clone());
        }
        let found = match read_file() {
            Ok(None) => None,
            Ok(Some((path, text))) => {
                self.reads.insert(
                    relative.to_owned(),
                    SchemaRead::Bytes(Digest::sha256(text.as_bytes())),
                );
                charge_schema(&path, u64::try_from(text.len()).unwrap_or(u64::MAX), budget)?;
                self.add(&path, &text, problems).map(|index| (index, path))
            }
            Err(GuildError::Unreadable { path, error }) => {
                let missing = matches!(&error, ProjectError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound);
                self.reads.insert(
                    relative.to_owned(),
                    if missing {
                        SchemaRead::Missing
                    } else {
                        SchemaRead::Unreadable
                    },
                );
                // A file that is not UTF-8 is read whole before it is refused, so its read counts
                // too; a file over the limit is refused before it is read.
                let size = fs::metadata(&path).map_or(0, |meta| meta.len());
                let read = if size > MAX_PROJECT_FILE_BYTES {
                    0
                } else {
                    size
                };
                charge_schema(&path, read, budget)?;
                problems.add(
                    Issue {
                        code: IssueCode::OutputSchemaInvalid,
                        message: format!(
                            "the output schema {} cannot be read: {error}",
                            Escaped(path.display())
                        ),
                        details: None,
                    },
                    [],
                );
                None
            }
            Err(error) => return Err(error.into()),
        };
        read.insert(relative, found.clone());
        Ok(found)
    }

    /// The definition of a quest whose table's digest is `table`, with each schema file it read.
    /// A file that could not be read fails the preflight, so only those read are recorded.
    fn definition(&self, table: Digest) -> QuestDefinition {
        QuestDefinition {
            table,
            schemas: self
                .reads
                .iter()
                .filter_map(|(path, read)| match read {
                    SchemaRead::Bytes(digest) => {
                        Some((path.to_string_lossy().into_owned(), *digest))
                    }
                    SchemaRead::Missing | SchemaRead::Unreadable => None,
                })
                .collect(),
        }
    }

    /// Each distinct schema's value, which [`Schemas::values`] and [`Schemas::check_values`]
    /// share, so steps and checks that name one schema hold it once.
    fn shared(&self) -> Vec<Arc<Value>> {
        self.distinct
            .iter()
            .map(|(schema, _)| Arc::new(schema.value.clone()))
            .collect()
    }

    /// Each step's schema value, `None` for a step without one or whose schema has a problem.
    fn values(&self, shared: &[Arc<Value>]) -> Vec<Option<Arc<Value>>> {
        self.of_step
            .iter()
            .map(|index| index.map(|index| Arc::clone(&shared[index])))
            .collect()
    }

    /// Each check's schema value, by step and then position: its own, or the built-in one for a
    /// check without its own and for one whose schema has a problem, which fails the preflight,
    /// so no run takes the built-in schema in its place.
    fn check_values(&self, shared: &[Arc<Value>]) -> Vec<Vec<Arc<Value>>> {
        self.of_check
            .iter()
            .map(|checks| {
                checks
                    .iter()
                    .map(|index| Arc::clone(&shared[index.unwrap_or(0)]))
                    .collect()
            })
            .collect()
    }

    /// Each step's compiled schema, as [`Schemas::values`] gives the values.
    fn validators(&self) -> Vec<Option<Arc<AnswerValidator>>> {
        self.of_step
            .iter()
            .map(|index| index.map(|index| Arc::clone(&self.distinct[index].1)))
            .collect()
    }

    /// Parses the schema file `path` holds, `text`, as a run parses the bytes it is given, and
    /// compiles it; the index of the distinct schema, or `None` after adding its problem.
    fn add(&mut self, path: &Path, text: &str, problems: &mut Problems) -> Option<usize> {
        // The run takes the value's compact bytes, which may be longer than the file's.
        let parsed = parse_output_schema(path, text.as_bytes()).and_then(|schema| {
            let compact = serde_json::to_vec(&schema.value).expect("a JSON value serializes");
            parse_output_schema(path, &compact)
        });
        let compiled = parsed.and_then(|schema| {
            AnswerValidator::new(&schema)
                .map(|validator| (schema, validator))
                .map_err(|mut issue| {
                    issue.message = issue.message.replacen(
                        "the output schema",
                        &format!("the output schema {}", Escaped(path.display())),
                        1,
                    );
                    issue
                })
        });
        match compiled {
            Ok((schema, validator)) => {
                if let Some(index) = self.distinct.iter().position(|(s, _)| *s == schema) {
                    Some(index)
                } else {
                    self.distinct.push((schema, Arc::new(validator)));
                    Some(self.distinct.len() - 1)
                }
            }
            Err(issue) => {
                problems.add(issue, []);
                None
            }
        }
    }

    /// The distinct schemas `member` answers with: the schema of each step and each check it
    /// carries out.
    fn answered_by<'s>(
        &'s self,
        quest: &Quest,
        member: &AgentName,
    ) -> impl Iterator<Item = &'s OutputSchema> + use<'s> {
        let mut indices = BTreeSet::new();
        for ((step, index), checks) in quest.steps.iter().zip(&self.of_step).zip(&self.of_check) {
            if step.doer.member() == Some(member)
                && let Some(index) = index
            {
                indices.insert(*index);
            }
            for (check, index) in step.checks.iter().zip(checks) {
                if check.doer.member() == Some(member)
                    && let Some(index) = index
                {
                    indices.insert(*index);
                }
            }
        }
        indices.into_iter().map(|index| &self.distinct[index].0)
    }
}

/// Charges the read of the schema file `path`, `bytes` long, to `budget`.
fn charge_schema(path: &Path, bytes: u64, budget: &mut Budget) -> Result<(), OpError> {
    charge_content(1, bytes, budget).map_err(|error| {
        over_budget(
            error,
            &format!("the schema file {}", Escaped(path.display())),
        )
    })
}

/// Says which quest starts, its steps and checks, its guild file, and the profile it applies.
fn announce(cx: &Context, guild: &Guild, quest: &Quest, profile: ProfileInUse) {
    cx.emit(Event::Quest(QuestNotice::Started {
        quest: quest.name.to_string(),
        steps: quest.steps.len(),
        checks: quest.steps.iter().map(|step| step.checks.len()).sum(),
        guild: guild.path(),
        profile,
    }));
}

/// The placeholder a step writes for the target the user chooses.
const TARGET_PLACEHOLDER: &str = "TARGET";

/// `error` as the quest lists it for `member`, whose agent is `reference`: `harness_ambiguous`,
/// whose message and steps choose a harness with `--harness`, which a quest does not take,
/// becomes a `preflight_failed` with the issue `harness_ambiguous` naming the agent, and a step
/// that gives the agent a target.
fn harness_in_configuration(
    cx: &Context,
    error: OpError,
    member: &Member,
    reference: &str,
) -> OpError {
    if error.code() != ErrorCode::HarnessAmbiguous {
        return error;
    }
    let candidates = error
        .details()
        .and_then(|details| details.get("candidates"))
        .cloned()
        .unwrap_or(Value::Null);
    let names: Vec<&str> = candidates
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    // A nested quest refuses to change the configuration, so the user runs the commands in a
    // shell of their own, where the inherited `PANDRA_CONFIG_FILE` may not be set. The command
    // the message names edits the same file as the step.
    let outside = nested(cx);
    let command = |args: &[&str]| {
        if outside {
            config_command_elsewhere(cx, args.iter().copied())
        } else {
            config_command(cx, args.iter().copied())
        }
    };
    let create = command(&[
        "target",
        "set",
        TARGET_PLACEHOLDER,
        "--harness",
        HARNESS_PLACEHOLDER,
    ]);
    let message = format!(
        "several harnesses are installed ({}) and no target chooses one for {}, and a quest takes no --harness: give the agent a target, which `{}` creates, or make a target the default of every agent",
        names.join(", "),
        Escaped(reference),
        ShownCommand(create.render())
    );
    let mut description = format!("give {} a target you choose", member.name);
    if outside {
        description.push_str("; this command runs outside the agent");
    }
    OpError::new(ErrorCode::PreflightFailed, message.clone())
        .with_issue(Issue {
            code: IssueCode::HarnessAmbiguous,
            message,
            details: Some(json!({ "candidates": candidates, "agent": reference })),
        })
        .with_remediation(Remediation {
            command: command(&["target", "use", TARGET_PLACEHOLDER, "--agent", reference]),
            needs_user: true,
            description,
        })
}

/// Whether the context is a nested invocation, which never approves.
pub(super) fn nested(cx: &Context) -> bool {
    invocation(cx) == Invocation::Nested || is_nested(cx)
}

/// The flags of the step that approves the members: `--yes` only where nobody can be asked, and
/// never in a nested run, whose user approves on their own terminal.
fn trust_flags(cx: &Context) -> &'static [&'static str] {
    if nested(cx) || cx.interaction() == Interaction::Terminal {
        &[]
    } else {
        &["--yes"]
    }
}

/// Whether the quest may approve its members: someone can be asked, or `--yes` answers, and it is
/// not nested.
fn may_approve(cx: &Context) -> bool {
    let can_ask =
        cx.interaction() == Interaction::Terminal || cx.confirmations() == Confirmations::AssumeYes;
    can_ask && !nested(cx)
}
