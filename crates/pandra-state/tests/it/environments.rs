//! Agent environments, their generations, and harness homes, over the data directory as a run
//! and a session removal use it.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, LockDir, StoreLock};
use pandra_package::{Digest, FileMode, PackagePath, Tree};
use pandra_protocol::{HarnessKind, RunId, SessionId, SessionState};
use pandra_state::testing::session_record;
use pandra_state::{
    EnvironmentId, Environments, Generation, HomeItem, HomeSync, Listed, SessionRecord, Sessions,
    environment_id, generated_entries, home_dir,
};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

use crate::common::fresh_dirs;
use crate::store_lock;

/// The contents of the generated settings file.
const SETTINGS: &[u8] = br#"{"autoMemoryEnabled":false}"#;

/// Environments and session records in a fresh home directory.
struct Fixture {
    home: TempDir,
    dirs: Dirs,
    locks: LockDir,
    sessions: Sessions,
    environments: Environments,
}

impl Fixture {
    fn new() -> Self {
        let (home, dirs) = fresh_dirs();
        let sessions = Sessions::open(&dirs).expect("open the sessions");
        let environments = Environments::open(&dirs).expect("open the environments");
        let locks = LockDir::open(&dirs.data_dir().join("locks")).expect("lock directory");
        Self {
            home,
            dirs,
            locks,
            sessions,
            environments,
        }
    }

    /// Takes the store-wide lock, which nothing else holds in a test's own data directory.
    fn lock(&self) -> StoreLock<'_> {
        store_lock(&self.locks)
    }

    /// Prepares the generation of `tree` in the environment `id`.
    fn generation(&self, id: &EnvironmentId, tree: &Tree) -> Generation {
        self.environments
            .ensure_generation(id, &json!({"for": "people debugging"}), tree)
            .expect("ensure the generation")
    }

    /// Creates a session whose record names `generation`, as a run does.
    fn create_session(&self, lock: &StoreLock<'_>, id: SessionId, generation: &Generation) {
        let record = SessionRecord {
            state: SessionState::Creating,
            owner: Some(RunId::from_random_bytes([0xee; 16])),
            environment: Some(generation.environment.to_string()),
            generation: Some(generation.digest.to_string()),
            ..session_record(self.dirs.data_dir(), id)
        };
        let session_lock = self
            .sessions
            .lock_new_session(&id)
            .expect("lock the session");
        self.sessions
            .create_session(lock, &session_lock, &record)
            .expect("create the session");
    }

    /// Syncs the home of `session` with `items` under its home lock.
    fn sync(&self, session: &SessionId, generation: &Generation, items: &[HomeItem]) -> HomeSync {
        let lock = self
            .sessions
            .try_lock_home(session)
            .expect("lock the home")
            .expect("nothing else holds it");
        self.environments
            .sync_home(&lock, session, generation, items)
            .expect("sync the home")
    }

    /// The directory of the environment `id`.
    fn environment_dir(&self, id: &EnvironmentId) -> PathBuf {
        self.dirs
            .data_dir()
            .join("environments")
            .join("agents")
            .join(id.as_str())
    }

    fn tmp(&self) -> PathBuf {
        self.dirs.data_dir().join("tmp")
    }
}

/// Changes a harness home (the first path) as an agent could, with a directory outside it (the
/// second path) to point links at.
type Plant = fn(&Path, &Path);

/// Puts something in the place of a session record (the path) that cannot be read as one.
type PlantRecord = fn(&Path);

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

/// The environment of a package that only `byte` tells from others.
fn environment(byte: u8) -> EnvironmentId {
    environment_id(
        &Digest::sha256(&[byte]),
        HarnessKind::ClaudeCode,
        &BTreeMap::new(),
    )
}

fn tree(files: &[(&str, &[u8])]) -> Tree {
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents.to_vec(),
            FileMode::Regular,
        )
        .expect("insert");
    }
    tree
}

