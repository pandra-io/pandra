//! `pandra quest run`: runs a quest's steps in order, each a headless run of a member or a
//! script, after a preflight that checks everything the quest uses before anything starts.

pub(crate) mod ask;
mod attempt;
mod check_schema;
mod checks;
mod command;
mod history;
mod input;
mod preflight;
mod progress;
pub(crate) mod record;
pub(crate) mod resume;
mod runs;
mod step_sink;
mod workspace;

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use input::ScriptInput;
use pandra_config::MemberProfile;
use pandra_fs::CancelToken;
use pandra_package::AgentName;
use pandra_project::{Doer, ExpandError, Expr, Next, Quest, StepRef, Template, decide};
use pandra_protocol::{
    CommandLine, ErrorCode, Event, FinalAnswer, InteractionMode, Issue, IssueCode, MemberLabel,
    Outcome, QuestId, QuestLabel, QuestNotice, QuestResult, QuestStarted, RunGuildLabel,
    RunQuestLabel, RunResult, SessionId, Usage,
};
use pandra_state::{QuestLock, SOCKET_FALLBACK_ROOT, Sessions, WorkspaceKind, WorkspaceRecord};
use serde_json::{Value, json};

pub(super) use self::attempt::{Details, LatestAttempt};
pub(crate) use self::attempt::{Tail, Untold, tail_waits};
pub(super) use self::history::History;
pub(crate) use self::record::{
    QuestLineMark, kept_for_work, readable, sweep_held_quest, sweep_quests, unlisted,
};
pub(super) use self::workspace::{QuestRemoved, left_behind, remove as remove_quest_workspace};
pub(crate) use self::workspace::{protection, protection_unless_shared, users_among};

use self::ask::QuestWaiting;
use self::checks::{CheckState, Rounds, StepTurn, next_turn};
use self::preflight::{Prepared, Preparing, member_request, prepare};
use self::progress::{Position, Previous, StepSessions};
use self::record::{Created, QuestRecorder};
use self::runs::Runs;
use crate::guild::GuildOptions;
use crate::limits::exact_size;
use crate::problems::{Problems, issue};
use crate::remedy::pandra_command;
use crate::run::detach::hand_over_quest;
use crate::run::{
    OutputSchemaSource, PromptChoice, RemoveOnExit, ResumePrompt, ResumeRequest, RunOptions,
    RunOutcome, WorkspaceChoice, compose_prompt, resume_in, run_in,
};
use crate::session::SessionChoice;
use crate::{Context, OpError};

/// The exit code of a quest whose result names one no process can have.
const EXIT_FAILURE: u8 = 1;

/// The usage of a quest or a script that no run reported.
const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// The message that continues a member's turn that was cut short before the quest was resumed.
const CONTINUE: &str =
    "Your last turn ended before it was done. Continue the task from where you stopped.";

/// The message of a member's turn, a step's or a check's, that continues in its session from
/// before the resume: the resume's message alone when it has one, the fixed message otherwise.
fn cut_short(prepared: &Prepared) -> String {
    prepared
        .message
        .clone()
        .unwrap_or_else(|| CONTINUE.to_owned())
}

/// What `quest run` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestRequest {
    /// The quest to run.
    pub name: String,
    /// The request, `quest.prompt` in the templates; none is an empty request.
    pub prompt: Option<ResumePrompt>,
    /// Where the quest's runs work: one workspace for every step.
    pub workspace: WorkspaceChoice,
    /// Whether the quest's sessions are removed once it ends.
    pub remove: RemoveOnExit,
    /// The guild's options, whose profile the quest applies.
    pub guild: GuildOptions,
}

/// How a quest ended, for the command that started it.
#[derive(Debug)]
pub struct QuestEnded {
    /// The quest's result, which was also its last event.
    pub result: QuestResult,
    /// The workspace the quest created, for the `Workspace:` field; `None` when it is empty,
    /// when the quest worked in a directory of the user's, and when it is gone.
    pub workspace_notice: Option<PathBuf>,
    /// Where the work of a quest that failed or was interrupted stays; `None` when the quest
    /// completed, and when neither a session of the quest nor a workspace it created remains.
    pub work: Option<QuestWork>,
    /// The quest's lock, which keeps it running for other processes until the command has
    /// written what it writes after the quest; `None` when the quest had no ID, and when `--rm`
    /// removed its record.
    pub hold: Option<QuestLock>,
    /// The step the quest waits for the user in, and the command that answers it; `None` when it
    /// does not wait.
    pub waiting: Option<QuestWaiting>,
}

