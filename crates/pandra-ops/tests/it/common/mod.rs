//! The fake servers and project of the tests of `lock`, `add`, `remove`, and builds with
//! external sources.

/// The sentence a preload text opens with, a blank line before its first block, as the
/// specification of preloaded skills writes it.
pub(crate) const PRELOAD_NOTE: &str = "The skills below are preloaded: each block holds the whole \
     SKILL.md of an installed skill, so the skill is already loaded. Do not load it again or read \
     its SKILL.md.";

pub(crate) mod bundle;
pub(crate) mod config;
pub(crate) mod guild;
pub(crate) mod quests;
pub(crate) mod runs;
pub(crate) mod sessions;
pub(crate) mod vm;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};

use pandra_fs::{Dirs, EnvVars, NetworkMode};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, EventSink, LoadRequest, LockRequest,
    LockRequestMode, LockfileMode, OpError, OperationLimits, TrustRequest, agent_load, agent_trust,
    build, lock,
};
use pandra_package::{FileMode, Package, PackagePath, Tree, to_canonical_vec, write_package_file};
use pandra_project::LockMode;
use pandra_protocol::testing::{quest_label, run_guild_label};
use pandra_protocol::{Event, IssueCode, LockDocument};
use pandra_test_support::{
    FakeRegistry, GitFixture, HttpResponse, PlainServer, RegistryScenario, ScenarioEntry, TempDir,
    TlsServer, UploadPack,
};

/// The settle of a run's wait for background work in tests, instead of 2 seconds: the fake
/// harness writes a turn that follows another at once. The settle's length is the driver's
/// deadline rows' to check.
pub(crate) const SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Puts a `git` into `bin` that appends its arguments, a line for each run, to the returned log
/// beside `bin`, then runs the `git` of the test's own `PATH`.
pub(crate) fn logging_git(bin: &Path) -> PathBuf {
    let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let real = pandra_fs::find_program("git", &path).expect("git on PATH");
    let log = bin.parent().expect("a parent").join("git.log");
    let script = bin.join("git");
    fs::create_dir_all(bin).expect("create bin");
    // A fixture may have linked the real one there.
    if fs::symlink_metadata(&script).is_ok() {
        fs::remove_file(&script).expect("remove the git there");
    }
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real.display()
        ),
    )
    .expect("write the logging git");
    fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make it executable");
    log
}

/// How many runs of `git` the log at `log` holds whose arguments contain `part`.
pub(crate) fn git_runs(log: &Path, part: &str) -> usize {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(part))
        .count()
}

/// The subjects of the `building` progress events `events` recorded, in order.
pub(crate) fn built_subjects(events: &Recorder) -> Vec<String> {
    events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Progress {
                phase: pandra_protocol::Phase::Building,
                subject,
            } => subject,
            _ => None,
        })
        .collect()
}

/// Records every event an operation emits.
#[derive(Debug, Default)]
pub(crate) struct Recorder(pub(crate) Mutex<Vec<Event>>);

impl Recorder {
    /// Every event so far, in order.
    pub(crate) fn events(&self) -> Vec<Event> {
        self.0.lock().expect("not poisoned").clone()
    }
}

impl EventSink for Recorder {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

/// Runs a future that never waits: nothing else holds a lock in a test's own data directory, and
/// an operation waits only once it uses the network.
pub(crate) fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut TaskContext::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the operation waited"),
    }
}

/// `program` with exactly `env` as its environment, such as the environment of the context an
/// operation ran in, so a step a test runs sees what the operation saw.
#[expect(
    clippy::disallowed_methods,
    reason = "the one place in the binary that clears a command's environment"
)]
pub(crate) fn command_with_env(program: impl AsRef<OsStr>, env: &EnvVars) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(env.iter());
    command
}

pub(crate) const SKILL_V1: &str =
    "---\nname: tdd\ndescription: Test first.\nallowed-tools: Read, Grep\n---\nV1\n";
pub(crate) const SKILL_V2: &str =
    "---\nname: tdd\ndescription: Test first.\nallowed-tools: Read, Grep, Bash(curl:*)\n---\nV2\n";

/// Writes at `path` the package file of a package whose manifest is `manifest` and whose files
/// are `files` besides `agent.json`, such as one with namespaces, which no project builds yet.
/// Writes `files` (relative path and contents) below `dir`, creating their directories.
pub(crate) fn write(dir: &Path, files: &[(&str, &[u8])]) {
    for (path, contents) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
        fs::write(path, contents).expect("write the file");
    }
}