/// A generation with the skills `names`.
fn skills_tree(names: &[&str]) -> Tree {
    let paths: Vec<String> = names
        .iter()
        .map(|name| format!("skills/{name}/SKILL.md"))
        .collect();
    let files: Vec<(&str, &[u8])> = paths
        .iter()
        .map(|path| (path.as_str(), b"---\nname: x\n---\n".as_slice()))
        .collect();
    tree(&files)
}

/// The home entries an adapter generates for `generation`: the settings file and a link to each
/// of the skills `names`.
fn items(generation: &Generation, names: &[&str]) -> Vec<HomeItem> {
    let settings = HomeItem::File {
        path: "settings.json".to_owned(),
        contents: SETTINGS.to_vec(),
        mode: 0o644,
    };
    let links = names.iter().map(|name| HomeItem::Link {
        path: format!("skills/{name}"),
        target: generation.dir.join("skills").join(name),
    });
    std::iter::once(settings).chain(links).collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o7777
}

/// Every file under `dir` with its contents, links and directories included by their kind, so
/// that two snapshots are equal only when nothing changed.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            let contents = if metadata.is_dir() {
                pending.push(path.clone());
                b"directory".to_vec()
            } else if metadata.is_symlink() {
                let target = fs::read_link(&path).expect("read_link");
                target.into_os_string().into_encoded_bytes()
            } else {
                fs::read(&path).expect("read")
            };
            entries.insert(path, contents);
        }
    }
    entries
}

#[test]
fn identity_is_canonical_json() {
    let package = Digest::sha256(b"package");
    // (settings, the canonical identity they give)
    let rows: [(Value, String); 2] = [
        (
            json!({}),
            format!(
                r#"{{"harness":"claude-code","package":"{package}","settings":{{}},"version":1}}"#
            ),
        ),
        (
            json!({"z": 1, "a": [true]}),
            format!(
                r#"{{"harness":"claude-code","package":"{package}","settings":{{"a":[true],"z":1}},"version":1}}"#
            ),
        ),
    ];
    for (settings, canonical) in rows {
        let settings: BTreeMap<String, Value> =
            serde_json::from_value(settings).expect("a settings map");
        let id = environment_id(&package, HarnessKind::ClaudeCode, &settings);
        assert_eq!(
            id.as_str(),
            Digest::sha256(canonical.as_bytes()).hex(),
            "{canonical}"
        );
    }
}

#[test]
fn collection_keeps_named_generations() {
    let fixture = Fixture::new();
    let (named, unnamed) = (environment(1), environment(2));
    let kept = fixture.generation(&named, &tree(&[("a.md", b"one")]));
    let stale = fixture.generation(&named, &tree(&[("a.md", b"two")]));
    let other = fixture.generation(&unnamed, &tree(&[("a.md", b"one")]));
    // Generations are read-only, which a move to another parent must cope with.
    assert_eq!(mode(&stale.dir), 0o555);

    let lock = fixture.lock();
    fixture.create_session(&lock, session_id(1), &kept);
    let taken = fixture
        .environments
        .take_unused(&lock, &fixture.sessions)
        .expect("collect");
    assert_eq!((taken.environments.len(), taken.generations.len()), (1, 1));
    assert!(kept.dir.is_dir());
    assert!(!stale.dir.exists());
    assert!(!other.dir.exists());
    assert!(fs::symlink_metadata(fixture.environment_dir(&unnamed)).is_err());
    drop(lock);

    for pending in taken.environments.into_iter().chain(taken.generations) {
        pending.finish().expect("delete");
    }
    assert_eq!(names(&fixture.tmp()), Vec::<String>::new());
}

