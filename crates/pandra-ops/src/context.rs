//! The operation context: everything an operation reads from outside its arguments.
//!
//! The frontend reads the process environment, the current directory, the clock, and the terminal
//! once and hands them to operations here, so no library crate reads them itself.

#[cfg(feature = "failpoints")]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "failpoints")]
use std::time::Duration;

use pandra_config::{ConfigFlags, ConfigPath, ConfigSource};
use pandra_fs::{Budget, CancelToken, Clock, Dirs, EnvVars, NetworkMode};
use pandra_protocol::Event;
use pandra_state::{SessionError, Sessions, Store, StoreError};

use pandra_protocol::ErrorCode;

use crate::OpError;
use crate::build_scope::BuildScope;
use crate::detacher::Detacher;
use crate::events::{DiscardEvents, EventSink};
use crate::limits::OperationLimits;
use crate::prompt::{NoPrompter, Prompter};

pub(crate) mod failpoint;

#[cfg(feature = "failpoints")]
use failpoint::Failpoint;

/// The variable that names the run of the process that reads it. A nested invocation takes the
/// run that started it from it; `PANDRA_PARENT_RUN_ID`, that run's own parent, is never read.
pub const RUN_VAR: &str = "PANDRA_RUN_ID";

/// Whether `env_vars` are those of a nested invocation: `PANDRA_RUN_ID` is non-empty.
pub fn is_nested_env(env_vars: &EnvVars) -> bool {
    env_vars.get(RUN_VAR).is_some_and(|value| !value.is_empty())
}

/// What an operation runs with. Operations take it by reference.
#[derive(Debug, Clone)]
pub struct Context {
    env_vars: EnvVars,
    dirs: Dirs,
    config_source: ConfigSource,
    current_dir: PathBuf,
    pandra_bin: PathBuf,
    clock: Arc<dyn Clock>,
    options: ContextOptions,
    events: Arc<dyn EventSink>,
    prompter: Arc<dyn Prompter>,
    cancel: CancelToken,
    hard_cancel: CancelToken,
    /// Whether this is a dry run's context, which reads the data directory without creating
    /// anything in it.
    planning: bool,
    /// Whether a run's error lists the steps that run `pandra run` or `pandra resume`, which a
    /// quest's runs leave out: the quest is what runs again.
    session_steps: bool,
    /// What a headless run hands itself over to at its `session` event, for `--detach`.
    detacher: Option<Arc<dyn Detacher>>,
    /// The builds this context's builds share: a project and its chain of bases, or every member
    /// of `guild sync` and of a quest's checks; `None` until a build opens one.
    builds: Option<Arc<BuildScope>>,
}

/// The values a [`Context`] is made from.
#[derive(Debug)]
pub struct ContextParts {
    /// The environment variables of the process.
    pub env_vars: EnvVars,
    /// The directory Pandra was started in.
    pub current_dir: PathBuf,
    /// The path of the running `pandra` binary, which harnesses and helper processes run.
    pub pandra_bin: PathBuf,
    /// The source of the current time.
    pub clock: Arc<dyn Clock>,
    /// The global options.
    pub options: ContextOptions,
}