/// Where the work of a quest that failed or was interrupted stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestWork {
    /// The quest's workspace.
    pub path: PathBuf,
    /// Whether a session of the quest remains, which `guild ps -a` lists.
    pub sessions: bool,
    /// The quest's name, under which `guild ps -a` lists its sessions.
    pub name: String,
    /// The command that resumes the quest, while its record remains.
    pub resume: Option<CommandLine>,
    /// The directory to run `resume` in, when the current directory does not find the quest's
    /// guild file.
    pub resume_in: Option<PathBuf>,
}

impl QuestEnded {
    /// The exit code of the `pandra` process, as the result says.
    pub fn exit_code(&self) -> u8 {
        u8::try_from(self.result.exit_code).unwrap_or(EXIT_FAILURE)
    }
}

/// Runs the quest `request` names: its preflight, then its steps in order.
///
/// Every failure, even one before anything starts, is reported as an `error` event, and the
/// quest's `Ended` notice always comes last; so nothing is returned but the outcome.
pub async fn quest_run(cx: &Context, request: QuestRequest) -> QuestEnded {
    quest_run_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Runs the quest as [`quest_run`] does, with each run owner's control socket falling back to
/// a directory under `fallback_root`, as `run_in` puts it for tests.
pub async fn quest_run_in(cx: &Context, request: QuestRequest, fallback_root: &Path) -> QuestEnded {
    let recorder = Arc::new(QuestRecorder::new(cx.shared_events(), cx.shared_clock()));
    let cx = &cx
        .clone()
        .with_events(Arc::<QuestRecorder>::clone(&recorder));
    let mut runs = Runs::default();
    // The ID is drawn before the preflight, which plans the workspace it names; the quest has it
    // once the preflight has passed.
    let prepared = async {
        let id = QuestId::from_random_bytes(pandra_fs::random_bytes()?);
        let prepared = prepare(
            cx,
            Preparing::Run {
                request: &request,
                id: &id,
            },
        )
        .await?;
        Ok::<_, OpError>((id, prepared))
    };
    let ended = match prepared.await {
        Ok((id, prepared)) => {
            cx.emit(Event::Quest(QuestNotice::Members(prepared.members.clone())));
            Box::pin(run_steps(
                cx,
                id,
                &prepared,
                request.remove,
                fallback_root,
                &recorder,
                &mut runs,
            ))
            .await
        }
        Err(error) => Err(Stop::Error(error)),
    };
    runs.conclude(cx, request.remove, ended, fallback_root)
        .await
}

/// Why a quest stopped before its end.
enum Stop {
    /// An error of the quest itself, reported as an untagged `error` event.
    Error(OpError),
    /// A run that did not complete, whose error its own events reported; boxed, since its skills
    /// make it many times the size of the other variants.
    Run(Box<RunResult>),
    /// A case of the `ask-user` of `step` matched `answer`, the output of its turn.
    AskUser {
        step: AgentName,
        answer: FinalAnswer,
    },
}

/// Where the work of the quest `id`, named `name`, whose workspace is `workspace`, stays: its
/// workspace, while one of its sessions `named` remains in `store`, or while it is one the quest
/// created and its directory remains. A session whose record cannot be read, or every session
/// when `store` could not be opened, counts as remaining. The step that resumes the quest is
/// given while its record remains in `store`, with the guild's directory to run it in when the
/// current directory does not find the quest's guild file.
pub(crate) fn quest_work(
    cx: &Context,
    name: &AgentName,
    id: QuestId,
    workspace: &WorkspaceRecord,
    store: Option<&Sessions>,
    named: &[SessionId],
) -> Option<QuestWork> {
    let sessions = named
        .iter()
        .any(|id| store.is_none_or(|store| !matches!(store.read(id), Ok(None))));
    let path = PathBuf::from(&workspace.path);
    let created = workspace.kind != WorkspaceKind::External && path.exists();
    let record = store.and_then(|store| store.read_quest(&id).ok().flatten());
    let resume = record
        .as_ref()
        .map(|_| pandra_command(cx, ["quest", "resume", id.short().as_str()]));
    let resume_in = record
        .as_ref()
        .and_then(|record| resume::guild_elsewhere(cx, record));
    (sessions || created).then(|| QuestWork {
        path,
        sessions,
        name: name.to_string(),
        resume,
        resume_in,
    })
}

/// Runs the steps of `prepared`'s quest from the first, following each `next`, and returns the
/// quest's output: the answer of the last step that ran.
async fn run_steps(
    cx: &Context,
    id: QuestId,
    prepared: &Prepared,
    remove: RemoveOnExit,
    fallback_root: &Path,
    recorder: &QuestRecorder,
    runs: &mut Runs,
) -> Result<FinalAnswer, Stop> {
    // The quest is created before it announces its ID, so its files hold everything from its
    // `quest` event on; then its workspace, whose failure removes the record, so the quest fails
    // as one that had no ID.
    // Opened once: every script's input file is created through it too.
    let sessions = Sessions::open(cx.dirs()).map_err(|error| Stop::Error(error.into()))?;
    let Created { lock, owner } =
        record::create(cx, &sessions, id, prepared, remove, fallback_root, recorder)
            .map_err(Stop::Error)?;
    let (dir, lock) = workspace::make(cx, &id, &prepared.workspace, lock).map_err(Stop::Error)?;
    runs.created = Some(Created { lock, owner });
    runs.quest_id = Some(id);
    runs.name = Some(prepared.quest.name.clone());
    runs.workspace = Some(prepared.workspace.clone());
    let runner = begin(
        cx,
        id,
        prepared,
        1,
        None,
        dir,
        sessions,
        Vec::new(),
        fallback_root,
    )?;
    let first = Position::Fresh {
        index: 0,
        previous: None,
    };
    steps_from(&runner, first, BTreeMap::new(), runs).await
}

/// Announces the quest's attempt `attempt` working in `dir`, and the step it continues at when
/// `resumed` names one, hands the quest over with `--detach`, and returns what every run of the
/// attempt shares, with `sessions`, where its scripts' input files go, and `earlier`, the
/// sessions of the attempts before it.
#[expect(
    clippy::too_many_arguments,
    reason = "the attempt and what its runs share"
)]
fn begin<'a>(
    cx: &'a Context,
    id: QuestId,
    prepared: &'a Prepared,
    attempt: u32,
    resumed: Option<String>,
    dir: PathBuf,
    sessions: Sessions,
    earlier: Vec<StepSessions>,
    fallback_root: &'a Path,
) -> Result<Runner<'a>, Stop> {
    let started = QuestStarted {
        name: prepared.quest.name.to_string(),
        id,
        attempt,
        workspace: prepared.workspace.path.clone(),
    };
    cx.emit(Event::Quest(QuestNotice::Identified(started.clone())));
    if let Some(step) = resumed {
        cx.emit(Event::Quest(QuestNotice::Resumed { attempt, step }));
    }
    // With `--detach`, the quest goes on detached once it has its ID; its runs never detach.
    hand_over_quest(cx, &started).map_err(Stop::Error)?;
    Ok(Runner {
        cx,
        id,
        attempt,
        // Every run asks nothing and offers no command line of its own in its error.
        quiet: cx.for_quest_runs(),
        prepared,
        workspace: if prepared.workspace.kind == WorkspaceKind::External {
            WorkspaceChoice::Directory(dir.clone())
        } else {
            WorkspaceChoice::Quest(id)
        },
        dir,
        fallback_root,
        request: Value::String(prepared.request.clone()),
        sessions,
        earlier,
    })
}

