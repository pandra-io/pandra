//! Records as earlier Pandras wrote them, frozen in `tests/records/` at the paths of a data
//! directory, read through the public readers: a field a later Pandra made required fails here.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::{Identity, QuestId, RunId, SessionId};
use pandra_state::{ApprovalSubject, Approvals, Sessions, Store, VmStore, generated_entries};
use pandra_test_support::TempDir;
use serde::Serialize;
use serde_json::{Value, json};

/// The frozen records, laid out as a data directory.
const RECORDS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/records");

/// What a fixture writes where the data directory's path goes, since a generated workspace's
/// path names it.
const DATA: &str = "@DATA@";

/// The session, the quest, and the run the fixtures hold.
const SESSION: &str = "01010101010141018101010101010101";
const QUEST: &str = "01010101010141018101010101010101";
const RUN: &str = "07070707070747078707070707070707";

/// A data directory that holds a copy of every frozen record.
struct Planted {
    _home: TempDir,
    dirs: Dirs,
}

impl Planted {
    fn new() -> Self {
        let home = TempDir::new();
        let dirs = Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())]))
            .expect("dirs");
        let data = dirs.data_dir().to_str().expect("a UTF-8 path").to_owned();
        copy_tree(Path::new(RECORDS), dirs.data_dir(), &data);
        Self { _home: home, dirs }
    }

    fn data(&self) -> &Path {
        self.dirs.data_dir()
    }

    /// The planted record at `path` as JSON, without the `version` every record carries.
    fn written(&self, path: &str) -> Value {
        let mut value: Value =
            serde_json::from_slice(&fs::read(self.data().join(path)).expect("read the record"))
                .expect("JSON");
        value
            .as_object_mut()
            .expect("an object")
            .remove("version")
            .expect("a version");
        value
    }

    /// The planted lines at `path`, one JSON value each.
    fn lines(&self, path: &str) -> Vec<Value> {
        fs::read_to_string(self.data().join(path))
            .expect("read the lines")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect()
    }

    fn sessions(&self) -> Sessions {
        Sessions::read_only(&self.dirs).expect("sessions")
    }
}

/// Copies `from` into `to`, with [`DATA`] in each file replaced by `data`.
fn copy_tree(from: &Path, to: &Path, data: &str) {
    fs::create_dir_all(to).expect("create a directory");
    for entry in fs::read_dir(from).expect("list the records") {
        let entry = entry.expect("an entry");
        let target: PathBuf = to.join(entry.file_name());
        if entry.file_type().expect("its type").is_dir() {
            copy_tree(&entry.path(), &target, data);
        } else {
            let text = fs::read_to_string(entry.path()).expect("read a record");
            fs::write(&target, text.replace(DATA, data)).expect("plant a record");
        }
    }
}

fn json_of(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("serialize")
}

#[test]
fn local_names_without_their_manifest_name() {
    let planted = Planted::new();

    let names = Store::read_only(&planted.dirs).names().expect("names");

    assert!(
        names
            .iter()
            .all(|(_, record)| record.manifest_name.is_none()),
        "{names:?}"
    );
    let entries: Vec<(String, Value)> = names
        .iter()
        .map(|(name, record)| (name.to_string(), json_of(record)))
        .collect();
    assert_eq!(
        entries,
        [
            (
                "built".to_owned(),
                json!({
                    "digest": "sha256:9c37a057434e4a7813af01fd6d4e5a45c4bdac68bce98635930919dfd9879c13",
                    "origin": {"kind": "build", "project_dir": "/p"},
                    "bound_at": "2026-11-09T06:00:00Z",
                    "builder": "pandra 0.1.0",
                })
            ),
            (
                "loaded".to_owned(),
                json!({
                    "digest": "sha256:2f069cfba9c8d9eeb9ee881b7edac4d3c2bb6f5511da70406aff835102f4c061",
                    "origin": {"kind": "load", "file": "/p.pandra"},
                    "bound_at": "2026-11-09T06:00:00Z",
                    "builder": "pandra 0.1.0",
                })
            ),
        ]
    );
}

#[test]
fn a_reference_record_before_installed_references_and_pins() {
    let planted = Planted::new();

    let records = Store::read_only(&planted.dirs)
        .reference_records()
        .expect("read");

    assert!(
        records
            .iter()
            .flat_map(|record| record.packages.values())
            .all(|entry| entry.name.is_none()),
        "{records:?}"
    );
    assert_eq!(
        records.iter().map(json_of).collect::<Vec<_>>(),
        [json!({
            "identity": {"kind": "oci", "key": "ghcr.io/acme/x"},
            "installed": null,
            "pins": [],
            "packages": {
                "sha256:3e5a65292c3092c58aa4433d4886e56bc3996f6c3fcc59476bcb3ea5c3d5f409": {
                    "commit": null,
                    "fetched_at": "2026-11-10T12:00:00Z",
                    "registry_names": {},
                },
                "sha256:81ae3986df29469eba39545cd2153076b9fb3f98e89d1d940dab2171c3b9db9f": {
                    "commit": null,
                    "fetched_at": "2026-11-10T12:00:00Z",
                    "registry_names": {},
                },
            },
        })]
    );
}