#[test]
fn an_unreadable_record_stops_collection() {
    // (row, what takes the place of a record nobody can read, which could name the generation)
    let rows: [(&str, PlantRecord); 2] = [
        ("invalid JSON", |record| {
            fs::write(record, "{").expect("plant");
        }),
        ("a dangling link", |record| {
            symlink(record.with_file_name("missing.json"), record).expect("plant");
        }),
    ];
    for (row, plant) in rows {
        let fixture = Fixture::new();
        let generation = fixture.generation(&environment(1), &tree(&[("a.md", b"one")]));
        let dir = fixture
            .dirs
            .data_dir()
            .join("sessions")
            .join(session_id(1).to_string());
        fs::create_dir(&dir).expect("mkdir");
        plant(&dir.join("session.json"));

        let listed = fixture.sessions.list().expect(row);
        assert!(
            matches!(listed.as_slice(), [Listed::Invalid { .. }]),
            "{row}: {listed:?}"
        );
        let lock = fixture.lock();
        let taken = fixture
            .environments
            .take_unused(&lock, &fixture.sessions)
            .expect(row);
        assert!(
            taken.environments.is_empty() && taken.generations.is_empty(),
            "{row}"
        );
        assert!(generation.dir.is_dir(), "{row}");
    }
}

#[test]
fn home_is_created_and_verified() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    let items = items(&generation, &["review"]);

    assert_eq!(
        fixture.sync(&session, &generation, &items),
        HomeSync {
            created: true,
            rewritten: vec!["settings.json".to_owned(), "skills/review".to_owned()],
        }
    );
    let home = fixture.environments.home_dir(&session);
    assert_eq!(home, home_dir(fixture.dirs.data_dir(), &session));
    assert_eq!(mode(&home), 0o700);
    assert_eq!(
        fs::read(home.join("settings.json")).expect("read"),
        SETTINGS
    );
    assert_eq!(mode(&home.join("settings.json")), 0o644);
    assert_eq!(
        fs::read_link(home.join("skills").join("review")).expect("a link"),
        generation.dir.join("skills").join("review")
    );

    assert_eq!(
        fixture.sync(&session, &generation, &items),
        HomeSync {
            created: false,
            rewritten: Vec::new(),
        }
    );

    // A generated file can be incomplete even when the durable home marker matches.
    let settings = home.join("settings.json");
    fs::write(&settings, b"{").expect("truncate the generated file");
    assert_eq!(
        fixture.sync(&session, &generation, &items).rewritten,
        ["settings.json"]
    );
    assert_eq!(fs::read(&settings).expect("read repaired file"), SETTINGS);
}

#[test]
fn planted_entries_are_replaced() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let items = items(&generation, &["review"]);
    // Stands in for a file such as /etc/passwd, and for a directory elsewhere.
    let outside = fixture.home.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    fs::write(outside.join("passwd"), "root:x:0:0").expect("write");

    // (row, what the agent plants in the home, the entry rewritten)
    let rows: [(&str, Plant, &str); 3] = [
        (
            "settings.json is a link to a file",
            |home, outside| {
                fs::remove_file(home.join("settings.json")).expect("remove");
                symlink(outside.join("passwd"), home.join("settings.json")).expect("plant");
            },
            "settings.json",
        ),
        (
            "skills is a link to a directory",
            |home, outside| {
                fs::remove_file(home.join("skills").join("review")).expect("remove");
                fs::remove_dir(home.join("skills")).expect("remove");
                symlink(outside, home.join("skills")).expect("plant");
            },
            "skills/review",
        ),
        (
            "a skill links elsewhere",
            |home, outside| {
                fs::remove_file(home.join("skills").join("review")).expect("remove");
                symlink(outside, home.join("skills").join("review")).expect("plant");
            },
            "skills/review",
        ),
    ];
    for (index, (row, plant, rewritten)) in rows.into_iter().enumerate() {
        let session = session_id(1 + u8::try_from(index).expect("small"));
        fixture.sync(&session, &generation, &items);
        let home = fixture.environments.home_dir(&session);
        plant(&home, &outside);

        assert_eq!(
            fixture.sync(&session, &generation, &items).rewritten,
            [rewritten],
            "{row}"
        );
        let settings = home.join("settings.json");
        assert!(
            fs::symlink_metadata(&settings).expect(row).is_file(),
            "{row}"
        );
        assert_eq!(fs::read(&settings).expect(row), SETTINGS, "{row}");
        assert!(
            fs::symlink_metadata(home.join("skills"))
                .expect(row)
                .is_dir(),
            "{row}"
        );
        assert_eq!(
            fs::read_link(home.join("skills").join("review")).expect(row),
            generation.dir.join("skills").join("review"),
            "{row}"
        );
        assert_eq!(names(&outside), ["passwd"], "{row}");
        assert_eq!(
            fs::read(outside.join("passwd")).expect(row),
            b"root:x:0:0",
            "{row}"
        );
    }
}