/// The global options of a command. Later options are added with defaults, so callers write
/// `..ContextOptions::default()`.
#[derive(Debug, Clone, Default)]
pub struct ContextOptions {
    /// The configuration file named with `--config-file`. `PANDRA_CONFIG_FILE` is read from the
    /// environment variables, after it.
    pub config_file: Option<PathBuf>,
    /// `--no-config`: use no configuration file. `PANDRA_NO_CONFIG` is read from the environment
    /// variables, after it.
    pub no_config: bool,
    /// Whether the network may be used.
    pub network: NetworkMode,
    /// Whether questions may be asked.
    pub interaction: Interaction,
    /// Whether Pandra's own confirmations are asked or taken as given.
    pub confirmations: Confirmations,
    /// How much diagnostic output to write: 0 by default, one more for each `-v`.
    pub verbosity: u8,
    /// The points where the process aborts, for tests of what a crash leaves behind.
    #[cfg(feature = "failpoints")]
    pub failpoints: HashSet<Failpoint>,
    /// The release bucket harness downloads come from, instead of the vendor's, for tests.
    #[cfg(feature = "failpoints")]
    pub harness_releases_base: Option<String>,
    /// A program that answers as macOS's `security` does, as the keychain of tests. Without one,
    /// builds with failure points have no keychain, so no test reaches the real one.
    #[cfg(feature = "failpoints")]
    pub keychain_program: Option<PathBuf>,
    /// The MCP Registry that stands in for the default one, for tests.
    #[cfg(feature = "failpoints")]
    pub mcp_registry_base: Option<String>,
    /// The limit of the wait for a harness's background work, instead of 10 minutes, for tests.
    #[cfg(feature = "failpoints")]
    pub background_wait: Option<Duration>,
    /// How long the wait for background work goes on after a turn for one that starts just after
    /// it, instead of 2 seconds, for tests.
    #[cfg(feature = "failpoints")]
    pub background_settle: Option<Duration>,
    /// The limit of the query for a model's effort levels before a TUI launch, instead of 15
    /// seconds, for tests.
    #[cfg(feature = "failpoints")]
    pub effort_query_wait: Option<Duration>,
    /// The limit of a harness's listing of its models for a new target, instead of 15 seconds,
    /// for tests.
    #[cfg(feature = "failpoints")]
    pub model_list_wait: Option<Duration>,
    /// The bounds of reads and messages, smaller than the real ones, for tests that check a bound
    /// with little data.
    #[cfg(feature = "failpoints")]
    pub limits: OperationLimits,
    /// How long the owner of a parent run tries the session lock of a child whose link ended,
    /// instead of 5 seconds, for tests.
    #[cfg(feature = "failpoints")]
    pub link_lock_wait: Option<Duration>,
    /// What stands in for the VM of a run on the VM backend, for tests: the host's support and
    /// limits, and a connector to the guest's SSH server.
    #[cfg(feature = "failpoints")]
    pub test_guest: Option<crate::TestGuest>,
    /// The deadline of a VM's start, instead of 30 seconds, for tests.
    #[cfg(feature = "failpoints")]
    pub vm_boot_timeout: Option<Duration>,
    /// Whether a harness's `--version` probe reads its program as a
    /// [version fixture](crate::testing::version_fixture) instead of running it, for tests that
    /// must not wait for a process a busy machine starts late.
    #[cfg(feature = "failpoints")]
    pub harness_version_probe_files: bool,
}

/// Whether an operation may ask the person running Pandra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interaction {
    /// Nobody is asked; a question becomes an issue of the error.
    #[default]
    NonInteractive,
    /// Questions are asked on the terminal.
    Terminal,
}

/// Whether Pandra's own confirmations, such as approving a package, are asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Confirmations {
    /// They are asked, or reported when nobody can be asked.
    #[default]
    Ask,
    /// They are answered yes, as `-y` asks.
    AssumeYes,
}

impl Context {
    /// Makes a context from `parts`, with an event sink that drops every event, a prompter that
    /// cannot ask, and cancellation tokens that nobody cancels.
    ///
    /// A nested invocation never asks, whatever `parts.options` say: its terminal, if it has one,
    /// is the parent harness's, where nobody may be there to answer.
    ///
    /// # Errors
    ///
    /// A usage error when the user directories cannot be determined because `HOME` is not set,
    /// and when the options and variables that choose the configuration contradict each other.
    pub fn new(parts: ContextParts) -> Result<Self, OpError> {
        let dirs = Dirs::from_env(&parts.env_vars)?;
        let flags = ConfigFlags {
            file: parts.options.config_file.as_deref(),
            no_config: parts.options.no_config,
        };
        let config_source =
            ConfigSource::select(flags, &parts.env_vars, &dirs, &parts.current_dir)?;
        let mut options = parts.options;
        if is_nested_env(&parts.env_vars) {
            options.interaction = Interaction::NonInteractive;
        }
        Ok(Self {
            env_vars: parts.env_vars,
            dirs,
            config_source,
            current_dir: parts.current_dir,
            pandra_bin: parts.pandra_bin,
            clock: parts.clock,
            options,
            events: Arc::new(DiscardEvents),
            prompter: Arc::new(NoPrompter),
            cancel: CancelToken::new(),
            hard_cancel: CancelToken::new(),
            planning: false,
            session_steps: true,
            detacher: None,
            builds: None,
        })
    }