#[test]
fn an_approval_before_hooks() {
    let planted = Planted::new();
    let subject = ApprovalSubject::Source(Identity::Oci("ghcr.io/acme/x".to_owned()));

    let approval = Approvals::read_only(&planted.dirs)
        .get(&subject)
        .expect("read");

    assert_eq!(
        json_of(&approval),
        json!({
            "subject": {"source": {"kind": "oci", "key": "ghcr.io/acme/x"}},
            "approved_digest": "sha256:ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
            "servers": {"github": {"ConnectsTo": "https://api.githubcopilot.com"}},
            "tools": {"review": {"entries": ["Bash(ls)"]}},
            "hooks": [],
            "hook_dirs": {},
            "approved_at": "2026-11-10T12:00:00Z",
        })
    );
}

#[test]
fn quest_events_whose_session_line_has_no_run() {
    let planted = Planted::new();
    let id: QuestId = QUEST.parse().expect("a quest ID");

    let events = planted.sessions().quest_events(&id).expect("read");

    assert_eq!(
        events.iter().map(json_of).collect::<Vec<_>>(),
        [
            json!({
                "type": "quest",
                "name": "change",
                "id": QUEST,
                "attempt": 1,
                "workspace": "/work/app",
                "recorded_at": "2026-11-19T06:10:03Z",
            }),
            json!({
                "type": "step",
                "step": "implement",
                "check_of": null,
                "member": "writer",
                "run": null,
                "turn": 1,
                "recorded_at": "2026-11-19T06:10:03Z",
            }),
            json!({
                "type": "session",
                "step": "implement",
                "session_id": "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
                "run_id": null,
                "name": null,
                "agent": "writer",
                "package_digest": "sha256:abababababababababababababababababababababababababababababababab",
                "harness": "claude-code",
                "workspace": "/work/app",
                "backend": "host",
                "network": null,
                "recorded_at": "2026-11-19T06:10:03Z",
            }),
        ]
    );
}

#[test]
fn a_session_record_reads() {
    let planted = Planted::new();
    let id: SessionId = SESSION.parse().expect("a session ID");

    let record = planted.sessions().read(&id).expect("read");

    assert_eq!(
        json_of(&record),
        planted.written(&format!("sessions/{SESSION}/session.json"))
    );
}

#[test]
fn a_run_record_reads() {
    let planted = Planted::new();
    let id: RunId = RUN.parse().expect("a run ID");

    let record = planted.sessions().read_run(&id).expect("read");

    assert_eq!(
        json_of(&record),
        planted.written(&format!("run/{RUN}.json"))
    );
}

#[test]
fn a_quest_record_reads() {
    let planted = Planted::new();
    let id: QuestId = QUEST.parse().expect("a quest ID");

    let record = planted.sessions().read_quest(&id).expect("read");

    assert_eq!(
        json_of(&record),
        planted.written(&format!("quests/{QUEST}/quest.json"))
    );
}

#[test]
fn a_run_s_kept_events_read() {
    let planted = Planted::new();
    let (session, run): (SessionId, RunId) = (
        SESSION.parse().expect("a session ID"),
        RUN.parse().expect("a run ID"),
    );

    let events = planted
        .sessions()
        .kept_events(&session, &run)
        .expect("read")
        .expect("kept events");

    assert_eq!(
        events.iter().map(json_of).collect::<Vec<_>>(),
        planted.lines(&format!("sessions/{SESSION}/runs/{RUN}/events.jsonl"))
    );
}

#[test]
fn a_home_s_record_of_generated_entries_reads() {
    let planted = Planted::new();

    let entries = generated_entries(&planted.data().join(format!("environments/homes/{SESSION}")))
        .expect("read");

    assert_eq!(
        entries.into_iter().collect::<Vec<_>>(),
        ["settings.json", "skills/review"]
    );
}

#[test]
fn an_image_s_records_read() {
    let planted = Planted::new();
    let store = VmStore::new(&planted.dirs, 1);

    let image = store
        .image_for("ghcr.io/acme/dev:3")
        .expect("read")
        .expect("the image");

    assert_eq!(
        image.manifest.to_string(),
        "sha256:62c66a7a5dd70c3146618063c344e531e6d4b59e379808443ce962b3abd63c5a"
    );
    assert_eq!(
        json_of(&image.facts),
        planted.written(
            "vm/images/62c66a7a5dd70c3146618063c344e531e6d4b59e379808443ce962b3abd63c5a-w1/image.json"
        )
    );
}

#[test]
fn a_disk_s_policy_reads() {
    let planted = Planted::new();
    let store = VmStore::new(&planted.dirs, 1);
    let disk = "0123456789abcdef0123456789abcdef"
        .parse()
        .expect("a disk ID");

    let policy = store.read_policy(&disk).expect("read");

    assert_eq!(
        json_of(&policy),
        planted.written("vm/disks/0123456789abcdef0123456789abcdef/policy.json")
    );
}
