//! The guild of the `guild` and `quest` tests: a repository `app` whose guild file the tests write,
//! an OCI member `reviewer` in a fake registry, path members the tests write, a home of its own,
//! and the TOML of its members and profiles.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::{EnvVars, NetworkMode, remove_tree};
use pandra_ops::session::{RemoveSessionsRequest, list_sessions, session_rm};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Confirmations, Context, ContextOptions, GuildLockRequest, GuildTrustRequest, OpError,
    OperationLimits, guild_lock, guild_trust,
};
use pandra_package::OciArtifact;
use pandra_protocol::{GuildDocument, GuildLabel, QuestId, RunGuildLabel, SessionRemoveDocument};
use pandra_state::{Force, Listed, Sessions, Store};
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, GitFixture, HarnessFixture, SCENARIO_SUFFIX, Scenario, TempDir,
    TlsServer, UploadPack,
};
use serde_json::Value;

use crate::remote::{FixedClock, Registry, simple};

/// The Claude Code release the fake bucket serves as its newest stable one.
pub(crate) const STABLE: &str = "2.1.311";

/// The guild file's table of the member `name`, with each of `fields` as a string.
pub(crate) fn member(name: &str, fields: &[(&str, &str)]) -> String {
    table(&format!("members.{name}"), fields)
}

/// The guild file's table of the profile `profile` for the member `member`, with each of `fields`
/// as a string.
pub(crate) fn profile(profile: &str, member: &str, fields: &[(&str, &str)]) -> String {
    table(&format!("profiles.{profile}.members.{member}"), fields)
}

fn table(header: &str, fields: &[(&str, &str)]) -> String {
    let mut text = format!("[{header}]\n");
    for (key, value) in fields {
        writeln!(text, "{key} = \"{value}\"").expect("a string takes text");
    }
    text
}

/// The `pandra.toml` of a project `name` whose one instruction file is `instructions.md`.
pub(crate) fn agent_manifest(name: &str) -> String {
    format!("name = \"{name}\"\n\n[[instructions]]\npath = \"instructions.md\"\n")
}

/// Options that differ from the default only in `network`.
pub(crate) fn network(network: NetworkMode) -> ContextOptions {
    ContextOptions {
        network,
        ..ContextOptions::default()
    }
}

/// Options that answer every question yes.
pub(crate) fn assume_yes() -> ContextOptions {
    ContextOptions {
        confirmations: Confirmations::AssumeYes,
        ..ContextOptions::default()
    }
}

