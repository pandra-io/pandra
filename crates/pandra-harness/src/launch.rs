//! How one run of a harness starts: what an adapter launches from, the launch description with
//! files named by role, and the codec or relay that talks to the harness.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_fs::EnvVars;
use pandra_package::{Hook, ServerName, Untrusted};
use pandra_protocol::{
    CredentialMethod, Effort, InstructionsMode, InteractionMode, PermissionMode, SessionId,
};
use serde_json::Value;

use crate::adapter::{FileRole, RoleRef};
use crate::codec::{Codec, EffortReport, ProtocolError};
use crate::effort::EffortLevels;
use crate::mcp::McpLaunchServer;
use crate::sign_in::SignIn;
use crate::skill_dirs::{self, SkillDirs};
use crate::workspace::WorkspaceItems;

/// What an adapter launches a run from.
pub struct LaunchInput<'a> {
    /// Whether the run starts a conversation or continues one.
    pub conversation: ConversationStart,
    /// How the run talks to the harness.
    pub interaction: InteractionMode,
    /// How much the harness may do without asking.
    pub permission: PermissionMode,
    /// How the package's instructions combine with the harness's; `None` when it has none.
    pub instructions: Option<InstructionsMode>,
    /// The model to request, in the harness's own naming; `None` lets the harness choose.
    pub model: Option<&'a str>,
    /// The reasoning effort to request; the codec confirms it with the harness before `Ready`.
    pub effort: Option<Effort>,
    /// The model provider, one of [`Capabilities::providers`](crate::Capabilities::providers); `None` for the harness's own.
    pub provider: Option<&'a str>,
    /// The JSON Schema the final answer must match, already checked by the operation and by
    /// [`Adapter::check_output_schema`](crate::Adapter::check_output_schema).
    pub output_schema: Option<&'a Value>,
    /// The user's own arguments for the harness, which go last and repeat none of the adapter's.
    pub harness_args: &'a [OsString],
    /// The environment snapshot, for values that depend on the host.
    pub env: &'a EnvVars,
    /// The contents of the files [`Adapter::host_files`](crate::Adapter::host_files) asked for, by their ID; a file that does
    /// not exist is absent.
    pub host_files: &'a BTreeMap<&'static str, Vec<u8>>,
    /// The method of the target's credential, when it has one: the adapter imports no host login
    /// then. The operation binds the variable's text after the launch; the adapter never sees it.
    pub credential: Option<&'static CredentialMethod>,
    /// The target's `harness-features`, Pandra's names.
    pub features: &'a [String],
    /// The agent's MCP servers, planned and expanded; empty when it has none.
    pub mcp: &'a [McpLaunchServer],
    /// The server of [`Self::mcp`] that the operation added as the run's answer tool, for a run
    /// with an output schema on a harness without structured answers of its own; `None` in every
    /// other run, whatever its servers are named, since an ACP client's servers can take any
    /// name.
    pub answer_server: Option<&'a ServerName>,
    /// The names of [`MCP_PASSTHROUGH`](crate::MCP_PASSTHROUGH) that the harness's environment
    /// sets, in that list's order, which stdio servers receive.
    pub mcp_passthrough: &'a [String],
    /// How long the harness waits for its MCP servers to connect.
    pub mcp_wait: Duration,
    /// The canonical project roots of the workspace: the work tree of its Git repository and,
    /// for a linked worktree, the main repository's; the workspace itself outside a repository.
    pub project_roots: &'a [PathBuf],
    /// The canonical `SKILL.md` paths found in [`Adapter::foreign_skill_dirs`](crate::Adapter::foreign_skill_dirs), without the home's
    /// when the run gets them.
    pub foreign_skills: &'a [PathBuf],
    /// Whether the run gets the user's skills (`skill-sources` holds `home`), which it otherwise
    /// disables.
    pub home_skills: bool,
    /// Whether the run's instructions hold preloaded skills, whose blocks give the paths that
    /// [`Adapter::preloaded_skill_path`](crate::Adapter::preloaded_skill_path) writes.
    pub preloaded_skills: bool,
    /// The directories the run gives the harness to load skills from: those of
    /// [`Adapter::skill_dirs`](crate::Adapter::skill_dirs), placed, and the user's when the run gets them, each also with its
    /// links resolved.
    pub skill_dirs: &'a SkillDirs,
    /// The directories of [`Adapter::readable_dirs`](crate::Adapter::readable_dirs), placed, each followed by its spelling with
    /// links resolved when that differs.
    pub readable_dirs: &'a [PathBuf],
    /// The first prompt of a run whose harness takes it at launch; `None` otherwise.
    pub prompt: Option<&'a str>,
    /// The cost the harness restores when it resumes the conversation, as
    /// [`Adapter::restored_cost`](crate::Adapter::restored_cost) reads it from the conversation's record; 0.0 for a new
    /// conversation.
    pub restored_cost: f64,
    /// Where the harness will run.
    pub place: LaunchPlace,
    /// Whether the guest holds the placeholder of the host login that
    /// [`Adapter::guest_login`](crate::Adapter::guest_login) described and the run bound, in that login's variables.
    pub guest_login: bool,
    /// The hooks the run gives the harness: the package's, or none when the run turns them off.
    pub hooks: &'a [Hook],
    /// The session's harness home where the harness runs: on the host with its links resolved, a
    /// guest's path in a VM; `None` when the caller places no home.
    pub home: Option<&'a Path>,
    /// What the run's preflight found the harness would load from the workspace on its own.
    pub workspace: &'a WorkspaceItems,
    /// The run's workspace where the harness runs, a guest's path in a VM, for a harness whose
    /// protocol names it; `None` when the caller places no workspace.
    pub cwd: Option<&'a Path>,
    /// The text of the instructions the generation's `instructions.md` holds, for a harness that
    /// takes them in its protocol rather than from the file.
    pub instructions_text: Option<&'a [u8]>,
    /// The run's `[harnesses.<harness>.settings]`, which the prepared home holds, for a launch
    /// that sets a key only where they leave it unset.
    pub harness_settings: &'a BTreeMap<String, Value>,
    /// The effort levels the harness's [`Adapter::effort_query`] found before the launch; `None`
    /// when the adapter has no query or the query gave no answer.
    ///
    /// [`Adapter::effort_query`]: crate::Adapter::effort_query
    pub effort_levels: Option<&'a EffortLevels>,
}

