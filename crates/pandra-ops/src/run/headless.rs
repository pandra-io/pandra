//! The headless run: one prompt to a new session's harness, its answer, and the session kept or
//! removed.
//!
//! The run checks everything first, then prepares the package's assets, and only then begins: it
//! records itself, creates the session under the store-wide lock (publishing a project's build
//! there, so it lives as long as the session), reports it, launches the harness, hands it the
//! prompt, and ends it. Every step after the run began ends with the run finished, so its records
//! say how it ended; the session is `idle` when the harness left a conversation to resume and
//! `unavailable` otherwise. Everything is reported as events in a fixed order, the error, when
//! there is one, and then the result last, after every record and after `--rm`.

use std::path::{Path, PathBuf};

use pandra_harness::ConversationStart;
use pandra_protocol::{
    FinalAnswer, InstructionsMode, InteractionMode, RefusedDestination, RunId, RunResult,
};

use super::vm::start::stop_vm;
use pandra_state::{AgentRef, SOCKET_FALLBACK_ROOT, Store};

use super::detach::hand_over;
use super::kept::keeping_events;
use super::link::{ParentLink, reserve_place};
use super::opening::{begin_run, open_new_session, warn_built};
use super::plan::RunPlan;
use super::preflight::Agent;
use super::preflight::preflight;
use super::prepare::PreparedRun;
use super::report::{Report, converse, end_run, notice, remove, remove_without_conversation};
use super::sandbox::refuse_unwritable;
use super::secrets::{RunSecrets, prepare_secrets};
use super::{NewSession, Run, SessionPackage, allocate_run_id, allocate_session_id};
use super::{RemoveOnExit, RunRequest};
use crate::{Context, OpError};

/// The exit code of a run whose result names an exit code no process can have.
const EXIT_FAILURE: u8 = 1;

/// How a run ended, for the command that started it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    /// The run's result, which was also its last event.
    pub result: RunResult,
    /// The generated workspace the agent left files in, for the `Workspace:` field; `None` when
    /// it is empty, when the agent worked in a directory of the user's, and when it was removed
    /// with its session, by `--rm` or because the session never had a conversation.
    pub workspace_notice: Option<PathBuf>,
    /// The final answer of a run that completed; `None` for one that did not.
    pub answer: Option<FinalAnswer>,
    /// The destinations a VM run's network refused, in the order refused, at most 1,000; empty
    /// on the host. Each has no command once the run's end removed its session.
    pub refused: Vec<RefusedDestination>,
    /// Whether the run's end removed its session, as `--rm` or a session without a conversation
    /// does.
    pub session_removed: bool,
}

impl RunOutcome {
    /// The exit code of the `pandra` process, as the result says.
    pub fn exit_code(&self) -> u8 {
        u8::try_from(self.result.exit_code).unwrap_or(EXIT_FAILURE)
    }
}

