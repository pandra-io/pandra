//! `pandra system prune` through the public operation: what each step removes and keeps, on a data
//! directory written the way the commands write it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::{Duration, SystemTime};

use pandra_fs::{Clock, LockDir, StoreLock};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, Confirmations, Context, ContextOptions, Interaction, PruneRequest, system_prune_in,
};
use pandra_package::{Digest, FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{
    HarnessKind, Identity, LocalName, PrunedCounts, RunId, SessionId, SessionState,
    SystemPruneDocument,
};
use pandra_state::testing::{self, session_record};
use pandra_state::{
    AgentRef, BindRequest, ConfigUse, Environments, Generation, NameChoice, NameOrigin,
    NoPackageUsers, RecordedFetch, RemoteRef, RunRecord, SessionRecord, SessionRun, Sessions,
    Store, environment_id,
};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::scripted_prompter::ScriptedPrompter;

mod asking;
mod harness_stop;
mod leftovers;
mod pins;
mod store_records;
mod unused;
mod vm;

/// When prune runs in these tests: 2026-11-12, so that entries can be a day older.
const NOW_SECS: u64 = 1_794_470_400;

/// A clock at [`NOW_SECS`].
#[derive(Debug)]
struct Now;

impl Clock for Now {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS)
    }
}

const NOW: &str = "2026-11-12T09:00:00Z";

/// A home with an empty data directory and a context that answers prune's question with yes.
struct Fixture {
    home: TempDir,
    /// Where the control sockets of a too long data directory path would be, instead of `/tmp`.
    fallback_root: TempDir,
    cx: Context,
    store: Store,
    locks: LockDir,
    sessions: Sessions,
}

impl Fixture {
    fn new() -> Self {
        Self::with(
            ContextOptions {
                confirmations: Confirmations::AssumeYes,
                ..ContextOptions::default()
            },
            None,
        )
    }

