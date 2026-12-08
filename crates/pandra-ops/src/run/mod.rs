//! Running an agent: checking everything a run needs before it starts, preparing its assets and
//! its harness home, driving its harness through the harness's own protocol, the headless run
//! that puts them together, and the live run: the run object that owns its session while it
//! lives, the control socket other processes reach it through, and the registry of runs.

mod added;
pub(crate) mod answer;
pub(crate) mod approval;
mod attach;
mod background;
#[expect(dead_code, reason = "used from the owner's links and the driver")]
mod children;
pub(crate) mod control;
pub(crate) mod conversation;
pub(crate) mod credential;
pub(crate) mod detach;
pub(crate) mod driver;
pub(crate) mod dry_run;
mod effort_query;
pub(crate) mod env;
pub(crate) mod grants;
pub(crate) mod headless;
mod hooks;
pub(crate) mod input_prompt;
pub(crate) mod installation;
pub(crate) mod instructions;
mod kept;
mod link;
pub(crate) mod login_steps;
pub(crate) mod mcp;
mod message;
pub(crate) mod mode;
mod opening;
mod options;
pub(crate) mod ownership;
mod plan;
mod preflight;
pub(crate) mod prepare;
pub(crate) mod prompt;
pub(crate) mod registry;
mod report;
pub(crate) mod request;
mod restored_cost;
pub(crate) mod resume;
mod roots;
mod sandbox;
pub(crate) mod schema;
pub(crate) mod secrets;
mod session_login;
mod skill_report;
mod stored_key;
pub(crate) mod tui;
pub(crate) mod vm;
mod workspace;
mod workspace_scan;

use std::fmt;
use std::path::{Path, PathBuf};

use pandra_net::Destination;
use pandra_package::EnvVarName;
use pandra_protocol::{
    HarnessKind, InteractionMode, MemorySize, NetworkPreset, PublishSpec, QuestId, SessionName,
};

pub(crate) use added::has_added_instructions;
pub(crate) use approval::settle_approval;
pub(crate) use control::ControlClient;
pub(crate) use control::error::ControlError;
pub(crate) use driver::DriverLimits;
pub(crate) use env::probe_env;
pub(crate) use headless::{RunOutcome, run_in};
pub(crate) use options::schema_issue;
pub(crate) use ownership::new_session::{NewPreload, NewSession, PlannedWorkspace, SessionPackage};
pub(crate) use ownership::{
    Run, RunEnd, RunOwner, allocate_run_id, allocate_session_id, now, read_idle,
};
pub(crate) use plan::{DryPlan, PlannedHarness, PreflightMode, Preflighted, Repeated};
pub(crate) use preflight::{
    Agent, Install, harness_env, load_agent, pinned_vm_version, preflight_loaded, refuse_backend,
    resolved_identity, run_settings,
};
pub(crate) use prepare::{launch_failed, prepare_environment};
pub(crate) use prompt::{compose_prompt, read_prompt_choice};
pub(crate) use registry::RunControl;
pub(crate) use report::{add_usage, notice, remove_released, without_runs};
pub(crate) use request::RunOptions;
pub(crate) use resume::{ResumePrompt, ResumeRequest, resume_in};
pub(crate) use roots::skill_dirs;
pub(crate) use schema::{AnswerValidator, OutputSchema, parse_output_schema};
pub(crate) use workspace::{check_directory, check_worktree};

use crate::LockfileMode;

/// What `run` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// The agent reference as written on the command line.
    pub reference: String,
    /// Where the prompt comes from.
    pub prompt: PromptChoice,
    /// The text of each `--prompt-append`, in command-line order, added after the prompt.
    pub prompt_append: Vec<String>,
    /// Where the agent works.
    pub workspace: WorkspaceChoice,
    /// The name the session gets (`--name`), unique among sessions.
    pub name: Option<SessionName>,
    /// Whether the session is removed once the run ends.
    pub remove: RemoveOnExit,
    /// The target to run with (`--target`), instead of the one the configuration selects.
    pub target: Option<String>,
    /// The harness to run on (`--harness`); a configured target of another harness is dropped.
    pub harness: Option<HarnessKind>,
    /// The model provider (`--provider`), one the adapter offers, for this invocation only.
    pub provider: Option<String>,
    /// The JSON Schema the final answer must match: a file (`--output-schema`), or a quest
    /// step's schema.
    pub output_schema: Option<OutputSchemaSource>,
    /// Whether building a project may change `pandra.lock`.
    pub lockfile: LockfileMode,
    /// How the run talks to the harness.
    pub interaction: InteractionMode,

    /// The invocation settings shared by new runs and resumes.
    pub options: RunOptions,
}

