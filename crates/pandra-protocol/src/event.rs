//! What an operation reports while it runs, which the command line shows as progress, warnings,
//! and the events of a run.

use serde::{Deserialize, Serialize};

use crate::{
    ConversationUpdate, ErrorObject, FinalAnswer, Issue, MemorySize, QuestNotice, RunResult,
    SessionNetwork, SessionStarted,
};

/// Something an operation reports while it runs.
///
/// The JSON stream of a run carries only what [`StreamEvent::project`](crate::StreamEvent::project)
/// keeps of it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// The operation started a coarse phase.
    Progress {
        /// The phase.
        phase: Phase,
        /// What the phase works on, such as an agent and its version, for people; it comes from
        /// projects and packages, so it is shown escaped.
        subject: Option<String>,
    },
    /// The running phase ended, and the operation goes on in no phase, such as with questions
    /// that can still end it; never in JSON.
    PhaseEnded,
    /// Bytes of a download arrived; never in JSON.
    Transfer {
        /// The bytes received so far.
        received: u64,
        /// The size the server announced, when it did.
        total: Option<u64>,
    },
    /// Something needs attention, and the operation continues.
    Warning(Issue),
    /// Another Pandra process holds a lock the operation needs, and the operation waits for it.
    LockWait {
        /// The lock that is held.
        lock: LockKind,
    },
    /// The run waits for the harness's background work while no turn runs; never in JSON.
    BackgroundWait,
    /// The run's session exists, before the harness starts.
    Session {
        /// The session, as the JSON stream shows it.
        started: SessionStarted,
        /// The name of the package the session runs, by which the progress lines name the
        /// agent; it comes from a package, so it is shown escaped; never in JSON.
        package_name: String,
    },
    /// The VM the run starts, emitted right after [`Event::Session`] and before a `--detach`
    /// hand-over, so before the machine starts; never in JSON.
    VmStarted {
        /// The image the session's disk was made from, as the run shows it.
        image: String,
        /// The virtual CPUs.
        cpus: u32,
        /// The memory.
        memory: MemorySize,
        /// The network's preset and how many destinations it lists.
        network: SessionNetwork,
    },
    /// The agent's hooks are turned off for the run, emitted before the harness starts when its
    /// package has hooks; never in JSON.
    HooksOff {
        /// How many hooks do not run.
        count: usize,
        /// The line of each hook that does not run, as [`crate::HookSummary::line`] writes it, with `-v`
        /// only; empty otherwise.
        hooks: Vec<String>,
    },
    /// The harness of a TUI run starts next and takes the terminal, after a VM's boot; never in
    /// JSON.
    HarnessTakesTerminal,
    /// The harness reported a step of its work: a message, a tool call, or a plan.
    Activity(ConversationUpdate),
    /// The harness produced its final answer.
    Answer(FinalAnswer),
    /// Pandra or the harness failed.
    Error(ErrorObject),
    /// The run ended; always the last event of a run.
    Result(RunResult),
    /// Bytes the harness wrote to its standard error, which only `-v` shows; never in JSON.
    HarnessStderr(Vec<u8>),
    /// Lines for people about what the operation did, such as what it saved, their text already
    /// escaped; never in JSON.
    Notice(Vec<String>),
    /// An event of the run of a quest's step or check, named `step`.
    Step {
        /// The name of the step or check.
        step: String,
        /// The run's event.
        event: Box<Event>,
    },
    /// What a quest reports of its own.
    Quest(QuestNotice),
}

/// The locks an operation can wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LockKind {
    /// The lock on the user's configuration file.
    Configuration,
    /// The lock on the store.
    Store,
    /// The lock every install of a managed harness and `pandra harness remove` take.
    HarnessInstall,
    /// The lock held while the VM backend's parts are downloaded and unpacked.
    VmAssets,
}

/// The coarse phases of a command, which the `progress` event of the CLI names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Phase {
    /// Fetching what the command needs from elsewhere.
    Fetching,
    /// Building a package.
    Building,
    /// Preparing the harness to run the agent.
    Preparing,
    /// Starting the harness.
    Starting,
    /// The harness is running the agent.
    Running,
}