/// How the first step an attempt runs starts.
enum FirstTurn {
    /// From its first turn.
    Fresh,
    /// A member's turn cut short, or one that asked the user before its owner died, continued in
    /// its session with the resume's message or the fixed message.
    Continue {
        session: SessionId,
        checks: Vec<CheckState>,
    },
    /// The step's turn ended before the attempt; its checks go on.
    Checking {
        answer: FinalAnswer,
        session: SessionId,
        checks: Vec<CheckState>,
    },
    /// The user's answer to the step, which asked after `rounds` in the attempt, or the resume's
    /// message to a step whose output failed the quest: in `session` with the message alone, or,
    /// without one, in a new session with the step's prompt and its checks from their start.
    Answer {
        session: Option<SessionId>,
        checks: Vec<CheckState>,
        rounds: Rounds,
    },
}

/// Runs the quest's steps from `position`, with `outputs` the latest output of each step that
/// ran before it, following each `next`, and returns the quest's output: the answer of the last
/// step that ran.
async fn steps_from(
    runner: &Runner<'_>,
    position: Position,
    mut outputs: BTreeMap<AgentName, Value>,
    runs: &mut Runs,
) -> Result<FinalAnswer, Stop> {
    let cx = runner.cx;
    let quest = &runner.prepared.quest;
    let (mut index, previous, mut first) = match first_of(position) {
        ControlFlow::Continue(first) => first,
        ControlFlow::Break(answer) => return Ok(answer),
    };
    let mut previous: Option<AgentName> = previous.map(|previous| {
        outputs.insert(previous.name.clone(), previous.output);
        previous.name
    });
    loop {
        let step = &quest.steps[index];
        interrupted(cx)?;
        let turn = std::mem::replace(&mut first, FirstTurn::Fresh);
        let answer = match &step.doer {
            Doer::Command { run } => {
                let input = ScriptInput {
                    request: &runner.request,
                    previous: previous
                        .as_ref()
                        .map_or(&runner.request, |name| &outputs[name]),
                    outputs: &outputs,
                };
                let answer = command::command_step(runner, index, run, input).await?;
                outputs.insert(step.name.clone(), output_of(&answer));
                answer
            }
            Doer::Member { member, prompt } => {
                let previous = previous.as_ref().and_then(|name| outputs.get(name));
                let (first, checks) = Box::pin(first_turn(
                    runner,
                    index,
                    member,
                    prompt.as_ref(),
                    turn,
                    previous,
                    &outputs,
                    runs,
                ))
                .await?;
                let output = output_of(first.answer());
                // A turn of an earlier attempt was tried when it ended.
                if let StepTurn::ThisAttempt { answer, .. } = &first {
                    ask::ask_user(runner, step, answer, &output)?;
                }
                outputs.insert(step.name.clone(), output);
                if step.checks.is_empty() {
                    first.into_answer()
                } else {
                    checks::checked(
                        runner,
                        step,
                        member,
                        index,
                        first,
                        checks,
                        &mut outputs,
                        runs,
                    )
                    .await?
                }
            }
        };
        index = match next_step(cx, quest, index, &outputs[&step.name])? {
            Some(at) => at,
            None => return Ok(answer),
        };
        previous = Some(step.name.clone());
    }
}