#[test]
fn harness_state_is_untouched() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    let items = items(&generation, &["review"]);
    fixture.sync(&session, &generation, &items);
    let home = fixture.environments.home_dir(&session);
    // What the harness writes during a run, beside a setting it changed.
    fs::write(home.join(".claude.json"), r#"{"numStartups":3}"#).expect("write");
    fs::create_dir_all(home.join("projects").join("pandra")).expect("mkdir");
    fs::write(
        home.join("projects")
            .join("pandra")
            .join("conversation.jsonl"),
        "{}\n",
    )
    .expect("write");
    fs::write(home.join("settings.json"), "{}").expect("change a setting");
    let state = |snapshot: BTreeMap<PathBuf, Vec<u8>>| {
        snapshot
            .into_iter()
            .filter(|(path, _)| {
                path.starts_with(home.join(".claude.json"))
                    || path.starts_with(home.join("projects"))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = state(snapshot(&home));

    assert_eq!(
        fixture.sync(&session, &generation, &items).rewritten,
        ["settings.json"]
    );
    assert_eq!(state(snapshot(&home)), before);
    assert_eq!(before.len(), 4, "{before:?}");
}

#[test]
fn stale_generated_entries_go() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["kept", "dropped"]));
    let session = session_id(1);
    fixture.sync(
        &session,
        &generation,
        &items(&generation, &["kept", "dropped"]),
    );
    let home = fixture.environments.home_dir(&session);
    // Files Pandra never generated, one of them beside the generated links.
    fs::write(home.join("notes.txt"), "mine").expect("write");
    fs::create_dir(home.join("skills").join("own")).expect("mkdir");

    fixture.sync(&session, &generation, &items(&generation, &["kept"]));
    assert!(fs::symlink_metadata(home.join("skills").join("dropped")).is_err());
    assert_eq!(names(&home.join("skills")), ["kept", "own"]);
    assert_eq!(fs::read(home.join("notes.txt")).expect("read"), b"mine");
}

#[test]
fn listed_entries_outside_the_home_stay() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    let items = items(&generation, &["review"]);
    fixture.sync(&session, &generation, &items);
    let home = fixture.environments.home_dir(&session);
    let outside = fixture.home.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    fs::write(outside.join("victim"), "keep").expect("write");
    symlink(&outside, home.join("link")).expect("link");
    let depth = home
        .strip_prefix(fixture.home.path())
        .expect("the home is in the test's directory")
        .components()
        .count();
    let upwards = format!("{}outside/victim", "../".repeat(depth));
    assert_eq!(
        fs::read(home.join(&upwards)).expect("the path leads out"),
        b"keep"
    );
    // The agent edits the list of generated entries to name files outside the home.
    let entry = json!({"file": {"digest": Digest::sha256(b"keep").to_string()}});
    let marker = json!({
        "version": 1,
        "generation": generation.digest.to_string(),
        "entries": {"link/victim": entry, upwards: entry},
    });
    fs::write(
        home.join(".pandra-home.json"),
        serde_json::to_vec(&marker).expect("JSON"),
    )
    .expect("plant");

    fixture.sync(&session, &generation, &items);
    assert_eq!(fs::read(outside.join("victim")).expect("read"), b"keep");
}

