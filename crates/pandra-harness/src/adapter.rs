//! The adapter interface: what a harness can do at a version, how a package becomes its files, and
//! how one run of it starts.
//!
//! Adapters translate and nothing more: they read no files and start no processes. They name files
//! by role ([`FileRole`]), receive the contents of the host files they ask for, and return file
//! specifications, a launch description, and a codec, which the operations and the backend act on.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_package::{Hook, HookEvent, Package, SkillRef, Tree};
use pandra_protocol::{
    DefaultModel, HarnessKind, HarnessRules, InstructionsMode, InteractionMode, OwnedArg,
};
use serde_json::Value;

use crate::effort::EffortQuery;
use crate::guest_login::{GuestLogin, GuestLoginInput, GuestLoginUnsupported};
use crate::instruction_files::{ForeignSkillDirs, InstructionFiles};
use crate::launch::{HomeUpdate, Launch, LaunchError, LaunchInput};
use crate::models::ModelList;
use crate::prepare::{PrepareError, PreparedSkills};
use crate::record::{RecordEntry, Unreadable};
use crate::sign_in::SignIn;
use crate::skill_dirs::SkillDirs;
use crate::stored_key::{StoredFile, StoredKeyInput, StoredKeyLookup};
use crate::version::{HarnessVersion, VersionError, VersionPolicy};
use crate::workspace::WorkspaceCustomizations;

/// The cost that one line of a harness's record of the conversation `native` sets as the cost the
/// harness restores, given the line without its line end; `None` for a line that sets none. The
/// last line that sets a cost is the one the harness restores.
pub type RestoredCost = fn(line: &[u8], native: &str) -> Option<f64>;

/// One harness, as Pandra prepares, starts, and talks to it.
///
/// How the codec contract maps onto each harness's protocol is documented on [`Codec`](crate::Codec).
pub trait Adapter: Send + Sync + fmt::Debug {
    /// The harness this adapter runs.
    fn kind(&self) -> HarnessKind;

    /// The name of the harness's program, which discovery looks for on `PATH`.
    fn program_name(&self) -> &'static str;

    /// The harness's name in messages, such as `Claude Code`.
    fn display_name(&self) -> &'static str;

    /// The hook events the adapter delivers to its harness.
    fn hook_events(&self) -> &'static [HookEvent];

    /// How a person signs in.
    fn sign_in(&self) -> SignIn;

    /// The owned flags a Pandra option sets, each with the step that sets it the Pandra way.
    fn pandra_options(&self) -> &'static [PandraOption];

    /// Whether the harness expands `${NAME}` in the MCP server values it is given, so a `${` in
    /// them cannot be sent as written.
    fn expands_dollar_brace(&self) -> bool;

    /// Whether a resumed conversation keeps the instructions its first launch passed in `mode`,
    /// the session's instructions mode, so a resume's own instructions are not the only ones in
    /// effect.
    fn resume_keeps_instructions(&self, mode: InstructionsMode) -> bool;

    /// Whether the harness can replace its built-in instructions with the agent's; a run in
    /// `replace` on a harness that cannot runs in `append`. `true` by default.
    fn replaces_instructions(&self) -> bool {
        true
    }