/// The settings of a launch that names none.
static NO_HARNESS_SETTINGS: BTreeMap<String, Value> = BTreeMap::new();

/// The items of a launch whose workspace was not scanned.
static NO_WORKSPACE_ITEMS: WorkspaceItems = WorkspaceItems::NONE;

/// Where the harness a launch describes will run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LaunchPlace {
    /// On the host, as the user's own processes run.
    #[default]
    Host,
    /// In a guest, such as a VM run's, whose network only reaches what the run's rules allow.
    Guest,
}

impl<'a> LaunchInput<'a> {
    /// Returns the input of a run that asks for nothing beyond its conversation, interaction,
    /// permission, environment, and host files: no instructions, model, effort, provider, schema,
    /// harness arguments, credential, features, MCP servers, project roots, skills, readable
    /// directories, restored cost, hooks, home, workspace items, working directory, instructions text,
    /// harness settings, or effort levels, launched on the host.
    pub fn new(
        conversation: ConversationStart,
        interaction: InteractionMode,
        permission: PermissionMode,
        env: &'a EnvVars,
        host_files: &'a BTreeMap<&'static str, Vec<u8>>,
    ) -> LaunchInput<'a> {
        LaunchInput {
            conversation,
            interaction,
            permission,
            instructions: None,
            model: None,
            effort: None,
            provider: None,
            output_schema: None,
            harness_args: &[],
            env,
            host_files,
            credential: None,
            features: &[],
            mcp: &[],
            answer_server: None,
            mcp_passthrough: &[],
            mcp_wait: Duration::ZERO,
            project_roots: &[],
            foreign_skills: &[],
            home_skills: false,
            preloaded_skills: false,
            skill_dirs: &skill_dirs::NONE,
            readable_dirs: &[],
            prompt: None,
            restored_cost: 0.0,
            place: LaunchPlace::Host,
            guest_login: false,
            hooks: &[],
            home: None,
            workspace: &NO_WORKSPACE_ITEMS,
            cwd: None,
            instructions_text: None,
            harness_settings: &NO_HARNESS_SETTINGS,
            effort_levels: None,
        }
    }
}