pub(crate) fn write_package(path: &Path, manifest: &serde_json::Value, files: &[(&str, &str)]) {
    let mut tree = Tree::new();
    let manifest = to_canonical_vec(manifest).expect("manifest");
    let files = files
        .iter()
        .map(|&(path, contents)| (path, contents.as_bytes().to_vec()));
    for (path, contents) in std::iter::once(("agent.json", manifest)).chain(files) {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    let package = Package::from_tree(tree).expect("package");
    fs::write(
        path,
        write_package_file(&package.to_oci(), None).expect("package file"),
    )
    .expect("write the package file");
}

/// Loads the package file `file` under the local name `name` and approves it.
pub(crate) async fn load_trusted(cx: &Context, file: &Path, name: &str) {
    agent_load(
        cx,
        LoadRequest {
            file: file.to_owned(),
            name: Some(name.parse().expect("a local name")),
        },
    )
    .await
    .expect("load");
    agent_trust(
        cx,
        TrustRequest {
            reference: name.to_owned(),
        },
    )
    .await
    .expect("trust");
}

/// A Git repository `skills` with `skills/tdd` and a tag `v1`, and HTTPS files under `/files/`,
/// served over TLS, beside a project directory and a home directory.
pub(crate) struct Fixture {
    pub(crate) root: TempDir,
    pub(crate) repo: GitFixture,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    pub(crate) server: TlsServer,
    /// What the fake MCP Registry serves, changeable between requests.
    pub(crate) scenario: Arc<Mutex<RegistryScenario>>,
    /// The fake MCP Registry, on loopback HTTP.
    pub(crate) registry: PlainServer,
    /// The limits of every context the fixture builds.
    limits: OperationLimits,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = TempDir::new();
        let repo = GitFixture::init(&root.path().join("remote/skills"));
        repo.write("skills/tdd/SKILL.md", SKILL_V1.as_bytes());
        repo.commit_all("v1");
        repo.git(&["tag", "v1"]);
        for dir in ["project", "home"] {
            fs::create_dir(root.path().join(dir)).expect("create directory");
        }
        fs::write(root.path().join("gitconfig"), "").expect("global Git configuration");
        let files: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
        let handler_files = Arc::clone(&files);
        let git = UploadPack::new(&root.path().join("remote")).smart_http();
        let server = TlsServer::start(move |request| {
            if let Some(name) = request.path.strip_prefix("/files/") {
                return match handler_files.lock().expect("not poisoned").get(name) {
                    Some(bytes) => HttpResponse::new(200).body(bytes.clone()),
                    None => HttpResponse::new(404),
                };
            }
            git(request)
        });
        let scenario: Arc<Mutex<RegistryScenario>> = Arc::default();
        let shared_scenario = Arc::clone(&scenario);
        let registry = PlainServer::start(move |request| {
            let scenario = shared_scenario.lock().expect("not poisoned").clone();
            FakeRegistry::new(scenario).handler()(request)
        });
        Self {
            root,
            repo,
            files,
            server,
            scenario,
            registry,
            limits: OperationLimits::default(),
        }
    }

    /// The fixture whose contexts have `limits`.
    pub(crate) fn with_limits(self, limits: OperationLimits) -> Self {
        Self { limits, ..self }
    }

    /// Makes the fake registry serve `entries`.
    pub(crate) fn serve_registry(&self, entries: Vec<ScenarioEntry>) {
        self.scenario.lock().expect("not poisoned").entries = entries;
    }

    /// The fake registry's base URL.
    pub(crate) fn registry_url(&self) -> String {
        self.registry.url("")
    }

    /// A `[mcp-servers.<table>]` MCP Registry reference to `name` in the fake registry, with
    /// `extra` lines.
    pub(crate) fn registry_server(&self, table: &str, name: &str, extra: &str) -> String {
        format!(
            "\n[mcp-servers.{table}]\nregistry = \"{name}\"\nregistry-url = \"{}\"\n{extra}\n",
            self.registry_url()
        )
    }

    pub(crate) fn project(&self) -> PathBuf {
        self.root.path().join("project")
    }

    pub(crate) fn git_url(&self) -> String {
        self.server.url("/skills")
    }

    pub(crate) fn file_url(&self, name: &str) -> String {
        self.server.url(&format!("/files/{name}"))
    }

    pub(crate) fn serve(&self, name: &str, bytes: &[u8]) {
        self.files
            .lock()
            .expect("not poisoned")
            .insert(name.to_owned(), bytes.to_vec());
    }

    pub(crate) fn define(&self, tables: &str) {
        fs::write(
            self.project().join("pandra.toml"),
            format!("name = \"agent\"\n{tables}"),
        )
        .expect("write pandra.toml");
    }

    pub(crate) fn tdd_skill(&self, git_ref: &str) -> String {
        format!(
            "\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\n{git_ref}\n",
            self.git_url()
        )
    }

    pub(crate) fn lockfile(&self) -> String {
        fs::read_to_string(self.project().join("pandra.lock")).expect("read pandra.lock")
    }

    pub(crate) fn env(&self) -> Vec<(&'static str, OsString)> {
        vec![
            ("HOME", self.root.path().join("home").into_os_string()),
            ("PATH", std::env::var_os("PATH").expect("PATH")),
            // No repository above the temporary directory counts, whatever the machine has.
            (
                "GIT_CEILING_DIRECTORIES",
                self.root.path().as_os_str().to_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            (
                "GIT_CONFIG_GLOBAL",
                self.root.path().join("gitconfig").into_os_string(),
            ),
            ("GIT_SSL_CAINFO", self.server.ca_file().into_os_string()),
            ("SSL_CERT_FILE", self.server.ca_file().into_os_string()),
        ]
    }

    pub(crate) fn context(&self, network: NetworkMode) -> Context {
        self.context_with(network, self.env())
    }

    pub(crate) fn context_with(
        &self,
        network: NetworkMode,
        env: Vec<(&'static str, OsString)>,
    ) -> Context {
        self.context_at_with(network, env, self.project())
    }

    /// A context whose default MCP Registry is the fake one, as a table that names no registry
    /// reaches it.
    pub(crate) fn default_registry_context(&self, network: NetworkMode) -> Context {
        self.registry_context(network, self.registry_url())
    }

    /// A context whose default MCP Registry is at `base`.
    pub(crate) fn registry_context(&self, network: NetworkMode, base: String) -> Context {
        ContextBuilder::new(self.project())
            .vars(self.env())
            .options(ContextOptions {
                network,
                mcp_registry_base: Some(base),
                limits: self.limits,
                ..ContextOptions::default()
            })
            .build()
            .expect("a context")
    }

    /// A context whose current directory is `dir`.
    pub(crate) fn context_at(&self, network: NetworkMode, dir: PathBuf) -> Context {
        self.context_at_with(network, self.env(), dir)
    }

    /// A context with the environment `env` whose current directory is `dir`.
    pub(crate) fn context_at_with(
        &self,
        network: NetworkMode,
        env: Vec<(&'static str, OsString)>,
        dir: PathBuf,
    ) -> Context {
        ContextBuilder::new(dir)
            .vars(env)
            .options(ContextOptions {
                network,
                limits: self.limits,
                ..ContextOptions::default()
            })
            .build()
            .expect("a context")
    }

    /// How many sources the store holds.
    pub(crate) fn kept_sources(&self) -> usize {
        fs::read_dir(self.dirs().data_dir().join("sources/sha256")).map_or(0, Iterator::count)
    }

    pub(crate) fn dirs(&self) -> Dirs {
        Dirs::from_env(&EnvVars::from_vars([(
            "HOME".into(),
            self.root.path().join("home").into_os_string(),
        )]))
        .expect("directories")
    }

    pub(crate) async fn lock(&self, mode: LockMode) -> Result<LockDocument, OpError> {
        self.lock_in(
            &self.context(NetworkMode::Online),
            LockRequestMode::Run(mode),
        )
        .await
    }

    pub(crate) async fn lock_in(
        &self,
        cx: &Context,
        mode: LockRequestMode,
    ) -> Result<LockDocument, OpError> {
        lock(cx, LockRequest { mode }).await
    }

    pub(crate) async fn build_in(
        &self,
        cx: &Context,
        lockfile: LockfileMode,
    ) -> Result<String, OpError> {
        self.build_of(cx, None, lockfile).await
    }

    /// Builds the project as `pandra build project` from the fixture's root, with `cx` there.
    pub(crate) async fn build_path_in(
        &self,
        cx: &Context,
        lockfile: LockfileMode,
    ) -> Result<String, OpError> {
        self.build_of(cx, Some("project"), lockfile).await
    }

    async fn build_of(
        &self,
        cx: &Context,
        project: Option<&str>,
        lockfile: LockfileMode,
    ) -> Result<String, OpError> {
        let output = self.root.path().join("agent.pandra");
        let document = build(
            cx,
            BuildRequest {
                project: project.map(PathBuf::from),
                output: BuildOutput::File(output),
                lockfile,
            },
        )
        .await?;
        Ok(document.package.package_digest.to_string())
    }
}

/// The command and the description of `error`'s first step.
pub(crate) fn first_step(error: &OpError) -> (String, String) {
    let step = error
        .to_error_object()
        .remediation
        .into_iter()
        .next()
        .expect("a step");
    (step.command.unwrap_or_default(), step.description)
}

/// `description` as a step of the fixture's project gives it from another directory.
pub(crate) fn run_in_project(fixture: &Fixture, description: &str) -> String {
    let project = fs::canonicalize(fixture.project()).expect("the canonical project");
    format!("{description}, run in {}", project.display())
}

/// A registry entry of `io.github.acme/notes` at `version` with `status`, whose methods are the
/// npm package `@acme/notes` or, with `remotes`, those remote URLs.
pub(crate) fn notes_entry(version: &str, status: &'static str, remotes: &[&str]) -> ScenarioEntry {
    let mut server = serde_json::json!({
        "name": "io.github.acme/notes",
        "version": version,
    });
    if remotes.is_empty() {
        server["packages"] = serde_json::json!([{
            "registryType": "npm",
            "identifier": "@acme/notes",
            "version": version,
            "transport": {"type": "stdio"}
        }]);
    } else {
        server["remotes"] = remotes
            .iter()
            .map(|url| serde_json::json!({"type": "streamable-http", "url": url}))
            .collect();
    }
    ScenarioEntry {
        name: "io.github.acme/notes".to_owned(),
        version: version.to_owned(),
        status,
        is_latest: false,
        server,
    }
}

/// The command and `needs_user` of each remediation step of `object`.
pub(crate) fn steps(object: &pandra_protocol::ErrorObject) -> Vec<(Option<String>, bool)> {
    object
        .remediation
        .iter()
        .map(|step| (step.command.clone(), step.needs_user))
        .collect()
}

/// The label of a run of the guild member `coder` on the `implement` step of a quest.
pub(crate) fn guild_label() -> pandra_protocol::RunGuildLabel {
    let id = "7d3e01a2b3c4d5e6f708192a3b4c5d6e"
        .parse()
        .expect("a quest ID");
    pandra_protocol::RunGuildLabel {
        quest: Some(pandra_protocol::RunQuestLabel {
            quest: quest_label("change", id, "implement"),
            turn: 2,
        }),
        ..run_guild_label("/home/me/app/pandra-guild.toml", "coder")
    }
}

/// Makes the stored package `digest` one the current format refuses, as an earlier Pandra could
/// leave it: its directory made writable, with `initial-prompt.md` written into it.
pub(crate) fn make_unreadable(cx: &Context, digest: &pandra_package::Digest) {
    let dir = stored_package_dir(cx, digest);
    make_writable(&dir);
    fs::write(dir.join("initial-prompt.md"), "Say hi.\n").expect("write initial-prompt.md");
}

/// The directory the store keeps the package `digest` in.
pub(crate) fn stored_package_dir(cx: &Context, digest: &pandra_package::Digest) -> PathBuf {
    cx.dirs()
        .data_dir()
        .join("store/packages/sha256")
        .join(digest.hex())
}

/// Makes `dir`, which the store keeps read-only, writable by its owner.
pub(crate) fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("make the package writable");
}

/// Stores `package` and records it under `identity` and `reference`, with `commit` for a Git
/// identity, under the store lock, as a fetch does.
pub(crate) fn plant_fetched(
    cx: &Context,
    package: &Package,
    identity: &pandra_protocol::Identity,
    reference: pandra_state::RemoteRef,
    commit: Option<String>,
) -> pandra_package::Digest {
    let store = pandra_state::Store::open(cx.dirs()).expect("open the store");
    let digest = {
        let locks = store.lock_dir().expect("the lock directory");
        let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
        let staged = store.stage(package).expect("stage");
        *store.publish(&lock, staged).expect("publish").digest()
    };
    record_fetched(cx, identity, reference, digest, commit);
    digest
}

/// Records the stored package `digest` under `identity` and `reference`, with `commit` for a Git
/// identity, under the store lock, as a fetch does.
pub(crate) fn record_fetched(
    cx: &Context,
    identity: &pandra_protocol::Identity,
    reference: pandra_state::RemoteRef,
    digest: pandra_package::Digest,
    commit: Option<String>,
) {
    record_held(
        cx,
        (identity, reference),
        digest,
        commit,
        pandra_state::FetchHolder::Installed,
    );
}

/// As [`record_fetched`], held by `holder`, such as a lockfile's pin.
pub(crate) fn record_held(
    cx: &Context,
    (identity, reference): (&pandra_protocol::Identity, pandra_state::RemoteRef),
    digest: pandra_package::Digest,
    commit: Option<String>,
    holder: pandra_state::FetchHolder,
) {
    let store = pandra_state::Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let fetch = pandra_state::RecordedFetch {
        name: Some(stored_name(&store, &digest)),
        holder,
        identity: identity.clone(),
        reference,
        digest,
        commit,
        now: pandra_protocol::Timestamp::from_system_time(std::time::SystemTime::now()),
        registry_names: std::collections::BTreeMap::new(),
    };
    store
        .record_fetch(&lock, &fetch, &pandra_state::NoPackageUsers)
        .expect("record the fetch");
}

/// The manifest `name` of the stored package `digest`, which a recorded fetch keeps.
pub(crate) fn stored_name(
    store: &pandra_state::Store,
    digest: &pandra_package::Digest,
) -> pandra_package::AgentName {
    // A package a test made unreadable on purpose keeps a name of its own.
    store
        .package(digest)
        .expect("look the package up")
        .and_then(|package| package.read().ok())
        .map_or_else(
            || "unreadable".parse().expect("a name"),
            |package| package.manifest().name.clone(),
        )
}

/// Records an ended session that uses `digest` under `identity`, as a run leaves it.
pub(crate) fn record_session(
    cx: &Context,
    identity: &pandra_protocol::Identity,
    digest: pandra_package::Digest,
) {
    let id = pandra_protocol::SessionId::from_random_bytes([9; 16]);
    let sessions = pandra_state::Sessions::open(cx.dirs()).expect("open the sessions");
    let store = pandra_state::Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("lock directory");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let session_lock = sessions.lock_new_session(&id).expect("lock the session");
    let record = pandra_state::SessionRecord {
        agent: pandra_state::AgentRef {
            identity: identity.clone(),
            package_digest: digest,
            approval: pandra_state::PackageApproval::default(),
        },
        ..pandra_state::testing::session_record(sessions.data_dir(), id)
    };
    sessions
        .create_session(&lock, &session_lock, &record)
        .expect("create the session");
}

/// Overwrites every reference record of the store `cx` reads with text that is not JSON, so that
/// any command that reads the records fails to.
pub(crate) fn damage_reference_records(cx: &Context) {
    let references = cx.dirs().data_dir().join("store/references");
    let mut damaged = 0;
    for entry in fs::read_dir(&references).expect("the reference records") {
        fs::write(entry.expect("a record").path(), "not JSON").expect("damage the record");
        damaged += 1;
    }
    assert!(
        damaged > 0,
        "no record to damage under {}",
        references.display()
    );
}

/// Links two license files of the project `project`, `LICENSE` and `NOTICE`, to a file under
/// `outside`, which its build leaves out with a warning for each.
pub(crate) fn link_license_files(project: &Path, outside: &Path) {
    let text = outside.join("license.txt");
    fs::write(&text, "MIT\n").expect("write the license");
    for name in ["LICENSE", "NOTICE"] {
        std::os::unix::fs::symlink(&text, project.join(name)).expect("link a license file");
    }
}

/// The warnings among `events` before the first `session` event, each by its code and its
/// message up to its reason.
///
/// # Panics
///
/// When `events` hold no `session` event.
pub(crate) fn warnings_before_session(events: &[Event]) -> Vec<(IssueCode, String)> {
    let session = events
        .iter()
        .position(|event| matches!(event, Event::Session { .. }))
        .unwrap_or_else(|| panic!("a session event: {events:?}"));
    events[..session]
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => {
                let shown = issue.message.split(": ").next().unwrap_or_default();
                Some((issue.code, shown.to_owned()))
            }
            _ => None,
        })
        .collect()
}