/// Runs the agent `request` names headless on its harness.
///
/// Every failure, even one before anything starts, is reported as an `error` event, and the
/// `result` event always comes last; so nothing is returned but the outcome.
pub async fn run(cx: &Context, request: RunRequest) -> RunOutcome {
    run_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Runs the agent as [`run`] does, with the run owner's control socket falling back to a
/// directory under `fallback_root`, as [`RunOwner::start_in`](super::RunOwner::start_in) puts
/// it for tests.
pub async fn run_in(cx: &Context, request: RunRequest, fallback_root: &Path) -> RunOutcome {
    // Before the preflight, which can build into the store, and so write the data directory.
    let ids = refuse_unwritable(cx)
        .and_then(|()| allocate_run_id())
        .and_then(|run_id| Ok((run_id, allocate_session_id()?)));
    let planned = match ids {
        Ok((run_id, session)) => Box::pin(preflight(cx, &request, &run_id, &session))
            .await
            .map(|plan| (run_id, plan)),
        Err(error) => Err(error),
    };
    match planned {
        Ok((run_id, plan)) => {
            Box::pin(run_planned(cx, &request, run_id, &plan, fallback_root)).await
        }
        Err(error) => failed_run(cx, error),
    }
}

/// Reports a headless run that failed before its preflight, such as one whose agent could not be
/// resolved, as every run reports a failure: an `error` event, then the `result` event.
pub fn failed_run(cx: &Context, error: OpError) -> RunOutcome {
    let mut report = Report::new();
    report.fail(error);
    report.conclude(cx)
}

/// Runs `plan`, which the preflight made for `request` as the run `run_id`, and reports how it
/// ended.
async fn run_planned(
    cx: &Context,
    request: &RunRequest,
    run_id: RunId,
    plan: &RunPlan,
    fallback_root: &Path,
) -> RunOutcome {
    let mut report = Report::new();
    let mut link = None;
    // Boxed: a VM's start makes the run's future large.
    if let Err(error) = Box::pin(execute(
        cx,
        request,
        (run_id, plan),
        fallback_root,
        &mut report,
        &mut link,
    ))
    .await
    {
        report.fail(error);
    }
    conclude_for_parent(cx, report, link).await
}

/// Concludes the run, then tells the parent run of a detached child how it ended, so the child's
/// records are complete when the parent's agent reads them.
pub(super) async fn conclude_for_parent(
    cx: &Context,
    report: Report,
    link: Option<ParentLink>,
) -> RunOutcome {
    let ending = link.as_ref().map(|_| report.ending_for_parent(cx));
    let outcome = report.conclude(cx);
    if let (Some(link), Some(ending)) = (link, ending) {
        link.finish(ending).await;
    }
    outcome
}

/// Everything after the preflight: the parent run's place, the assets, the run and its session,
/// the harness, the run's end, and `--rm`. Failures once the run began are in `report`, since the
/// run still finishes.
async fn execute(
    cx: &Context,
    request: &RunRequest,
    (run_id, plan): (RunId, &RunPlan),
    fallback_root: &Path,
    report: &mut Report,
    link: &mut Option<ParentLink>,
) -> Result<(), OpError> {
    warn_built(cx, plan);
    // Before anything is prepared or begun, so a parent run that refuses the child leaves
    // nothing behind.
    *link = reserve_place(cx, plan.ancestry.parent_run, &run_id, fallback_root).await?;
    // Before anything is prepared or begun, so a secret that cannot be read, or a credential
    // with nowhere to go, leaves nothing behind.
    let run_secrets = prepare_secrets(cx, plan).await;
    // A parent run that ended while the secrets were read has interrupted the child, whatever
    // the reading gave.
    cx.cancel().check()?;
    let run_secrets = run_secrets?;
    let (prepared, owner, mut run) = begin_run(
        cx,
        plan,
        run_id,
        InteractionMode::Headless,
        request.options.guild.clone(),
        fallback_root,
    )
    .await?;
    if let Err(error) =
        with_session(cx, &mut run, (prepared, run_secrets), link.as_ref(), report).await
    {
        report.fail(error);
    }
    stop_vm(cx, &mut run).await;
    let workspace = end_run(cx, run, owner, &run_id, report)?;
    match (report.session, request.remove) {
        (Some(session), RemoveOnExit::Remove) => {
            remove(cx, &session, workspace.as_ref(), fallback_root, report).await;
        }
        (Some(session), RemoveOnExit::Keep) => {
            // Nothing can continue a session the harness never created a conversation for; a
            // workspace removed with it has no notice, since it is gone. A detached run keeps
            // it, so `session wait` still reports how the run ended.
            if cx.detacher().is_none() {
                remove_without_conversation(cx, &[session], fallback_root, report).await;
            }
            report.workspace_notice = workspace.as_ref().and_then(notice);
        }
        (None, _) => {}
    }
    Ok(())
}

/// Creates the run's session from `prepared`, reports it, names it to the parent run of a
/// detached child, and runs its harness.
async fn with_session(
    cx: &Context,
    run: &mut Run,
    (prepared, run_secrets): (PreparedRun<'_>, RunSecrets),
    link: Option<&ParentLink>,
    report: &mut Report,
) -> Result<(), OpError> {
    let started = open_new_session(cx, run, &prepared, report).await?;
    let session = started.session_id;
    let cx = &keeping_events(cx, report);
    if let Some(link) = link {
        link.bind(&session, started.name.as_ref()).await?;
    }
    hand_over(cx, &started, run.id())?;
    prepared.record(run, None)?;
    run.make_workspace(cx, &session)?;
    let conversation = ConversationStart::New { session };
    // Boxed: the harness's conversation would otherwise grow every run's future.
    Box::pin(converse(
        cx,
        run,
        &session,
        &prepared,
        conversation,
        run_secrets,
        report,
    ))
    .await
}

/// The session to create from `prepared`, with the ID the preflight planned it with: a built
/// project or a package file is staged to be published with the record, and a stored package is
/// checked again when it is written. What approves the package on a resume is recorded with it.
pub(crate) fn new_session(cx: &Context, prepared: &PreparedRun<'_>) -> Result<NewSession, OpError> {
    let plan = prepared.plan;
    let (identity, package) = match &plan.agent {
        Agent::Built(built, identity) => (
            identity.clone(),
            SessionPackage::Publish(Store::open(cx.dirs())?.stage(&built.package)?),
        ),
        Agent::File {
            identity, package, ..
        } => (
            identity.clone(),
            SessionPackage::Publish(Store::open(cx.dirs())?.stage(package)?),
        ),
        Agent::Stored(agent, _) => (agent.identity.clone(), SessionPackage::Stored),
    };
    Ok(NewSession {
        id: plan.session,
        name: plan.name.clone(),
        agent: AgentRef {
            identity,
            package_digest: plan.agent.digest(),
            approval: plan.package_approval,
        },
        target: plan.settings.target.as_ref().map(|t| t.value.clone()),
        harness: plan.harness.adapter.kind(),
        workspace: plan.workspace.clone(),
        package,
        lineage: None,
        environment: Some(prepared.environment()),
        instructions_mode: plan
            .instructions()
            .filter(|mode| *mode == InstructionsMode::Replace),
        added_instructions: plan.added.recorded_instructions(),
        shares_with: None,
        preload: plan.added.preloads.kept(),
        vm: None,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};

    use pandra_protocol::{ErrorCode, ErrorObject, Event, FinalAnswer, LocalName, Outcome};
    use pandra_state::Sessions;
    use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env, workspace_bin};

    use super::*;
    use crate::run::{OutputSchemaSource, PromptChoice, WorkspaceChoice};
    use crate::session::list_sessions;
    use crate::testing::ContextBuilder;
    use crate::{
        AgentRemoveRequest, BuildOutput, BuildRequest, EventSink, Force, InitRequest, LockfileMode,
        agent_rm, build, init,
    };

    /// Keeps every error event.
    #[derive(Debug, Default)]
    struct Errors(Mutex<Vec<ErrorObject>>);

    impl EventSink for Errors {
        fn emit(&self, event: Event) {
            if let Event::Error(error) = event {
                self.0.lock().expect("not poisoned").push(error);
            }
        }
    }

    /// A project `reviewer` made by `pandra init`, with the fake harness on `PATH`.
    struct Fixture {
        temp: TempDir,
        cx: Context,
        errors: Arc<Errors>,
    }

    impl Fixture {
        async fn new() -> Self {
            Self::with(&Scenario::answer("done")).await
        }

        /// The project, with the fake harness playing `scenario`.
        async fn with(scenario: &Scenario) -> Self {
            let temp = TempDir::new();
            let bin = temp.path().join("bin");
            fs::create_dir(&bin).expect("create the harness directory");
            HarnessFixture::install(&bin, scenario);
            let project = temp.path().join("reviewer");
            fs::create_dir(&project).expect("create the project directory");
            let errors = Arc::new(Errors::default());
            let cx = ContextBuilder::new(project)
                .vars(hermetic_env(temp.path()))
                .var("PATH", bin)
                .pandra_bin(workspace_bin("pandra"))
                .build()
                .expect("HOME is set")
                .with_events(Arc::<Errors>::clone(&errors));
            init(&cx, InitRequest::default()).await.expect("init");
            Self { temp, cx, errors }
        }

        /// A new run's ID, and the plan the preflight made for `request` as that run.
        async fn plan(&self, request: &RunRequest) -> (RunId, RunPlan) {
            let run_id = allocate_run_id().expect("a run ID");
            let session = allocate_session_id().expect("a session ID");
            let plan = preflight(&self.cx, request, &run_id, &session)
                .await
                .expect("the preflight passes");
            (run_id, plan)
        }
    }

    fn request(reference: &str) -> RunRequest {
        RunRequest {
            reference: reference.to_owned(),
            prompt: PromptChoice::Text("Review the diff.".to_owned()),
            prompt_append: Vec::new(),
            workspace: WorkspaceChoice::Generated,
            name: None,
            remove: RemoveOnExit::Keep,
            provider: None,
            target: None,
            harness: None,
            output_schema: None,
            lockfile: LockfileMode::Frozen,
            interaction: InteractionMode::Headless,
            options: crate::RunOptions::default(),
        }
    }

    #[tokio::test]
    async fn stored_package_removed_before_creation() {
        let f = Fixture::new().await;
        let name = LocalName::try_new("reviewer").expect("a name");
        let stored = BuildRequest {
            project: None,
            output: BuildOutput::Store { name: Some(name) },
            lockfile: LockfileMode::Frozen,
        };
        build(&f.cx, stored).await.expect("build into the store");
        let request = request("reviewer");
        let (run_id, plan) = f.plan(&request).await;
        let removal = AgentRemoveRequest {
            references: vec!["reviewer".to_owned()],
            force: Force::No,
        };
        agent_rm(&f.cx, removal).await.expect("removed");

        let outcome = run_planned(&f.cx, &request, run_id, &plan, f.temp.path()).await;

        let errors = f.errors.0.lock().expect("not poisoned");
        let [error] = errors.as_slice() else {
            panic!("one error: {errors:?}");
        };
        assert_eq!(error.code, ErrorCode::AgentNotFound);
        assert_eq!(outcome.result.session_id, None);
        assert_eq!(outcome.exit_code(), 1);
        assert!(
            list_sessions(&f.cx)
                .expect("list the sessions")
                .sessions
                .is_empty(),
            "no session record"
        );
        let record = Sessions::open(f.cx.dirs())
            .expect("open the sessions")
            .read_run(&run_id)
            .expect("a readable run record")
            .expect("a run record");
        assert_eq!(record.outcome, Some(Outcome::Failed), "the run finished");
        assert!(record.ended_at.is_some(), "the run finished");
    }

    /// A run that fails after the harness answered, as when its record cannot be written, holds
    /// no answer: the answer is not the run's result.
    #[tokio::test]
    async fn a_failed_run_holds_no_answer() {
        let f = Fixture::new().await;
        let mut report = Report::new();
        report.answer = Some(FinalAnswer {
            text: Some("done".to_owned()),
            data: None,
        });
        report.fail(OpError::new(
            ErrorCode::IoError,
            "the record cannot be written",
        ));

        let outcome = report.conclude(&f.cx);

        assert_eq!(outcome.result.outcome, Outcome::Failed);
        assert_eq!(outcome.answer, None);
    }

    /// A quest's run lists no `pandra run` step in its error: the quest is what is run again.
    #[tokio::test]
    async fn a_quest_run_s_error_has_no_run_step() {
        let f = Fixture::new().await;
        let mut request = request(".");
        // A schema file that is missing makes the plain run's error offer the run without it.
        request.output_schema = Some(OutputSchemaSource::File("missing.json".into()));

        let plain = run_in(&f.cx, request.clone(), f.temp.path()).await;
        let quest = run_in(&f.cx.for_quest_runs(), request, f.temp.path()).await;

        assert_eq!(plain.result.outcome, Outcome::Failed);
        assert_eq!(quest.result.outcome, Outcome::Failed);
        let errors = f.errors.0.lock().expect("not poisoned");
        let [plain, quest] = errors.as_slice() else {
            panic!("two errors: {errors:?}");
        };
        assert_eq!(plain.code, ErrorCode::PreflightFailed);
        assert_eq!(quest.code, ErrorCode::PreflightFailed);
        let runs = |error: &ErrorObject| {
            error
                .remediation
                .iter()
                .filter_map(|step| step.command.as_deref())
                .filter(|command| command.starts_with("pandra run"))
                .count()
        };
        assert_ne!(runs(plain), 0, "a plain run's error says how to run again");
        assert_eq!(runs(quest), 0, "{quest:?}");
    }
}