    /// Sends the events of operations to `sink`.
    #[must_use]
    pub fn with_events(mut self, sink: Arc<dyn EventSink>) -> Self {
        self.events = sink;
        self
    }

    /// Hands a headless run over to `detacher` at its `session` event.
    #[must_use]
    pub fn with_detacher(mut self, detacher: Arc<dyn Detacher>) -> Self {
        self.detacher = Some(detacher);
        self
    }

    /// Asks questions through `prompter`.
    #[must_use]
    pub fn with_prompter(mut self, prompter: Arc<dyn Prompter>) -> Self {
        self.prompter = prompter;
        self
    }

    /// Stops operations when `token` is cancelled.
    #[must_use]
    pub fn with_cancel(mut self, token: CancelToken) -> Self {
        self.cancel = token;
        self
    }

    /// Skips every remaining wait of a stopping run when `token` is cancelled, as a second
    /// interrupt asks: the harness is sent SIGTERM and SIGKILL back to back.
    #[must_use]
    pub fn with_hard_cancel(mut self, token: CancelToken) -> Self {
        self.hard_cancel = token;
        self
    }

    /// The user's directories.
    pub fn dirs(&self) -> &Dirs {
        &self.dirs
    }

    /// The configuration in effect: no configuration, or a file.
    pub fn config_source(&self) -> &ConfigSource {
        &self.config_source
    }

    /// The configuration file in effect: the one `--config-file` or `PANDRA_CONFIG_FILE` names,
    /// or the default location, which may not exist; `None` with `--no-config`.
    pub fn config_path(&self) -> Option<&ConfigPath> {
        self.config_source.path()
    }

    /// The configuration file a writing command changes.
    ///
    /// # Errors
    ///
    /// `usage_error` with `--no-config`.
    pub fn require_config_file(&self) -> Result<&ConfigPath, OpError> {
        self.config_file_for("a command that writes the configuration")
    }

    /// The configuration file for `command`, which needs one: a writer, `config path`, or
    /// `config validate`.
    ///
    /// # Errors
    ///
    /// `usage_error` with `--no-config`, naming `command`.
    pub fn config_file_for(&self, command: &str) -> Result<&ConfigPath, OpError> {
        self.config_path().ok_or_else(|| {
            // Named as the user chose it: the flag, else the variable.
            let source = if self.options.no_config {
                "--no-config"
            } else {
                "PANDRA_NO_CONFIG"
            };
            OpError::new(
                ErrorCode::UsageError,
                format!("{source} cannot be combined with {command}"),
            )
        })
    }

    /// A copy whose builds share this context's scope, or a new one that keeps no build when it
    /// has none: one project's chain builds each directory once.
    #[must_use]
    pub(crate) fn sharing_builds(&self) -> Self {
        let mut cx = self.clone();
        if cx.builds.is_none() {
            cx.builds = Some(Arc::new(BuildScope::new(&self.env_vars)));
        }
        cx
    }

    /// A copy whose builds share a new scope that keeps their packages within the read budget,
    /// for the builds of several members, where one can take another's.
    #[must_use]
    pub(crate) fn keeping_builds(&self) -> Self {
        let mut cx = self.clone();
        cx.builds = Some(Arc::new(BuildScope::keeping(
            &self.env_vars,
            self.limits().read,
        )));
        cx
    }

    /// A copy for a lock resolution, whose builds share what this context's scope found with
    /// `git` and keep their packages apart: lock resolution charges a budget of its own.
    #[must_use]
    pub(crate) fn for_lock_resolution(&self) -> Self {
        let mut cx = self.clone();
        cx.builds = self
            .builds
            .as_ref()
            .map(|builds| Arc::new(builds.sharing_lookups()));
        cx
    }

    /// The scope this context's builds share, once a build opened one.
    pub(crate) fn builds(&self) -> Option<&Arc<BuildScope>> {
        self.builds.as_ref()
    }