/// The step `position` names, the step before it, and how its first turn starts; the quest's
/// output when the position is its end.
fn first_of(position: Position) -> ControlFlow<FinalAnswer, (usize, Option<Previous>, FirstTurn)> {
    ControlFlow::Continue(match position {
        Position::Complete { answer } => return ControlFlow::Break(answer),
        Position::Fresh { index, previous } => (index, previous, FirstTurn::Fresh),
        Position::Continue {
            index,
            previous,
            session,
            checks,
        } => (index, previous, FirstTurn::Continue { session, checks }),
        Position::Waiting {
            index,
            previous,
            session,
            checks,
            rounds,
        } => (
            index,
            previous,
            FirstTurn::Answer {
                session,
                checks,
                rounds,
            },
        ),
        Position::Checking {
            index,
            previous,
            answer,
            session,
            checks,
        } => (
            index,
            previous,
            FirstTurn::Checking {
                answer,
                session,
                checks,
            },
        ),
        // The told turn is the step's first in the attempt.
        Position::Told {
            index,
            previous,
            session,
            checks,
        } => (
            index,
            previous,
            FirstTurn::Answer {
                session: Some(session),
                checks,
                rounds: Rounds {
                    turns: 0,
                    sent_back: 0,
                },
            },
        ),
    })
}