    /// What `auto` mode needs beyond the model, said when a run asked for `auto` and the harness
    /// runs in another mode, such as an account or a platform; `None` by default.
    fn auto_mode_needs(&self) -> Option<&'static str> {
        None
    }

    /// Whether the harness's own instructions already tell the model when to load skills, so
    /// Pandra's skill guide would repeat them.
    fn guides_skill_loading(&self) -> bool {
        false
    }

    /// The name the harness shows the installed `skill` by, which a preloaded skill's block gives
    /// it; `<namespace>:<name>` for a plugin's skill and the bare name otherwise, by default.
    fn shown_skill(&self, skill: &SkillRef) -> String {
        skill.to_string()
    }

    /// The path a preloaded skill's block gives for the `SKILL.md` of the installed `skill`, when
    /// the harness's skill list gives the model no skill's path; the same text for every session,
    /// since the preload is part of the agent environment's identity. A launch learns from
    /// [`LaunchInput::preloaded_skills`] that its instructions hold such paths. `None` by default.
    fn preloaded_skill_path(&self, _skill: &SkillRef) -> Option<String> {
        None
    }

    /// The variable that names a client certificate the harness would send, which cannot pass
    /// through a proxy that terminates TLS; `None` when the harness has none.
    fn client_cert_env(&self) -> Option<&'static str>;

    /// Reads the version from what the program printed for `--version`; by default, a bare version
    /// such as `1.5.24` on the first line, as `agy` and Pi print it.
    ///
    /// # Errors
    ///
    /// Returns a [`VersionError`] when the output holds no version the adapter recognizes. The
    /// version is then unknown, and a run fails, because the capabilities depend on it.
    fn parse_version(&self, output: &[u8]) -> Result<HarnessVersion, VersionError> {
        let text = String::from_utf8_lossy(output);
        text.lines().next().unwrap_or_default().trim().parse()
    }

    /// The versions the adapter supports.
    fn version_policy(&self) -> &VersionPolicy;

    /// What the harness can do at `version`, which the preflight checks a run against.
    fn capabilities(&self, version: &HarnessVersion) -> Capabilities;

    /// The keywords of `schema`, a structured answer's JSON Schema, that the harness does not
    /// enforce, so that a run with it is refused before anything starts; empty when the harness
    /// enforces every keyword the schema uses. The operation checks the schema's size, dialect,
    /// root, and references before asking.
    fn check_output_schema(&self, schema: &Value) -> Vec<String>;

    /// The variables of the harness namespaces that every run keeps: those for authentication and
    /// model providers. Every other variable of those namespaces is removed.
    fn env_allowlist(&self) -> &'static [&'static str];

    /// What the configuration's validity depends on for this harness: the variables it sets
    /// and a credential fills, what a credential removes, its reserved settings keys, its
    /// `harness-features` names, and the arguments it passes itself.
    fn rules(&self) -> HarnessRules;

    /// The variables the adapter sets in every run, which an agent cannot declare under `[env]`
    /// because its value would never reach the harness (the issue `env_reserved`): its rules'
    /// `reserved_env`.
    fn env_reserved(&self) -> &'static [&'static str] {
        self.rules().reserved_env
    }

    /// The variables [`launch`](Adapter::launch) sets only for a launch in a guest
    /// ([`LaunchPlace::Guest`](crate::LaunchPlace::Guest)): the harness's own switches for traffic a VM run's network rules
    /// would refuse. None of them is reserved, so a run on the host keeps the user's value, and
    /// the guest's launch keeps the adapter's over the configuration's. None by default.
    fn guest_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// The variables of the host environment that place the harness's own configuration, such as
    /// `CLAUDE_CONFIG_DIR`: the adapter sets each of them in every run and reads the host's value
    /// through [`host_value`](crate::host_value), and a run passes the host's values on to nested
    /// invocations as `PANDRA_HOST_<NAME>`.
    fn host_env(&self) -> &'static [&'static str];

    /// The host files the adapter needs for reusing a login, found from the environment snapshot
    /// `env` (read through [`host_value`](crate::host_value)) and the user's home directory
    /// `home`. Their contents arrive in [`LaunchInput::host_files`].
    fn host_files(&self, env: &EnvVars, home: &Path) -> Vec<HostFile>;

    /// The host files a guest login needs besides [`host_files`](Self::host_files), such as the
    /// login file read in full; an entry with the ID of one of `host_files` replaces that entry.
    /// They are read only for a VM run without a target credential, and never reach a launch.
    fn guest_login_files(&self, _env: &EnvVars, _home: &Path) -> Vec<HostFile> {
        Vec::new()
    }

    /// The host's login as a guest uses it through a placeholder, `None` when the host has no
    /// login for the run's provider. It reads nothing itself.
    ///
    /// # Errors
    ///
    /// [`GuestLoginUnsupported`] for a login that cannot work with a placeholder or that lies
    /// outside the harness's login store.
    fn guest_login(
        &self,
        _input: &GuestLoginInput<'_>,
    ) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
        Ok(None)
    }

    /// The user's files that decide whether the harness uses a key it keeps outside the run's
    /// home, found from the environment snapshot `env` and the user's home `home`; none when
    /// `run_env`, the run's environment variables, holds a login the harness takes before the
    /// key, since the files then decide nothing, and none by default.
    fn stored_key_files(&self, _env: &EnvVars, _run_env: &EnvVars, _home: &Path) -> Vec<HostFile> {
        Vec::new()
    }

    /// The key the harness would use in the user's own shell, decided from `input` as the
    /// harness decides it; [`StoredKeyLookup::None`] by default. It reads nothing itself.
    fn stored_key(&self, _input: &StoredKeyInput<'_>) -> StoredKeyLookup {
        StoredKeyLookup::None
    }

    /// The file of a session's home `home` where the harness keeps a login signed in inside the
    /// run, which later runs do not reuse; `None` by default.
    fn session_login_file(&self, _home: &Path) -> Option<HostFile> {
        None
    }

    /// Whether `session`, the contents of [`session_login_file`](Self::session_login_file), holds
    /// a login that `user`, the files of [`stored_key_files`](Self::stored_key_files) as read,
    /// does not; `false` when a file it decides by is past its bound, and by default.
    fn session_only_login(
        &self,
        _session: &[u8],
        _user: &BTreeMap<&'static str, StoredFile>,
    ) -> bool {
        false
    }

    /// The instruction files the harness reads for itself: the user's in the home, found from the
    /// environment snapshot `env` and the user's home directory `home`, and a repository's, which
    /// the `home` and `repo` instruction sources add to a run.
    fn instruction_files(&self, env: &EnvVars, home: &Path) -> InstructionFiles;

    /// The directory of the user's skills, relative to the home, which the `home` skill source
    /// keeps enabled; `None` by default, for a harness whose user skills Pandra does not name.
    fn home_skill_dir(&self) -> Option<&'static str> {
        None
    }

    /// The directory, relative to the home, where the harness writes a folder named for each MCP
    /// server whose tools it listed, which tells a run that cannot ask the harness which servers
    /// connected; `None` by default, for a harness the codec asks.
    fn server_status_dir(&self) -> Option<&'static str> {
        None
    }

    /// The directory where the harness, run by the user without Pandra, reads the user's own
    /// skills, found from the environment snapshot `env` and the user's home `home`.
    fn user_skill_dir(&self, env: &EnvVars, home: &Path) -> PathBuf;

    /// The directories, by role, where the launch gives the harness the skills Pandra installed,
    /// below which a read of a `SKILL.md` loads a skill; none by default, for a harness whose
    /// skill loads Pandra does not title.
    fn skill_dirs(&self) -> Vec<RoleRef> {
        Vec::new()
    }

    /// The directories, by role, outside the workspace that hold files the agent reads, such as
    /// the other files of its skills, which a launch in `read-only` lets the agent read; none by
    /// default.
    fn readable_dirs(&self) -> Vec<RoleRef> {
        Vec::new()
    }

    /// Turns the package and its prepared skills into the assets of an agent environment and the
    /// entries of a harness home.
    ///
    /// # Errors
    ///
    /// Returns a [`PrepareError`] when package content cannot be prepared for the harness.
    fn prepare(&self, input: &PrepareInput<'_>) -> Result<Preparation, PrepareError>;

    /// Describes one run of the harness, and returns the codec that speaks its protocol.
    ///
    /// # Errors
    ///
    /// Returns a [`LaunchError`] when the adapter cannot start the run as asked.
    fn launch(&self, input: &LaunchInput<'_>) -> Result<Launch, LaunchError>;

    /// How a run of `interaction` asks the harness which effort levels `model`, or the default
    /// model, offers, before a launch whose harness cannot report its effort: the query runs in
    /// its own folder `query_home`, from the `home` entries the preparation generated and the
    /// user's home `user_home`; `None` by default, for a harness that needs no query.
    fn effort_query(
        &self,
        _query_home: &Path,
        _home: &[HomeEntry],
        _user_home: &Path,
        _model: Option<&str>,
        _interaction: InteractionMode,
    ) -> Option<EffortQuery> {
        None
    }

    /// Where the models a new target may choose come from, with `home` the empty folder a query
    /// runs in; [`ModelList::None`] by default, for a harness whose list Pandra does not read.
    fn models(&self, _home: &Path) -> ModelList {
        ModelList::None
    }

    /// Where the harness keeps the conversation `native`, when the adapter knows it before the
    /// harness says, such as Claude Code's `projects/pandra/<uuid>.jsonl` in the home; `None` for
    /// harnesses that report it in [`CodecEvent::Conversation`](crate::CodecEvent::Conversation).
    fn conversation_file(&self, native: &str) -> Option<RoleRef>;

    /// Where the harness keeps the conversation `native`, which it chose and named in
    /// [`CodecEvent::Conversation`](crate::CodecEvent::Conversation) without its file, or in a TUI
    /// hook beside a file its records do not come from, such as `agy`'s full transcript in the
    /// home; `None` by default, for a harness whose codec or hook names the file or whose
    /// conversations Pandra names.
    fn named_conversation_file(&self, _native: &str) -> Option<RoleRef> {
        None
    }

    /// The entries of one line of the harness's record of a conversation, without its line end: an
    /// empty list for a line the adapter reads but does not show, such as bookkeeping or a type it
    /// does not know. A call that reads a `SKILL.md` below one of `skill_dirs`, the directories of
    /// every run of the session, is titled by the skill.
    ///
    /// # Errors
    ///
    /// Returns [`Unreadable`] when the line is not a JSON object, or when the fields the adapter
    /// reads have other types than the record gives them.
    fn record_entries(
        &self,
        line: &[u8],
        skill_dirs: &SkillDirs,
    ) -> Result<Vec<RecordEntry>, Unreadable>;

    /// How the record of a conversation ([`Adapter::conversation_file`]) gives the cost the
    /// harness restores when it resumes the conversation and counts in the costs it reports; `None`
    /// for a harness whose reported cost starts at zero in each process.
    fn restored_cost(&self) -> Option<RestoredCost> {
        None
    }

    /// The vendor's releases that Pandra installs as managed versions; `None` for a harness it
    /// does not install yet.
    fn releases(&self) -> Option<&dyn crate::managed::Releases>;

    /// The command that `prompt`, given as the first prompt of the harness's terminal interface,
    /// would run instead of reaching the model as text, such as `/clear`; `None` when it reaches
    /// the model as written, which is the default.
    fn terminal_command(&self, prompt: &str) -> Option<String> {
        let _ = prompt;
        None
    }

    /// Whether a prompt a headless run or an ACP endpoint hands over reaches the model as text,
    /// whatever the harness's version; every prompt does by default.
    fn literal_prompts(&self) -> LiteralPrompts {
        LiteralPrompts::Always
    }

    /// The update of the home that lets the harness use the credential in `env`, its final
    /// environment, without asking the user first, such as Claude Code's terminal interface does
    /// once per home for an `ANTHROPIC_API_KEY`; `None` when it does not ask, which is the
    /// default. The run chose the credential, so the harness need not ask about it. `env` holds
    /// credentials' text: the adapter keeps none of it but what the harness itself would record.
    fn credential_approval(
        &self,
        interaction: InteractionMode,
        env: &[(OsString, OsString)],
    ) -> Option<HomeUpdate> {
        let _ = (interaction, env);
        None
    }

    /// The start a placeholder for the credential in `variable` must have, where the harness
    /// reads the credential's shape (the proxy's placeholder then carries it); empty otherwise.
    fn credential_placeholder_prefix(&self, variable: &str) -> &'static str {
        let _ = variable;
        ""
    }

    /// The provider and model the harness uses when a run names neither, from `harness_settings`
    /// (`[harnesses.<kind>.settings]`) or else from the host's own settings in `host_files`,
    /// which [`Self::host_files`] found from `env` and `home`; `None` when the harness has none.
    fn default_model(
        &self,
        _harness_settings: &BTreeMap<String, Value>,
        _env: &EnvVars,
        _home: &Path,
        _host_files: &BTreeMap<&'static str, Vec<u8>>,
    ) -> Option<DefaultModel> {
        None
    }

    /// The variables the harness reads for itself because of its settings in `host_files`, such
    /// as the variable that holds a model provider's key, which nothing a run adds may take;
    /// none by default.
    fn host_env_names(&self, _host_files: &BTreeMap<&'static str, Vec<u8>>) -> Vec<String> {
        Vec::new()
    }

    /// The directories of other tools' skills the harness also loads, which a launch receives
    /// the `SKILL.md` files of ([`LaunchInput::foreign_skills`]) to disable them; none by default.
    fn foreign_skill_dirs(&self) -> ForeignSkillDirs {
        ForeignSkillDirs::NONE
    }

    /// The directories of the session's home, relative to it, whose files would let the harness
    /// act beyond `read-only`, such as rules that run a command outside its sandbox; a `read-only`
    /// run is refused while one of them holds an entry that Pandra did not generate. None by
    /// default.
    fn read_only_home_dirs(&self) -> &'static [&'static str] {
        &[]
    }

    /// The entries of those directories, as `dir/name`, that the harness itself writes and loads
    /// only as the run's settings say, such as skills synchronized from the user's account; the
    /// refusal passes them. None by default.
    fn harness_home_entries(&self) -> &'static [&'static str] {
        &[]
    }

    /// What the harness loads from a workspace on its own, which a run's preflight scans; nothing
    /// by default.
    fn workspace_customizations(&self) -> WorkspaceCustomizations {
        WorkspaceCustomizations::NONE
    }

    /// Why the harness, in a run of `interaction`, would not take `text`, instructions a launch
    /// gives it, as written, such as a form it replaces with a file's contents resolved from
    /// where Pandra writes the text; `None` when it takes the text as it is, which is the default.
    fn undeliverable_instructions(
        &self,
        text: &[u8],
        interaction: InteractionMode,
    ) -> Option<&'static str> {
        let _ = (text, interaction);
        None
    }
}