/// A builder of a context of a fixture at `root`, also one in another process, with no options:
/// `dir` as the current directory, the directory `home` of `root` as its home, `PATH` of
/// `root/bin`, Git kept to the fixture, and the fixed clock.
pub(crate) fn context_builder_at(root: &Path, dir: &Path, home: &str) -> ContextBuilder {
    fs::create_dir_all(root.join(home)).expect("a home");
    ContextBuilder::new(dir)
        .var("HOME", root.join(home))
        // No repository above the fixture counts, whatever the machine has.
        .var("GIT_CEILING_DIRECTORIES", root)
        .var("PATH", root.join("bin"))
        .var("GIT_CONFIG_NOSYSTEM", "1")
        .var("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .clock(Arc::new(FixedClock))
}

/// The configuration file of a fixture at `root` built [`GuildFixture::with_harness`], which
/// every context of the fixture names, also one in another process.
pub(crate) fn config_file_at(root: &Path) -> PathBuf {
    root.join("config.toml")
}

/// The Git server and the release bucket of a fixture built [`GuildFixture::with_servers`].
pub(crate) struct Servers {
    /// The repository `acme/agents.git`, with the project `docs-writer` tagged `v0.3.0`.
    pub(crate) repo: GitFixture,
    /// The smart-HTTP server of the repository.
    pub(crate) git: TlsServer,
    /// The fake Claude Code release bucket, whose newest stable release is [`STABLE`].
    pub(crate) releases: FakeReleaseServer,
}

/// A repository `app`, the OCI member `reviewer` at `1.2.0` in a fake registry, a home of its own,
/// and `git` alone on `PATH`. A test writes the guild file, with [`write_guild`](Self::write_guild)
/// or [`write_guild_file`](Self::write_guild_file).
pub(crate) struct GuildFixture {
    pub(crate) root: TempDir,
    pub(crate) registry: Registry,
    pub(crate) reviewer: OciArtifact,
    /// The fake Claude Code on `PATH`, with a configuration file of the fixture's own.
    claude: Option<HarnessFixture>,
    servers: Option<Servers>,
    /// The limits of every context the fixture builds.
    limits: OperationLimits,
}

impl GuildFixture {
    pub(crate) async fn new() -> Self {
        let root = TempDir::new();
        let registry = Registry::new();
        let reviewer = simple("Review.\n").await;
        registry
            .registry
            .put_package("acme/reviewer", Some("1.2.0"), &reviewer);
        // The repository the guild is in.
        GitFixture::init(&root.path().join("app"));
        fs::write(root.path().join("gitconfig"), "").expect("global Git configuration");
        fs::create_dir_all(root.path().join("home")).expect("a home");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).expect("create bin");
        let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
        let git = pandra_fs::find_program("git", &path).expect("git on PATH");
        std::os::unix::fs::symlink(git, bin.join("git")).expect("link git");
        Self {
            root,
            registry,
            reviewer,
            claude: None,
            servers: None,
            limits: OperationLimits::default(),
        }
    }

    /// The fixture with the fake Claude Code on `PATH` playing `scenario`, and a configuration
    /// file of its own, which every context names.
    pub(crate) fn with_harness(self, scenario: &Scenario) -> Self {
        let claude = HarnessFixture::install(&self.root.path().join("bin"), scenario);
        fs::write(self.config_file(), "").expect("the configuration");
        Self {
            claude: Some(claude),
            ..self
        }
    }

    /// The fixture with [`Servers`], which every context trusts and takes its releases from.
    pub(crate) fn with_servers(self) -> Self {
        let root = self.root.path();
        let repo = GitFixture::init(&root.join("remote/acme/agents.git"));
        repo.write(
            "docs-writer/pandra.toml",
            b"name = \"docs-writer\"\nversion = \"0.3.0\"\n\n[[instructions]]\npath = \"instructions.md\"\n",
        );
        repo.write("docs-writer/instructions.md", b"Write the docs.\n");
        repo.commit_all("v0.3.0");
        repo.git(&["tag", "v0.3.0"]);
        let git = TlsServer::start(UploadPack::new(&root.join("remote")).smart_http());
        let releases = FakeReleaseServer::start(
            STABLE,
            vec![FakeRelease::everywhere(
                STABLE,
                FakeReleaseServer::script_binary(STABLE),
            )],
        );
        Self {
            servers: Some(Servers {
                repo,
                git,
                releases,
            }),
            ..self
        }
    }

    /// The fixture whose contexts have `limits`.
    pub(crate) fn with_limits(self, limits: OperationLimits) -> Self {
        Self { limits, ..self }
    }

    pub(crate) fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    /// The fake Claude Code of a fixture built [`with_harness`](Self::with_harness).
    pub(crate) fn claude(&self) -> &HarnessFixture {
        self.claude
            .as_ref()
            .expect("the fixture was built with a harness")
    }

    /// The servers of a fixture built [`with_servers`](Self::with_servers).
    pub(crate) fn servers(&self) -> &Servers {
        self.servers
            .as_ref()
            .expect("the fixture was built with servers")
    }

    /// The configuration file of a fixture built [`with_harness`](Self::with_harness).
    pub(crate) fn config_file(&self) -> PathBuf {
        config_file_at(self.root.path())
    }

    /// Writes the project `agents/<name>` of a path member `name`, whose instruction file says
    /// `instructions`.
    pub(crate) fn write_agent(&self, name: &str, instructions: &str) {
        let dir = self.app().join("agents").join(name);
        fs::create_dir_all(&dir).expect("the member's project");
        fs::write(dir.join("pandra.toml"), agent_manifest(name)).expect("pandra.toml");
        fs::write(dir.join("instructions.md"), instructions).expect("instructions");
    }

    /// The canonical directory of the path member `name`, as the configuration keys it.
    pub(crate) fn member_dir(&self, name: &str) -> String {
        fs::canonicalize(self.app().join("agents").join(name))
            .expect("canonical")
            .to_str()
            .expect("UTF-8")
            .to_owned()
    }

    /// The `[members.reviewer]` table, at `tag`.
    pub(crate) fn reviewer_member(&self, tag: &str) -> String {
        member(
            "reviewer",
            &[("oci", &format!("{}:{tag}", self.reviewer_repository()))],
        )
    }

    pub(crate) fn reviewer_repository(&self) -> String {
        format!("{}/acme/reviewer", self.registry.host())
    }

    /// The URL of the servers' repository.
    pub(crate) fn git_url(&self) -> String {
        self.servers().git.url("/acme/agents.git")
    }

    /// The commit the servers' repository is at.
    pub(crate) fn head(&self) -> String {
        self.servers()
            .repo
            .git(&["rev-parse", "HEAD"])
            .trim()
            .to_owned()
    }

    /// The members of a fixture built [`with_servers`](Self::with_servers): `reviewer` at `tag`,
    /// `docs-writer` from the servers' repository, and the path member `release-notes`.
    pub(crate) fn members(&self, tag: &str) -> String {
        let docs_writer = member(
            "docs-writer",
            &[
                ("git", &self.git_url()),
                ("path", "docs-writer"),
                ("tag", "v0.3.0"),
            ],
        );
        let release_notes = member("release-notes", &[("path", "agents/release-notes")]);
        format!(
            "{}\n{docs_writer}\n{release_notes}",
            self.reviewer_member(tag)
        )
    }

    /// Writes `text` as the guild file.
    pub(crate) fn write_guild_file(&self, text: &str) {
        fs::write(self.app().join("pandra-guild.toml"), text).expect("write the guild file");
    }

    /// Writes the guild file: `reviewer` at `1.2.0`, the path member `writer`, then `quests`, the
    /// quests' tables and profiles.
    pub(crate) fn write_guild(&self, quests: &str) {
        self.write_guild_with(&self.reviewer_member("1.2.0"), quests);
    }

    /// Writes the guild file: `members`, the path member `writer`, then `quests`.
    pub(crate) fn write_guild_with(&self, members: &str, quests: &str) {
        let writer = member("writer", &[("path", "agents/writer")]);
        self.write_guild_file(&format!("{members}\n{writer}\n{quests}"));
    }

    /// Writes `text` as the quest file of the quest `name`, in `quests/<name>`, and returns the
    /// guild file's table that names it.
    pub(crate) fn write_quest(&self, name: &str, text: &str) -> String {
        pandra_test_support::write_quest(&self.app(), name, text)
    }

    /// Writes each of `quests`, a name and its quest file's text, and returns the guild file's
    /// tables that name them, in order.
    pub(crate) fn write_quests(&self, quests: &[(&str, &str)]) -> String {
        quests
            .iter()
            .map(|(name, text)| self.write_quest(name, text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Writes the schema `name` in the directory of the quest `quest`, under `schemas/`.
    pub(crate) fn write_schema(&self, quest: &str, name: &str, text: &str) {
        let path = self
            .app()
            .join("quests")
            .join(quest)
            .join("schemas")
            .join(name);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the schemas directory");
        fs::write(path, text).expect("write the schema");
    }

    /// Writes the configuration file of a fixture built [`with_harness`](Self::with_harness).
    pub(crate) fn write_config(&self, text: &str) {
        fs::write(self.config_file(), text).expect("write the configuration");
    }

    fn lockfile_path(&self) -> PathBuf {
        self.app().join("pandra-guild.lock")
    }

    pub(crate) fn lockfile(&self) -> Option<String> {
        fs::read_to_string(self.lockfile_path()).ok()
    }

    /// A builder of a context with the fixture's variables and no options, in `dir`, whose home
    /// is the directory `home` of the fixture's root.
    pub(crate) fn context_builder(&self, dir: &Path, home: &str) -> ContextBuilder {
        let builder = context_builder_at(self.root.path(), dir, home);
        match &self.servers {
            Some(servers) => builder
                .var("GIT_SSL_CAINFO", servers.git.ca_file())
                .var("SSL_CERT_FILE", servers.releases.ca_file()),
            None => builder,
        }
    }

    /// A context in `dir` with `options` and the variables `extra`, whose home is the directory
    /// `home` of the fixture's root, and the fixture's limits.
    ///
    /// # Panics
    ///
    /// When `options` carries other limits than the default: a fixture's limits are set with
    /// [`with_limits`](Self::with_limits) alone, so limits in `options` are never dropped unseen.
    pub(crate) fn context_as(
        &self,
        home: &str,
        dir: &Path,
        options: ContextOptions,
        extra: &[(&str, &str)],
    ) -> Context {
        assert_eq!(
            options.limits,
            OperationLimits::default(),
            "a guild fixture takes its limits from `with_limits`, not from the context's options"
        );
        let mut options = ContextOptions {
            limits: self.limits,
            ..options
        };
        if self.claude.is_some() {
            options.config_file = Some(self.config_file());
        }
        if let Some(servers) = &self.servers {
            options.harness_releases_base = Some(servers.releases.base_url());
        }
        self.context_builder(dir, home)
            .vars(extra.iter().copied())
            .options(options)
            .build()
            .expect("a context")
    }

    /// A context whose current directory is `dir`, with `options` and the variables `extra`.
    ///
    /// # Panics
    ///
    /// When `options` carries other limits than the default, as [`context_as`](Self::context_as)
    /// does: set them with [`with_limits`](Self::with_limits).
    pub(crate) fn context_in(
        &self,
        dir: &Path,
        options: ContextOptions,
        extra: &[(&str, &str)],
    ) -> Context {
        self.context_as("home", dir, options, extra)
    }

    /// A context in the guild's directory with `options` and the variables `extra`.
    ///
    /// # Panics
    ///
    /// When `options` carries other limits than the default, as [`context_as`](Self::context_as)
    /// does: set them with [`with_limits`](Self::with_limits).
    pub(crate) fn context_with(&self, options: ContextOptions, extra: &[(&str, &str)]) -> Context {
        self.context_in(&self.app(), options, extra)
    }

    pub(crate) fn context(&self) -> Context {
        self.context_with(ContextOptions::default(), &[])
    }

    pub(crate) fn yes(&self) -> Context {
        self.context_with(assume_yes(), &[])
    }

    pub(crate) async fn lock(&self) -> GuildDocument {
        guild_lock(&self.context(), GuildLockRequest::Lock)
            .await
            .expect("locked")
    }

    /// Locks the guild, then empties the data directory, so the store has none of the pins.
    pub(crate) async fn lock_unstored(&self) {
        self.lock().await;
        remove_tree(&self.data()).expect("empty the data directory");
    }

    /// Locks the guild and approves its pins in the fixture's store.
    pub(crate) async fn approved(&self) {
        self.lock().await;
        guild_trust(&self.yes(), GuildTrustRequest { names: Vec::new() })
            .await
            .expect("approved");
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.context().dirs().data_dir().to_owned()
    }

    /// Puts the fake harness at the managed `version`'s entry, answering `Done.`, so a run of
    /// what `sync` installed starts it.
    pub(crate) fn answer_from_managed(&self, version: &str) -> HarnessFixture {
        let dir = self.data().join("harnesses/claude-code").join(version);
        let entry = dir.join("claude");
        let mut permissions = fs::metadata(&dir).expect("the installation").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&dir, permissions).expect("make the installation writable");
        fs::remove_file(&entry).expect("remove the downloaded entry");
        HarnessFixture::install_managed(&dir, &Scenario::answer("Done."))
    }

    /// Makes the fake Claude Code play `scenario` from its next start.
    pub(crate) fn play(&self, scenario: &Scenario) {
        fs::write(
            self.claude()
                .path_dir()
                .join(format!("claude{SCENARIO_SUFFIX}")),
            serde_json::to_vec(scenario).expect("a scenario is JSON"),
        )
        .expect("write the scenario");
    }

    /// The message each start of the fake Claude Code was given, oldest first.
    pub(crate) fn prompts(&self) -> Vec<String> {
        self.claude()
            .invocations()
            .iter()
            .filter_map(|invocation| {
                invocation.stdin.iter().find_map(|line| {
                    let value: Value = serde_json::from_str(line).ok()?;
                    (value["type"] == "user")
                        .then(|| value["message"]["content"].as_str().map(str::to_owned))
                        .flatten()
                })
            })
            .collect()
    }

    /// The working directory of each start of the fake Claude Code that was given a message,
    /// oldest first.
    pub(crate) fn cwds(&self) -> Vec<PathBuf> {
        self.claude()
            .invocations()
            .into_iter()
            .filter(|invocation| !invocation.stdin.is_empty())
            .map(|invocation| invocation.cwd)
            .collect()
    }

    /// Where the quest's first run worked: the quest's workspace, which every run shares.
    pub(crate) fn workspace(&self) -> Option<PathBuf> {
        self.cwds().into_iter().next()
    }

    /// The sessions recorded in the data directory.
    pub(crate) fn sessions(&self) -> usize {
        fs::read_dir(self.data().join("sessions")).map_or(0, Iterator::count)
    }

    /// Opens the session store of this fixture's data directory.
    pub(crate) fn open_sessions(&self) -> Sessions {
        Sessions::open(self.context().dirs()).expect("open the sessions")
    }

    /// The directory of the quest `id` in this fixture's data directory.
    pub(crate) fn quest_dir(&self, id: QuestId) -> PathBuf {
        self.data().join("quests").join(id.to_string())
    }

    /// The quest's own directory among the generated workspaces.
    pub(crate) fn quest_workspace(&self, id: QuestId) -> PathBuf {
        self.data().join("workspaces").join(id.short())
    }

    /// The IDs of the sessions belonging to quest `id`.
    pub(crate) fn quest_sessions(&self, id: QuestId) -> Vec<String> {
        list_sessions(&self.context())
            .expect("list the sessions")
            .sessions
            .iter()
            .filter(|record| {
                record
                    .guild
                    .as_ref()
                    .and_then(|guild| guild.quest.as_ref())
                    .is_some_and(|quest| quest.id == id)
            })
            .map(|record| record.id.to_string())
            .collect()
    }

    /// Removes `sessions` with `session_rm`.
    pub(crate) async fn session_rm(
        &self,
        sessions: &[String],
        force: Force,
    ) -> Result<SessionRemoveDocument, OpError> {
        session_rm(
            &self.context(),
            RemoveSessionsRequest {
                sessions: sessions.to_vec(),
                force,
            },
        )
        .await
    }

    /// The local branches of the guild's repository.
    pub(crate) fn branches(&self) -> Vec<String> {
        GitFixture::open(&self.app())
            .git(&["for-each-ref", "--format=%(refname:short)", "refs/heads/"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The guild file's path, as the quest's labels record it.
    pub(crate) fn guild_file(&self) -> String {
        self.app()
            .join("pandra-guild.toml")
            .to_str()
            .expect("UTF-8")
            .to_owned()
    }

    /// The label of each session recorded in the data directory, with the label of each of its
    /// runs, oldest first.
    pub(crate) fn labels(&self) -> Vec<(Option<GuildLabel>, Vec<Option<RunGuildLabel>>)> {
        let sessions = self.open_sessions();
        sessions
            .list()
            .expect("listed")
            .into_iter()
            .map(|listed| {
                let Listed::Record(record) = listed else {
                    panic!("an invalid record: {listed:?}");
                };
                let runs = record
                    .runs
                    .iter()
                    .map(|run| {
                        sessions
                            .read_run(&run.run_id)
                            .expect("readable")
                            .expect("a run record")
                            .guild
                    })
                    .collect();
                (record.guild, runs)
            })
            .collect()
    }

    /// Whether a session, a workspace, or a run was created.
    pub(crate) fn nothing_created(&self) -> bool {
        ["sessions", "runs", "workspaces"]
            .iter()
            .all(|dir| !self.data().join(dir).exists())
    }

    pub(crate) fn approvals(&self) -> usize {
        fs::read_dir(self.data().join("approvals/sources")).map_or(0, Iterator::count)
    }

    pub(crate) fn stored(&self, artifact: &OciArtifact) -> bool {
        Store::read_only(self.context().dirs())
            .package(&artifact.digest())
            .expect("read the store")
            .is_some()
    }

    /// Puts `artifact` in the registry as `acme/<name>:1.0.0`, and returns its member's table.
    pub(crate) fn publish(&self, name: &str, artifact: &OciArtifact) -> String {
        self.registry
            .registry
            .put_package(&format!("acme/{name}"), Some("1.0.0"), artifact);
        member(name, &[("oci", &self.published(name))])
    }

    /// The reference of the member `name` [`publish`](Self::publish) put in the registry.
    fn published(&self, name: &str) -> String {
        format!("{}/acme/{name}:1.0.0", self.registry.host())
    }

    /// Writes a lockfile that pins each of `pins`, a member published with [`Self::publish`], as
    /// `guild lock` would without fetching them: a lock fetches under one budget too.
    pub(crate) fn lock_by_hand(&self, pins: &[(&str, &OciArtifact)]) {
        let mut entries = String::new();
        for (name, artifact) in pins {
            write!(
                entries,
                "\n[[member]]\nname = \"{name}\"\noci = \"{}\"\ndigest = \"{}\"\n",
                self.published(name),
                artifact.digest()
            )
            .expect("a string takes text");
        }
        fs::write(self.lockfile_path(), format!("version = 1\n{entries}"))
            .expect("write the lockfile");
    }
}