/// The first turn in the attempt of the member's step at `index`, as `turn` says, with the states
/// its checks start from: a fresh turn sends the step's prompt, in the session of an earlier
/// attempt when it had one and otherwise in a new one, a continued one the resume's message, or
/// the fixed message without one, in its session, an answer the user's message in its session,
/// and a turn of an earlier attempt runs nothing.
#[expect(
    clippy::too_many_arguments,
    reason = "the step, its turn, and the quest's state"
)]
async fn first_turn(
    runner: &Runner<'_>,
    index: usize,
    member: &AgentName,
    prompt: Option<&Template>,
    turn: FirstTurn,
    previous: Option<&Value>,
    outputs: &BTreeMap<AgentName, Value>,
    runs: &mut Runs,
) -> Result<(StepTurn, Vec<CheckState>), Stop> {
    let step = &runner.prepared.quest.steps[index];
    let prompted = || {
        runner
            .message(Subject::Step(&step.name), prompt, previous, outputs)
            .map_err(Stop::Error)
    };
    let first = Rounds {
        turns: 1,
        sent_back: 0,
    };
    let (message, start, checks, rounds) = match turn {
        FirstTurn::Checking {
            answer,
            session,
            checks,
        } => return Ok((StepTurn::Earlier(answer, session), checks)),
        FirstTurn::Continue { session, checks } => (
            cut_short(runner.prepared),
            Start::Resume(session),
            checks,
            first,
        ),
        FirstTurn::Fresh => {
            let earlier = runner.earlier.get(index);
            let start = earlier
                .and_then(|earlier| earlier.step)
                .map_or_else(|| Start::New(runner.workspace.clone()), Start::Resume);
            // A check that ran in an earlier attempt continues its session, from its first
            // round in this one.
            let checks = (0..step.checks.len())
                .map(|at| CheckState {
                    session: earlier.and_then(|earlier| earlier.checks.get(at).copied().flatten()),
                    ..CheckState::default()
                })
                .collect();
            (prompted()?, start, checks, first)
        }
        FirstTurn::Answer {
            session,
            checks,
            rounds,
        } => {
            let rounds = Rounds {
                turns: next_turn(rounds.turns, &runner.sessions.quest_events_file(&runner.id))?,
                ..rounds
            };
            if let Some(session) = session {
                let answer = runner
                    .prepared
                    .message
                    .clone()
                    .expect("a resume that answers a quest or tells a step has its message");
                (answer, Start::Resume(session), checks, rounds)
            } else {
                let checks = vec![CheckState::default(); step.checks.len()];
                let start = Start::New(runner.workspace.clone());
                (prompted()?, start, checks, rounds)
            }
        }
    };
    // From the run's first event on, the quest no longer waits for the user.
    runs.answering = None;
    let outcome = runner
        .run(
            MemberRun {
                label: &step.name,
                check_of: None,
                member,
                turn: rounds.turns,
                message,
                schema: runner.prepared.schemas[index].as_deref().cloned(),
                start,
            },
            None,
        )
        .await;
    runs.record(&outcome);
    let (answer, session) = completed(outcome)?;
    let turn = StepTurn::ThisAttempt {
        answer,
        session,
        rounds,
    };
    Ok((turn, checks))
}

/// Where the quest goes after the step `index`, whose output is `value`, as its `next` says:
/// the next step's index, or `None` when the quest ends.
fn next_step(
    cx: &Context,
    quest: &Quest,
    index: usize,
    value: &Value,
) -> Result<Option<usize>, Stop> {
    let step = &quest.steps[index];
    let next = decide(&step.next, value).map_err(|missing| {
        Stop::Error(
            OpError::new(
                ErrorCode::QuestFieldMissing,
                format!("the `next` of step {}: {missing}", step.name),
            )
            .with_details(json!({ "step": step.name, "field": missing.expression })),
        )
    })?;
    if let Some(next) = next {
        cx.emit(Event::Quest(QuestNotice::Next {
            step: step.name.to_string(),
            to: match next {
                Next::End => "end".to_owned(),
                Next::Fail => "fail".to_owned(),
                Next::Step(at) => quest.steps[*at].name.to_string(),
            },
        }));
    }
    match next {
        Some(Next::End) => Ok(None),
        Some(Next::Fail) => Err(Stop::Error(
            OpError::new(
                ErrorCode::QuestFailedByStep,
                format!("step {} failed the quest", step.name),
            )
            .with_details(json!({ "step": step.name, "output": value })),
        )),
        Some(Next::Step(at)) => Ok(Some(*at)),
        None if index + 1 == quest.steps.len() => Ok(None),
        None => Ok(Some(index + 1)),
    }
}