/// An owned flag of the harness that a Pandra option sets instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PandraOption {
    /// The owned flag's long form, as [`OwnedArg::long`] spells it.
    pub owned: &'static str,
    /// What Pandra sets in its place.
    pub sets: PandraSetting,
}

/// A setting Pandra's own options make, which an owned flag would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PandraSetting {
    /// `--model`.
    Model,
    /// `--effort`.
    Effort,
    /// `--provider`.
    Provider,
    /// `--permission-mode bypass`.
    SkipPermissions,
}

/// What a harness can do at one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// Whether the harness skips permission checks when it runs as root.
    pub bypass_as_root: RootRule,
    /// The arguments the adapter passes itself, which a user's harness arguments may not repeat.
    pub owned_args: &'static [OwnedArg],
    /// The model providers a run may select, by the names `--provider` takes.
    pub providers: &'static [&'static str],
    /// How the harness gives a final answer that matches a JSON Schema.
    pub structured_answers: StructuredAnswers,
    /// The ways of talking to the harness that its launch accepts at this version.
    pub interactions: &'static [InteractionMode],
    /// Whether a provider outside [`Self::providers`] may be selected when no target credential
    /// is used.
    pub other_providers: bool,
}

/// How a harness gives a final answer that matches a JSON Schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredAnswers {
    /// It makes the answer match the schema itself, refusing a schema it cannot enforce.
    Native,
    /// Its agent calls Pandra's answer tool, which checks the answer against the schema.
    AnswerTool,
}