/// Shows the host files by their sizes only: they can hold credentials, such as provider keys.
impl fmt::Debug for LaunchInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host_files: BTreeMap<&str, usize> = self
            .host_files
            .iter()
            .map(|(id, contents)| (*id, contents.len()))
            .collect();
        f.debug_struct("LaunchInput")
            .field("conversation", &self.conversation)
            .field("interaction", &self.interaction)
            .field("permission", &self.permission)
            .field("instructions", &self.instructions)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("provider", &self.provider)
            .field("output_schema", &self.output_schema.map(|_| "..."))
            .field("harness_args", &self.harness_args)
            .field("env", self.env)
            .field("host_files", &host_files)
            .field("credential", &self.credential)
            .field("features", &self.features)
            .field("mcp", &self.mcp)
            .field("mcp_passthrough", &self.mcp_passthrough)
            .field("mcp_wait", &self.mcp_wait)
            .field("project_roots", &self.project_roots)
            .field("foreign_skills", &self.foreign_skills)
            .field("home_skills", &self.home_skills)
            .field("preloaded_skills", &self.preloaded_skills)
            .field("skill_dirs", self.skill_dirs)
            .field("readable_dirs", &self.readable_dirs)
            .field("prompt", &self.prompt.map(|_| "..."))
            .field("restored_cost", &self.restored_cost)
            .field("place", &self.place)
            .field("hooks", &self.hooks)
            .field("home", &self.home)
            .field("workspace", &self.workspace)
            .field("cwd", &self.cwd)
            .field(
                "instructions_text",
                &self.instructions_text.map(<[u8]>::len),
            )
            .field(
                "harness_settings",
                &self.harness_settings.keys().collect::<Vec<_>>(),
            )
            .field("effort_levels", &self.effort_levels)
            .finish()
    }
}

/// Whether a run starts a conversation or continues one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationStart {
    /// A new conversation for the session.
    New {
        /// The session.
        session: SessionId,
    },
    /// The conversation the harness knows as `native`.
    Resume {
        /// The session.
        session: SessionId,
        /// The harness's ID for the conversation.
        native: String,
    },
}

/// One run of a harness: how to start it, and how Pandra talks to it.
#[derive(Debug)]
pub enum Launch {
    /// Pandra drives the harness over pipes with a codec for its protocol.
    Driven {
        /// How to start the harness.
        description: LaunchDescription,
        /// The codec for the harness's standard input and output.
        codec: Box<dyn Codec>,
    },
    /// The harness takes over the terminal.
    Terminal {
        /// How to start the harness.
        description: LaunchDescription,
        /// What the launch knows of the effort level it asked for, which the run warns about
        /// before the harness takes the terminal, for an adapter that chose the level from the
        /// levels [`LaunchInput::effort_levels`] gives; `None` when the launch says nothing.
        effort: Option<EffortReport>,
    },
    /// The harness's client takes over the terminal and attaches, through the Unix socket the
    /// run serves ([`FileRole::Socket`]), to the harness's server, which Pandra runs on pipes; the
    /// run relays every message between them.
    Attached {
        /// How to start the server, whose standard input and output carry its protocol.
        server: LaunchDescription,
        /// What the run does to the client's messages on their way to the server.
        relay: Box<dyn Relay>,
        /// How to start the client, on the terminal: only its arguments, variables, and working
        /// directory are used, since the server's description holds the launch's files, home
        /// updates, sign-in, and credential variable.
        client: LaunchDescription,
        /// A codec that the run drives on a process started from `server`'s description before
        /// the server and the client start, until it is ready, and then stops; `None` for none.
        setup: Option<Box<dyn Codec>>,
    },
}

impl Launch {
    /// A launch that takes over the terminal and says nothing of the effort level.
    #[must_use]
    pub fn terminal(description: LaunchDescription) -> Self {
        Launch::Terminal {
            description,
            effort: None,
        }
    }

    /// The description and the codec of a launch Pandra drives; `None` for one that takes over
    /// the terminal.
    pub fn into_driven(self) -> Option<(LaunchDescription, Box<dyn Codec>)> {
        match self {
            Launch::Driven { description, codec } => Some((description, codec)),
            Launch::Terminal { .. } | Launch::Attached { .. } => None,
        }
    }
}

/// What the run does to the messages between the client and the server of an attached launch,
/// without I/O, as a [`Codec`] is for a harness Pandra drives. The server's messages reach the
/// client as they are.
pub trait Relay: Send + fmt::Debug {
    /// The line the server receives for the message `message` the client sent: one line with no
    /// line break in it, which the run ends with its own line end.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when the message breaks the protocol; the run then closes the
    /// client's connection.
    fn client_message(&mut self, message: &[u8]) -> Result<Vec<u8>, ProtocolError>;

    /// The longest message the client may send, when the relay holds its client to a bound of
    /// its own, as one in a VM: the run refuses a frame that would make a longer message before
    /// it holds the frame's payload, and closes the connection. `None` keeps the run's bound for
    /// a server's line.
    fn max_message(&self) -> Option<usize>;
}