    /// A fixture whose context asks on a terminal, answered by `answers` in order.
    fn asking(answers: Vec<Answer>) -> (Self, Arc<ScriptedPrompter>) {
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));
        let fixture = Self::with(
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
            Some(Arc::clone(&prompter)),
        );
        (fixture, prompter)
    }

    fn with(options: ContextOptions, prompter: Option<Arc<ScriptedPrompter>>) -> Self {
        let home = TempDir::new();
        let cx = ContextBuilder::new(home.path())
            .var("HOME", home.path())
            .clock(Arc::new(Now))
            .options(options)
            .build()
            .expect("HOME is set");
        let cx = match prompter {
            Some(prompter) => cx.with_prompter(prompter),
            None => cx,
        };
        let store = Store::open(cx.dirs()).expect("open the store");
        let locks = store.lock_dir().expect("lock directory");
        let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
        Self {
            home,
            fallback_root: TempDir::new(),
            cx,
            store,
            locks,
            sessions,
        }
    }

    fn data(&self) -> &Path {
        self.cx.dirs().data_dir()
    }

    /// Takes the store-wide lock, which nothing else holds in a test's own data directory.
    fn lock(&self) -> StoreLock<'_> {
        let future = pin!(self.locks.store(|| panic!("nothing else holds the lock")));
        match future.poll(&mut TaskContext::from_waker(Waker::noop())) {
            Poll::Ready(lock) => lock.expect("lock"),
            Poll::Pending => panic!("the lock is free, so it is taken at once"),
        }
    }

    fn publish(&self, package: &Package) -> Digest {
        let staged = self.store.stage(package).expect("stage");
        *self
            .store
            .publish(&self.lock(), staged)
            .expect("publish")
            .digest()
    }

    fn bind(&self, name: &str, digest: Digest) {
        self.store
            .bind_name(
                &self.lock(),
                &BindRequest {
                    manifest_name: "reviewer".parse().expect("a name"),
                    name: NameChoice::Explicit(LocalName::try_new(name).expect("a name")),
                    digest,
                    origin: NameOrigin::Build {
                        project_dir: "/p".to_owned(),
                    },
                    config: ConfigUse::Unused,
                    now: NOW.parse().expect("a timestamp"),
                    builder: "pandra 0.1.0".to_owned(),
                },
                &NoPackageUsers,
            )
            .expect("bind");
    }

    fn fetch(&self, digest: Digest) {
        self.store
            .record_fetch(
                &self.lock(),
                &RecordedFetch {
                    name: Some(crate::common::stored_name(&self.store, &digest)),
                    holder: pandra_state::FetchHolder::Installed,
                    identity: Identity::Oci("ghcr.io/acme/x".to_owned()),
                    reference: RemoteRef::Tag("1.0".to_owned()),
                    digest,
                    commit: None,
                    now: NOW.parse().expect("a timestamp"),
                    registry_names: BTreeMap::new(),
                },
                &NoPackageUsers,
            )
            .expect("record");
    }

    /// An idle session of the package `digest`, in `generation` when given.
    fn session(&self, byte: u8, digest: Digest, generation: Option<&Generation>) {
        self.session_after(byte, digest, generation, None);
    }

    /// An idle session of the package `digest`, in `generation` when given, whose last run was
    /// `run`.
    fn session_after(
        &self,
        byte: u8,
        digest: Digest,
        generation: Option<&Generation>,
        run: Option<RunId>,
    ) -> SessionId {
        let id = SessionId::from_random_bytes([byte; 16]);
        let now = NOW.parse().expect("a timestamp");
        let session = session_record(self.data(), id);
        let record = SessionRecord {
            created_at: now,
            updated_at: now,
            state: SessionState::Creating,
            owner: Some(RunId::from_random_bytes([0xee; 16])),
            agent: AgentRef {
                package_digest: digest,
                ..session.agent
            },
            environment: generation.map(|generation| generation.environment.to_string()),
            generation: generation.map(|generation| generation.digest.to_string()),
            runs: run
                .map(|run_id| SessionRun {
                    run_id,
                    activated_at: now,
                })
                .into_iter()
                .collect(),
            ..session
        };
        let session_lock = self.sessions.lock_new_session(&id).expect("lock");
        self.sessions
            .create_session(&self.lock(), &session_lock, &record)
            .expect("create");
        id
    }

    /// A generation of a new agent environment for the package `byte` names.
    fn generation(&self, byte: u8) -> Generation {
        let id = environment_id(
            &Digest::sha256(&[byte]),
            HarnessKind::ClaudeCode,
            &BTreeMap::new(),
        );
        Environments::open(self.cx.dirs())
            .expect("open the environments")
            .ensure_generation(&id, &json!({}), &tree("CLAUDE.md", b"Review.\n"))
            .expect("a generation")
    }

    async fn prune(&self) -> PrunedCounts {
        self.prune_document().await.removed
    }

    async fn prune_document(&self) -> SystemPruneDocument {
        system_prune_in(&self.cx, PruneRequest::default(), self.fallback_root.path())
            .await
            .expect("pruned")
    }
}

fn tree(path: &str, contents: &[u8]) -> Tree {
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new(path).expect("path"),
        contents.to_vec(),
        FileMode::Regular,
    )
    .expect("insert");
    tree
}

/// A package with no name that only `description` tells from others.
fn package(description: &str) -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "description": description,
    }))
    .expect("manifest");
    Package::from_tree(tree("agent.json", &manifest)).expect("package")
}

fn package_dir(data: &Path, digest: &Digest) -> PathBuf {
    data.join("store/packages/sha256").join(digest.hex())
}

/// Sets the modification time of the entry at `path` to `age` before prune's clock.
fn age(path: &Path, age: Duration) {
    let time = Now.now() - age;
    fs::File::open(path)
        .expect("open the entry")
        .set_modified(time)
        .expect("set the modification time");
}

/// Makes a directory holding a file, or a file, at `path`, `age` old.
fn plant(path: &Path, entry: Entry, entry_age: Duration) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
    match entry {
        Entry::Dir => {
            fs::create_dir(path).expect("create the directory");
            fs::write(path.join("file"), b"content").expect("write a file");
        }
        Entry::File => fs::write(path, b"content").expect("write the file"),
    }
    age(path, entry_age);
}

/// A run record of the run `id` whose owner listens, or listened, on `socket`.
fn run_record(id: RunId, socket: &Path) -> RunRecord {
    RunRecord {
        started_at: NOW.parse().expect("a timestamp"),
        socket: Some(socket.to_str().expect("UTF-8").to_owned()),
        ..testing::run_record(id)
    }
}

/// What a test plants: a directory holding a file, or a file.
#[derive(Debug, Clone, Copy)]
enum Entry {
    Dir,
    File,
}