/// Stops the quest when it was interrupted, before its next run starts.
fn interrupted(cx: &Context) -> Result<(), Stop> {
    if cx.cancel().is_cancelled() {
        return Err(Stop::Error(OpError::new(
            ErrorCode::Interrupted,
            "the quest was interrupted",
        )));
    }
    Ok(())
}

/// The answer of a run that completed with one, and its session; any other run stops the quest
/// with its result, whose error its own events reported.
fn completed(outcome: RunOutcome) -> Result<(FinalAnswer, SessionId), Stop> {
    let succeeded = succeeded(&outcome.result);
    match (outcome.answer, outcome.result.session_id) {
        (Some(answer), Some(session)) if succeeded => Ok((answer, session)),
        _ => Err(Stop::Run(Box::new(outcome.result))),
    }
}

/// Whether a run completed and exited 0: a run whose record could not be written when it ended
/// completed and still failed.
fn succeeded(result: &RunResult) -> bool {
    result.outcome == Outcome::Completed && result.exit_code == 0
}

/// What every run of one quest shares.
struct Runner<'a> {
    /// The quest's own context, whose sink gets every event.
    cx: &'a Context,
    /// The context of every run: it asks nothing and offers no command line in its error.
    quiet: Context,
    /// The quest's ID.
    id: QuestId,
    /// The attempt every run belongs to.
    attempt: u32,
    prepared: &'a Prepared,
    /// Where every member's run works: the quest's workspace.
    workspace: WorkspaceChoice,
    /// The quest's workspace, where every command runs.
    dir: PathBuf,
    fallback_root: &'a Path,
    /// The request, `quest.prompt`.
    request: Value,
    /// The records the quest was created in, where its scripts' input files go.
    sessions: Sessions,
    /// Each step's sessions of the earlier attempts, which its first turn in this attempt goes
    /// on in; empty for a quest's first attempt.
    earlier: Vec<StepSessions>,
}

/// Where a run of a step or check starts.
enum Start {
    /// A session of its own, working where the quest works.
    New(WorkspaceChoice),
    /// Its own session again, when the step is sent back or the check runs again.
    Resume(SessionId),
}

/// One run of a step or check.
struct MemberRun<'a> {
    /// The step's or check's name, which labels its events.
    label: &'a AgentName,
    /// The step a check checks.
    check_of: Option<&'a AgentName>,
    member: &'a AgentName,
    /// 1, then 2 and up each time it runs again.
    turn: u32,
    message: String,
    schema: Option<Value>,
    start: Start,
}

impl Runner<'_> {
    /// Announces `run`, then runs it, under `self.quiet` with its events labeled, interrupted when
    /// `cancel`, if given, is cancelled.
    async fn run(&self, run: MemberRun<'_>, cancel: Option<CancelToken>) -> RunOutcome {
        let reference = self.prepared.reference(run.member);
        self.cx.emit(Event::Quest(QuestNotice::RunStarted {
            step: run.label.to_string(),
            check_of: run.check_of.map(ToString::to_string),
            member: Some(run.member.to_string()),
            run: None,
            turn: run.turn,
        }));
        let label = RunGuildLabel {
            guild: MemberLabel {
                file: self.prepared.guild.clone(),
                identity: self.prepared.identity.clone(),
                member: run.member.clone(),
                profile: self.prepared.profile.clone(),
            },
            quest: Some(RunQuestLabel {
                quest: QuestLabel {
                    name: self.prepared.quest.name.clone(),
                    id: self.id,
                    attempt: self.attempt,
                    step: run.label.clone(),
                    check_of: run.check_of.cloned(),
                },
                turn: run.turn,
            }),
        };
        let mut run_cx = self
            .quiet
            .clone()
            .with_events(Arc::new(self.step_sink(run.label)));
        if let Some(cancel) = cancel {
            run_cx = run_cx.with_cancel(cancel);
        }
        let schema = run.schema.map(OutputSchemaSource::Value);
        match run.start {
            Start::New(workspace) => {
                let mut request = member_request(
                    reference.to_owned(),
                    PromptChoice::Text(run.message),
                    workspace,
                    schema,
                    self.prepared.profile_of(run.member),
                    self.prepared.preload_of(run.member),
                );
                request.options.guild = Some(label);
                Box::pin(run_in(&run_cx, request, self.fallback_root)).await
            }
            Start::Resume(session) => {
                let profile = self.prepared.profile_of(run.member);
                let request = resume_request(session, run.message, schema, label, profile);
                Box::pin(resume_in(&run_cx, request, self.fallback_root)).await
            }
        }
    }

    /// The message of the step or check `name`: `prompt` expanded, or `previous` as it is
    /// without one, where `previous` is the output that ran before it, or the request; it may
    /// not be empty, or larger than a prompt read from standard input.
    fn message(
        &self,
        name: Subject<'_>,
        prompt: Option<&Template>,
        previous: Option<&Value>,
        outputs: &BTreeMap<AgentName, Value>,
    ) -> Result<String, OpError> {
        let previous = previous.unwrap_or(&self.request);
        let as_is = Template::previous_output();
        let template = prompt.unwrap_or(&as_is);
        let max = self.cx.limits().message_bytes;
        let expanded = template.expand(max, |expr| match expr {
            Expr::QuestPrompt => &self.request,
            Expr::Output {
                step: StepRef::Previous,
                ..
            } => previous,
            // The guild file's validation keeps a prompt to steps that ran before it.
            Expr::Output {
                step: StepRef::Named(step),
                ..
            } => outputs.get(step).unwrap_or(&Value::Null),
        });
        match expanded {
            Ok(text) => checked_message(name, text),
            Err(ExpandError::TooLarge) => Err(too_large(name, max)),
            Err(ExpandError::FieldMissing(missing)) => Err(OpError::new(
                ErrorCode::QuestFieldMissing,
                format!("the prompt of {name}: {missing}"),
            )
            .with_details(json!({ "step": name.name(), "field": missing.expression }))),
        }
    }
}