    /// The environment variables of the process.
    pub fn env_vars(&self) -> &EnvVars {
        &self.env_vars
    }

    /// The directory Pandra was started in.
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// The current directory as records name an external workspace: canonical. One that cannot
    /// be canonicalized, such as a directory deleted under the shell, is no session's workspace,
    /// so it is used as it is.
    pub(crate) fn canonical_current_dir(&self) -> PathBuf {
        std::fs::canonicalize(&self.current_dir).unwrap_or_else(|_| self.current_dir.clone())
    }

    /// The path of the running `pandra` binary.
    pub fn pandra_bin(&self) -> &Path {
        &self.pandra_bin
    }

    /// The source of the current time.
    pub fn clock(&self) -> &dyn Clock {
        &*self.clock
    }

    /// The same context for a dry run: with nobody to ask, and reading the store and the session
    /// records without creating anything in them. It keeps the invocation's network mode, so a
    /// build fetches what a run would fetch without asking.
    pub(crate) fn for_planning(&self) -> Self {
        Self {
            options: ContextOptions {
                interaction: Interaction::NonInteractive,
                ..self.options.clone()
            },
            prompter: Arc::new(NoPrompter),
            planning: true,
            ..self.clone()
        }
    }

    /// The same context for a quest's runs: with nobody to ask, without the steps that run a
    /// session again in a run's error, and without a detacher, since a quest's runs never detach.
    pub(crate) fn for_quest_runs(&self) -> Self {
        Self {
            options: ContextOptions {
                interaction: Interaction::NonInteractive,
                ..self.options.clone()
            },
            prompter: Arc::new(NoPrompter),
            session_steps: false,
            detacher: None,
            ..self.clone()
        }
    }

    /// What a headless run hands itself over to, when it is to detach.
    pub(crate) fn detacher(&self) -> Option<&Arc<dyn Detacher>> {
        self.detacher.as_ref()
    }

    /// Whether a run's error lists the steps that run a session again.
    pub(crate) fn session_steps(&self) -> bool {
        self.session_steps
    }

    /// The package store: for a dry run, read without creating its directories.
    pub(crate) fn store(&self) -> Result<Store, StoreError> {
        if self.planning {
            Ok(Store::read_only(&self.dirs))
        } else {
            Store::open(&self.dirs)
        }
    }

    /// The session records: for a dry run, read without creating their directories.
    pub(crate) fn sessions(&self) -> Result<Sessions, SessionError> {
        if self.planning {
            Sessions::read_only(&self.dirs)
        } else {
            Sessions::open(&self.dirs)
        }
    }

    /// Whether this is a dry run's context.
    pub(crate) fn is_planning(&self) -> bool {
        self.planning
    }

    /// Whether `--no-config` chose to read no configuration file.
    pub(crate) fn no_config_flag(&self) -> bool {
        self.options.no_config
    }

    /// Whether the network may be used.
    pub fn network(&self) -> NetworkMode {
        self.options.network
    }

    /// Whether questions may be asked.
    pub fn interaction(&self) -> Interaction {
        self.options.interaction
    }

    /// Whether Pandra's own confirmations are asked.
    pub fn confirmations(&self) -> Confirmations {
        self.options.confirmations
    }

    /// How much diagnostic output to write.
    pub fn verbosity(&self) -> u8 {
        self.options.verbosity
    }

    /// Where events go.
    pub fn events(&self) -> &dyn EventSink {
        &*self.events
    }

    /// Who answers questions, used only when [`interaction`](Self::interaction) is
    /// [`Interaction::Terminal`].
    pub fn prompter(&self) -> &dyn Prompter {
        &*self.prompter
    }

    /// The prompter, shared, for a prompter that asks through it.
    pub(crate) fn shared_prompter(&self) -> Arc<dyn Prompter> {
        Arc::clone(&self.prompter)
    }

    /// The token that stops operations.
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// The token that makes a stopping run skip its remaining waits.
    pub fn hard_cancel(&self) -> &CancelToken {
        &self.hard_cancel
    }