/// The agent plants a FIFO, or a link to a list naming its own file, as the list of generated
/// entries: the sync neither blocks nor follows it, so the file stays.
#[test]
fn a_planted_list_of_generated_entries_lists_nothing() {
    for row in ["fifo", "link"] {
        let fixture = Fixture::new();
        let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
        let session = session_id(1);
        let items = items(&generation, &["review"]);
        fixture.sync(&session, &generation, &items);
        let home = fixture.environments.home_dir(&session);
        fs::write(home.join("notes.txt"), "mine").expect("write");
        let list = home.join(".pandra-home.json");
        fs::remove_file(&list).expect("remove the list");
        if row == "fifo" {
            let status = std::process::Command::new("mkfifo")
                .arg(&list)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo failed");
        } else {
            let entry = json!({"file": {"digest": Digest::sha256(b"mine").to_string()}});
            let marker = json!({
                "version": 1,
                "generation": generation.digest.to_string(),
                "entries": {"notes.txt": entry},
            });
            let outside = fixture.home.path().join("list.json");
            fs::write(&outside, serde_json::to_vec(&marker).expect("JSON")).expect("write");
            symlink(&outside, &list).expect("plant");
        }

        fixture.sync(&session, &generation, &items);
        assert_eq!(fs::read(home.join("notes.txt")).expect(row), b"mine");
    }
}

#[test]
fn homes_are_taken_with_their_lock_file() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    fixture.sync(&session, &generation, &items(&generation, &["review"]));
    let home = fixture.environments.home_dir(&session);
    let lock_file = fixture
        .dirs
        .data_dir()
        .join("locks")
        .join(format!("home-{session}.lock"));
    assert!(lock_file.exists());
    // The agent can make its home read-only.
    fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).expect("chmod");

    let pending = {
        let lock = fixture.lock();
        fixture
            .environments
            .take_home(&lock, &session)
            .expect("take")
            .expect("a home to take")
    };
    assert!(fs::symlink_metadata(&home).is_err());
    assert!(!lock_file.exists());
    pending.finish().expect("delete");
    assert_eq!(names(&fixture.tmp()), Vec::<String>::new());

    let lock = fixture.lock();
    assert!(
        fixture
            .environments
            .take_home(&lock, &session)
            .expect("take")
            .is_none()
    );
}

#[test]
fn a_record_with_unknown_fields_reads_as_without_them() {
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    // One generated file and one generated link.
    fixture.sync(&session, &generation, &items(&generation, &["review"]));
    let home = fixture.environments.home_dir(&session);
    let before = generated_entries(&home).expect("read");

    pandra_test_support::add_unknown_fields(
        &home.join(".pandra-home.json"),
        &[
            "",
            "/entries/settings.json/file",
            "/entries/skills~1review/link",
        ],
    );

    assert_eq!(generated_entries(&home).expect("read"), before);
}

#[test]
fn a_home_moves_though_its_lock_file_stays() {
    if pandra_test_support::skip_as_root() {
        return;
    }
    let fixture = Fixture::new();
    let generation = fixture.generation(&environment(1), &skills_tree(&["review"]));
    let session = session_id(1);
    fixture.sync(&session, &generation, &items(&generation, &["review"]));
    drop(
        fixture
            .sessions
            .try_lock_home(&session)
            .expect("lock the home"),
    );
    let home = fixture.environments.home_dir(&session);
    let locks = fixture.dirs.data_dir().join("locks");
    let lock_file = locks.join(format!("home-{session}.lock"));
    assert!(lock_file.exists());
    let lock = fixture.lock();
    // The lock file cannot be deleted.
    fs::set_permissions(&locks, fs::Permissions::from_mode(0o555)).expect("chmod");

    let taken = fixture.environments.take_home(&lock, &session);
    fs::set_permissions(&locks, fs::Permissions::from_mode(0o700)).expect("chmod");

    let pending = taken.expect("the home moved").expect("a home to take");
    assert!(fs::symlink_metadata(&home).is_err());
    assert!(lock_file.exists());
    pending.finish().expect("delete");
}