/// The step or check whose message is expanded, as errors name it.
#[derive(Clone, Copy)]
enum Subject<'a> {
    Step(&'a AgentName),
    /// A check, then the step it checks.
    Check(&'a AgentName, &'a AgentName),
}

impl Subject<'_> {
    /// The step's or check's own name.
    fn name(self) -> String {
        match self {
            Self::Step(name) | Self::Check(name, _) => name.to_string(),
        }
    }
}

impl std::fmt::Display for Subject<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Step(name) => write!(f, "step {name}"),
            Self::Check(name, step) => write!(f, "check {name} of step {step}"),
        }
    }
}

/// The request that resumes `session` with `message`, as a quest's runs all run, its run
/// labeled `guild` and given the member's `profile` values.
fn resume_request(
    session: SessionId,
    message: String,
    output_schema: Option<OutputSchemaSource>,
    guild: RunGuildLabel,
    profile: Option<MemberProfile>,
) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text(message),
        output_schema,
        interaction: InteractionMode::Headless,
        options: RunOptions {
            guild: Some(guild),
            profile,
            ..RunOptions::default()
        },
    }
}

/// `text`, the message of `subject`, unless it is empty, as a headless run's message may not
/// be.
fn checked_message(subject: Subject<'_>, text: String) -> Result<String, OpError> {
    if compose_prompt(Some(&text), &[]).is_some() {
        return Ok(text);
    }
    Err(message_problem(
        issue(
            IssueCode::PromptMissing,
            format!("the message of {subject} is empty after expansion"),
            json!({ "step": subject.name() }),
        ),
        subject,
    ))
}

/// The error of a message of `subject` larger than `max`, the bytes a message may have.
fn too_large(subject: Subject<'_>, max: usize) -> OpError {
    message_problem(
        issue(
            IssueCode::PromptInputInvalid,
            format!(
                "the message of {subject} would be larger than the {} allowed",
                exact_size(max)
            ),
            json!({ "step": subject.name(), "max_bytes": max }),
        ),
        subject,
    )
}

/// The `preflight_failed` error of `problem`, a problem of the message of `subject`, before its
/// run.
fn message_problem(problem: Issue, subject: Subject<'_>) -> OpError {
    let mut problems = Problems::default();
    problems.add(problem, []);
    problems.into_error(&subject.to_string(), Vec::new())
}

/// A step's output: the validated value of a step with a schema, else the answer's text.
fn output_of(answer: &FinalAnswer) -> Value {
    match &answer.data {
        Some(data) => data.clone(),
        None => Value::String(answer.text.clone().unwrap_or_default()),
    }
}