    /// Reports `event` to the event sink.
    pub fn emit(&self, event: Event) {
        self.events.emit(event);
    }

    /// The event sink itself, for work that reports events while no operation call is running,
    /// such as the reader of a harness's error output.
    pub fn shared_events(&self) -> Arc<dyn EventSink> {
        Arc::clone(&self.events)
    }

    /// The clock itself, for work that reads the time while no operation call is running, such
    /// as the recorder of a quest's events.
    pub(crate) fn shared_clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// The points where the process aborts.
    #[cfg(feature = "failpoints")]
    pub(crate) fn failpoints(&self) -> &HashSet<Failpoint> {
        &self.options.failpoints
    }

    /// The limit of the wait for background work that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn background_wait(&self) -> Option<Duration> {
        self.options.background_wait
    }

    /// The settle of the wait for background work that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn background_settle(&self) -> Option<Duration> {
        self.options.background_settle
    }

    /// The limit of the effort query that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn effort_query_wait(&self) -> Option<Duration> {
        self.options.effort_query_wait
    }

    /// The limit of a model listing that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn model_list_wait(&self) -> Option<Duration> {
        self.options.model_list_wait
    }

    /// The wait for a dead child's session lock that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn link_lock_wait(&self) -> Option<Duration> {
        self.options.link_lock_wait
    }

    /// What stands in for a run's VM, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn test_guest(&self) -> Option<&crate::TestGuest> {
        self.options.test_guest.as_ref()
    }

    /// The deadline of a VM's start that replaces the production one, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn vm_boot_timeout(&self) -> Option<Duration> {
        self.options.vm_boot_timeout
    }

    /// Whether a harness's `--version` probe reads its program as a version fixture instead of
    /// running it.
    #[cfg(feature = "failpoints")]
    pub(crate) fn harness_version_probe_files(&self) -> bool {
        self.options.harness_version_probe_files
    }

    /// The release bucket that replaces the vendor's, for tests.
    #[cfg(feature = "failpoints")]
    pub(crate) fn harness_releases_base(&self) -> Option<&str> {
        self.options.harness_releases_base.as_deref()
    }

    /// The MCP Registry a table that names none uses: the default one, or in tests its stand-in.
    #[cfg_attr(
        not(feature = "failpoints"),
        expect(clippy::unused_self, reason = "only tests replace the registry")
    )]
    pub(crate) fn default_registry_url(&self) -> &str {
        #[cfg(feature = "failpoints")]
        if let Some(base) = &self.options.mcp_registry_base {
            return base;
        }
        pandra_mcp::DEFAULT_REGISTRY_URL
    }

    /// The bounds of the operation's reads and messages: the real ones, or in tests smaller ones.
    #[cfg_attr(
        not(feature = "failpoints"),
        expect(clippy::unused_self, reason = "only tests set limits")
    )]
    pub(crate) fn limits(&self) -> OperationLimits {
        #[cfg(feature = "failpoints")]
        let limits = self.options.limits;
        #[cfg(not(feature = "failpoints"))]
        let limits = OperationLimits::default();
        limits
    }

    /// A new budget for the operation's reads of sources and packages.
    pub(crate) fn read_budget(&self) -> Budget {
        let read = self.limits().read;
        Budget::new(read.max_entries, read.max_bytes)
    }

    /// The fake keychain of tests, if any.
    #[cfg(feature = "failpoints")]
    pub(crate) fn keychain_program(&self) -> Option<&Path> {
        self.options.keychain_program.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use pandra_protocol::{ErrorCode, Phase};

    use super::*;
    use crate::{Answer, PromptError, Question};

    #[derive(Debug)]
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }
    }

    fn parts(env: &[(&str, &str)]) -> ContextParts {
        ContextParts {
            env_vars: EnvVars::from_vars(
                env.iter()
                    .map(|(name, value)| ((*name).into(), (*value).into())),
            ),
            current_dir: PathBuf::from("/work"),
            pandra_bin: PathBuf::from("/usr/bin/pandra"),
            clock: Arc::new(FixedClock),
            options: ContextOptions::default(),
        }
    }

    #[test]
    fn a_context_without_limits_uses_the_specified_ones() {
        let cx = Context::new(parts(&[("HOME", "/home/me")])).expect("HOME is set");
        assert_eq!(
            cx.limits(),
            OperationLimits {
                read: pandra_package::Limits {
                    max_entries: 10_000,
                    max_bytes: 128 * 1024 * 1024,
                },
                log_window_bytes: 64 * 1024 * 1024,
                log_record_bytes: 256 * 1024 * 1024,
                message_bytes: 16 * 1024 * 1024,
                skill_report_bytes: 256 * 1024 * 1024,
                skill_lists_bytes: 1024 * 1024,
                restored_cost_bytes: 16 * 1024 * 1024,
                prune_tail_bytes: 64 * 1024 * 1024,
                prune_lockfile_bytes: 64 * 1024 * 1024,
                leftovers_held: 64,
                server_wait: None,
                guest_download_bytes: 512 * 1024 * 1024,
            }
        );
        let budget = cx.read_budget();
        assert_eq!(
            (budget.remaining_entries(), budget.remaining_bytes()),
            (10_000, 128 * 1024 * 1024)
        );
    }

    #[test]
    fn context_needs_a_home() {
        let error = Context::new(parts(&[])).expect_err("HOME is unset");
        assert_eq!(error.code(), ErrorCode::UsageError);
        assert_eq!(error.exit_code(), 2);
        assert_eq!(error.to_error_object().message, "HOME is not set");
    }

    #[test]
    fn default_sink_and_prompter_are_inert() {
        let cx = Context::new(parts(&[("HOME", "/home/me")])).expect("HOME is set");
        cx.emit(Event::Progress {
            phase: Phase::Building,
            subject: None,
        });
        let question = Question::Confirm {
            message: "Remove 2 sessions?".to_owned(),
            default: crate::ConfirmDefault::No,
        };
        assert!(matches!(
            cx.prompter().ask(&question),
            Err(PromptError::NotInteractive)
        ));
    }

    /// A prompter that answers yes to everything.
    #[derive(Debug)]
    struct Yes;

    impl Prompter for Yes {
        fn ask(&self, _: &Question) -> Result<Answer, PromptError> {
            Ok(Answer::Yes)
        }
    }

    #[test]
    fn quest_runs_ask_nobody_list_no_session_steps_and_keep_the_other_options() {
        let mut parts = parts(&[("HOME", "/home/me")]);
        parts.options.interaction = Interaction::Terminal;
        parts.options.network = NetworkMode::Offline;
        parts.options.confirmations = Confirmations::AssumeYes;
        parts.options.verbosity = 2;
        let cx = Context::new(parts)
            .expect("HOME is set")
            .with_prompter(Arc::new(Yes));
        let question = Question::Confirm {
            message: "Approve?".to_owned(),
            default: crate::ConfirmDefault::No,
        };
        assert!(matches!(cx.prompter().ask(&question), Ok(Answer::Yes)));
        assert!(cx.session_steps());

        let quest = cx.for_quest_runs();

        assert_eq!(quest.interaction(), Interaction::NonInteractive);
        assert!(matches!(
            quest.prompter().ask(&question),
            Err(PromptError::NotInteractive)
        ));
        assert!(!quest.session_steps());
        assert_eq!(quest.network(), NetworkMode::Offline);
        assert_eq!(quest.confirmations(), Confirmations::AssumeYes);
        assert_eq!(quest.verbosity(), 2);
    }

    #[test]
    fn a_nested_invocation_never_asks() {
        // The marker's value is not checked here: an empty one means a top-level invocation.
        for (parent, expected) in [
            (None, Interaction::Terminal),
            (Some(""), Interaction::Terminal),
            (Some("run_1"), Interaction::NonInteractive),
        ] {
            let mut env = vec![("HOME", "/home/me")];
            env.extend(parent.map(|value| ("PANDRA_RUN_ID", value)));
            let mut parts = parts(&env);
            parts.options.interaction = Interaction::Terminal;
            let cx = Context::new(parts).expect("HOME is set");
            assert_eq!(cx.interaction(), expected, "PANDRA_RUN_ID={parent:?}");
        }
    }
}