/// Whether a harness skips permission checks when it runs as root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootRule {
    /// As root as for any other user.
    Allowed,
    /// Not as root, unless the child environment sets `variable` to exactly `value`.
    RefusedUnless {
        /// The variable's name.
        variable: &'static str,
        /// The value it must have.
        value: &'static str,
    },
}

/// Whether a harness takes every prompt as text for the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralPrompts {
    /// Every prompt reaches the model as text, one starting with `/` included.
    Always,
    /// A prompt starting with `/` may run a harness command instead, so a headless or ACP run
    /// refuses it before it is handed over.
    RefuseLeadingSlash,
    /// A prompt whose first word after a `/` is one of the commands the harness reports
    /// ([`HarnessReport::commands`](crate::HarnessReport::commands)) would run that command, so it
    /// is refused before it is handed over.
    RefuseListedCommands,
}

/// A host file an adapter reads for reusing a login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFile {
    /// The key of its contents in [`LaunchInput::host_files`].
    pub id: &'static str,
    /// Where the file is on the host.
    pub path: PathBuf,
    /// The most bytes of it the adapter takes.
    pub max_bytes: u64,
}

/// The places a launch or a preparation names files in, which the backend decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileRole {
    /// The prepared assets of the agent environment, read-only and shared by its sessions.
    Generation,
    /// The session's writable harness home.
    Home,
    /// The run's workspace.
    Workspace,
    /// The running Pandra binary.
    PandraBin,
    /// A directory private to the run, readable only by the user, which holds the files of the
    /// launch description ([`LaunchDescription::files`](crate::LaunchDescription::files)).
    Run,
    /// The Unix socket the run serves for the client of an attached launch
    /// ([`Launch::Attached`]); a file, so a reference to it has an empty path.
    Socket,
}