/// How to start a harness, with files named by their role.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchDescription {
    /// The arguments after the program.
    pub args: Vec<LaunchArg>,
    /// The variables the adapter sets, on top of the run's environment.
    pub env: Vec<(OsString, LaunchArg)>,
    /// The files the backend writes in the run's private directory ([`FileRole::Run`]) before
    /// the harness starts, for content that must not appear on the command line, where other
    /// users of the machine can read it.
    pub files: Vec<LaunchFile>,
    /// The working directory.
    pub cwd: FileRole,
    /// Changes to the session's harness home made before the harness starts, such as a link to
    /// the host's login.
    pub home_updates: Vec<HomeUpdate>,
    /// How a person signs in, when this launch needs another description of the sign-in than
    /// [`Adapter::sign_in`](crate::Adapter::sign_in)'s, such as Codex's login kept in the keyring.
    pub sign_in: Option<SignIn>,
    /// The variable the operation puts the credential's placeholder or value in, when the
    /// harness reads it under another name than its method's `variable`; `None` otherwise.
    pub credential_variable: Option<&'static str>,
}

/// A change to the session's harness home that a launch needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeUpdate {
    /// A symbolic link at `path` in the home, replacing whatever is there.
    Link {
        /// The `/`-separated path in the home.
        path: String,
        /// What the link points to.
        target: LinkTarget,
    },
    /// Keys set in a JSON object file of the home that the harness also writes, every other key
    /// kept; a missing file is created as an object of only these keys, in a folder that exists.
    JsonKeys {
        /// The `/`-separated path of the file in the home.
        path: String,
        /// The keys, each set to its value.
        keys: Vec<JsonKey>,
    },
}

/// A key of a JSON object, nested under the objects its pointer names on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonKey {
    /// The keys from the top object down to the one set, such as `projects`, a path, and
    /// `hasTrustDialogAccepted`.
    pub pointer: Vec<String>,
    /// The value set.
    pub value: Value,
}

/// What a home link points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A file of the host, such as the user's own login.
    Host(PathBuf),
    /// A file named by its role, such as one in the run's private directory.
    Role(RoleRef),
}

impl LaunchDescription {
    /// Appends files and variables after the adapter built the description: the one place where
    /// the run adds its own, such as the secret proxy's. A later variable of the same name wins,
    /// and a file at a path already present fails when the files are written.
    pub fn extend(&mut self, files: Vec<LaunchFile>, env: Vec<(OsString, LaunchArg)>) {
        self.files.extend(files);
        self.env.extend(env);
    }
}

/// Shows the variables by name only: values imported from host settings can be credentials.
impl fmt::Debug for LaunchDescription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("LaunchDescription")
            .field("args", &self.args)
            .field("env", &env)
            .field("files", &self.files)
            .field("cwd", &self.cwd)
            .field("home_updates", &self.home_updates)
            .field("sign_in", &self.sign_in)
            .field("credential_variable", &self.credential_variable)
            .finish()
    }
}

/// A file of a launch, at a path relative to the run's private directory.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchFile {
    /// The `/`-separated path in the run's private directory.
    pub path: String,
    /// Its contents.
    pub contents: Vec<u8>,
    /// Its permission bits, such as `0o600`.
    pub mode: u32,
}

/// Shows the contents by size only: they can hold credentials imported from host settings.
impl fmt::Debug for LaunchFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchFile")
            .field("path", &self.path)
            .field("contents", &format_args!("{} bytes", self.contents.len()))
            .field("mode", &format_args!("{:#o}", self.mode))
            .finish()
    }
}

/// An argument or a variable's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchArg {
    /// Text passed as it is.
    Text(OsString),
    /// A path the backend resolves from its role.
    Path(RoleRef),
    /// A path the backend resolves from its role, written after `prefix`, such as `unix://`.
    Prefixed {
        /// The text before the path.
        prefix: OsString,
        /// The path.
        path: RoleRef,
    },
}

impl LaunchArg {
    /// `text` passed as it is.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::Text(text.into())
    }

    /// The file at `path` under `role`'s location.
    #[must_use]
    pub fn path(role: FileRole, path: &str) -> Self {
        Self::Path(RoleRef::new(role, path))
    }
}

/// How a harness's standard streams are connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioMode {
    /// Pipes, over which the codec speaks the protocol.
    Pipes,
    /// The terminal, which the harness takes over.
    Terminal,
}

/// Why an adapter cannot start a run as asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    /// The adapter does not support what the run asks for yet.
    #[error("this harness adapter does not support {feature}")]
    Unsupported {
        /// What is not supported, such as `resuming a conversation`.
        feature: &'static str,
    },
    /// The conversation to resume has an ID the harness never gives, so it names no file of the
    /// harness's.
    #[error("the conversation id {} is not one of this harness's", Untrusted(.native))]
    InvalidConversation {
        /// The ID, from the session's record.
        native: String,
    },
    /// The skills to disable do not fit in one argument of the harness.
    #[error("the list of skills to disable is too long for one argument")]
    SkillsArgumentTooLong,
}