/// Where the prompt of a run comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptChoice {
    /// The package's prompt.
    Package,
    /// The text of `--prompt`; an empty text sends nothing.
    Text(String),
    /// The bytes `--prompt -` read from standard input: at most
    /// [`crate::limits::PROMPT_STDIN_MAX`] plus one, so that the preflight can tell an input that
    /// is too large; checked for UTF-8 there.
    Stdin(Vec<u8>),
}

/// Where the JSON Schema of a run's final answer comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputSchemaSource {
    /// A file (`--output-schema FILE`), relative to the current directory when it is.
    File(PathBuf),
    /// A schema already read, such as a quest step's, checked as a file's bytes would be.
    Value(serde_json::Value),
}

impl OutputSchemaSource {
    /// The file, which a pinned command repeats; a value has no option that would.
    pub(crate) fn file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Value(_) => None,
        }
    }
}

/// Where the agent of a run works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceChoice {
    /// A new, empty directory of the session's own.
    Generated,
    /// An existing directory (`--workspace DIR`), relative to the current directory when it is.
    Directory(PathBuf),
    /// A new Git worktree of the repository that contains the current directory (`--worktree`),
    /// on a new branch at its `HEAD`.
    Worktree,
    /// The generated workspace or worktree the quest created, which every run of the quest
    /// shares; the new session keeps its own harness home.
    Quest(QuestId),
}

/// The VM's resources, network rules, and published ports a run or resume asks for on the
/// command line, over and beside the configuration's; only a run on the VM backend takes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmOptions {
    /// `--cpus`.
    pub cpus: Option<u32>,
    /// `--memory`.
    pub memory: Option<MemorySize>,
    /// `--network-preset`.
    pub network: Option<NetworkPreset>,
    /// Each `--allow-host`, in order.
    pub allow_hosts: Vec<Destination>,
    /// Each `-p` and `--publish`, in order.
    pub publish: Vec<PublishSpec>,
    /// Each `--env`, in order.
    pub env: Vec<EnvFlag>,
}

/// One `--env`: a variable for the guest, with the value written after `=`, or without one the
/// value the host has when the run starts.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvFlag {
    /// The variable.
    pub name: EnvVarName,
    /// The value written after `=`; `None` for the host's.
    pub value: Option<String>,
}

/// Shows the name only: the value can be a credential.
impl fmt::Debug for EnvFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvFlag")
            .field("name", &self.name)
            .field("value", &self.value.as_ref().map(|_| "..."))
            .finish()
    }
}

impl VmOptions {
    /// The first VM flag given, which a run on the host refuses.
    #[must_use]
    pub fn first_flag(&self) -> Option<&'static str> {
        [
            self.cpus.map(|_| "--cpus"),
            self.memory.map(|_| "--memory"),
            self.network.map(|_| "--network-preset"),
            (!self.allow_hosts.is_empty()).then_some("--allow-host"),
            (!self.publish.is_empty()).then_some("--publish"),
            (!self.env.is_empty()).then_some("--env"),
        ]
        .into_iter()
        .flatten()
        .next()
    }

    /// The flags as a step that repeats the run writes them: each given flag, in the order of
    /// [`first_flag`](Self::first_flag), with its value in the form the flag reads, except that
    /// `--env` names only its variable.
    pub(crate) fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(cpus) = self.cpus {
            args.extend(["--cpus".to_owned(), cpus.to_string()]);
        }
        if let Some(memory) = self.memory {
            args.extend(["--memory".to_owned(), memory.to_string()]);
        }
        if let Some(network) = self.network {
            args.extend(["--network-preset".to_owned(), network.to_string()]);
        }
        for host in &self.allow_hosts {
            args.extend(["--allow-host".to_owned(), host.to_string()]);
        }
        for spec in &self.publish {
            args.extend(["--publish".to_owned(), spec.to_string()]);
        }
        // By name only, so that no value given on the command line reaches a step's output or a
        // record that keeps it; the step takes the value from the shell's variable.
        for flag in &self.env {
            args.extend(["--env".to_owned(), flag.name.to_string()]);
        }
        args
    }
}

/// Whether a run's session is removed when the run ends (`--rm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOnExit {
    /// The session stays.
    Keep,
    /// The session is removed once the run has ended.
    Remove,
}