/// A file named by its role.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RoleRef {
    /// Where the path starts.
    pub role: FileRole,
    /// A `/`-separated path relative to the role's location; empty for the location itself.
    pub path: String,
}

impl RoleRef {
    /// The file at `path` under `role`'s location.
    #[must_use]
    pub fn new(role: FileRole, path: &str) -> Self {
        Self {
            role,
            path: path.to_owned(),
        }
    }
}

/// The instructions a run passes to the harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instructions<'a> {
    /// The text the adapter writes where the harness reads its instructions: the package's
    /// `instructions.md` as it is, or the Pandra-level text before the package's.
    pub text: Cow<'a, [u8]>,
    /// How they combine with the harness's own.
    pub mode: InstructionsMode,
}

/// What an adapter prepares from.
#[derive(Debug, Clone)]
pub struct PrepareInput<'a> {
    /// The package.
    pub package: &'a Package,
    /// The package's skills, prepared by [`prepare_skills`](crate::prepare_skills), with any Pandra
    /// adds of its own; an adapter places every skill `skills.names` lists, not only the
    /// manifest's, and the plugin folder of each namespace of the package's manifest.
    pub skills: &'a PreparedSkills,
    /// `[harnesses.<kind>.settings]`, by top-level key; with `features`, part of the
    /// environment's identity.
    pub harness_settings: &'a BTreeMap<String, Value>,
    /// The target's `harness-features`, Pandra's names.
    pub features: &'a [String],
    /// The instructions the run passes; `None` when there are none.
    pub instructions: Option<Instructions<'a>>,
    /// The hooks the run gives the harness: the package's, or none when the run turns them off.
    pub hooks: &'a [Hook],
}

/// The files an adapter prepares for a package.
#[derive(Debug, Clone, PartialEq)]
pub struct Preparation {
    /// The settings that shape the harness home, part of the agent environment's identity.
    pub settings: BTreeMap<String, Value>,
    /// The assets every session of the agent environment shares, such as instructions and
    /// skills.
    pub generation: Tree,
    /// The entries Pandra generates in each harness home.
    pub home: Vec<HomeEntry>,
}

/// An entry Pandra generates in a harness home, at a path relative to the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeEntry {
    /// A regular file.
    File {
        /// The `/`-separated path in the home.
        path: String,
        /// Its contents.
        contents: Vec<u8>,
        /// Its permission bits, such as `0o644`.
        mode: u32,
    },
    /// A symbolic link.
    Link {
        /// The `/`-separated path in the home.
        path: String,
        /// What the link points to.
        target: RoleRef,
    },
}
