use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::path::PathBuf;

use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::{
    AddedSource, Backend, GuildLabel, InteractionMode, McpUse, MemberLabel, Outcome,
    PermissionMode, QuestLabel, RunGuildLabel, RunQuestLabel, RunSkills, RunVm, RuntimeMcpServer,
    RuntimeTransport, Usage,
};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

use super::*;
use crate::record::{MAX_RECORD_BYTES, write_record};
use crate::sessions::run_record::{
    EffectiveConfig, LaunchRecord, NestedLimits, RunAncestry, SessionSkills,
};
use crate::sessions::{Listed, RecordProblem, RunRecord, SessionError, generated_workspace_dir};

fn open() -> (TempDir, Sessions) {
    let home = TempDir::new();
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    let sessions = Sessions::open(&dirs).expect("open");
    (home, sessions)
}

/// The quest the records' labels name.
const QUEST_ID: &str = "7d3e01a2b3c4d5e6f708192a3b4c5d6e";

fn time(text: &str) -> Timestamp {
    text.parse().expect("a timestamp")
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

fn run_id(byte: u8) -> RunId {
    RunId::from_random_bytes([byte; 16])
}

fn oci() -> Identity {
    Identity::Oci("ghcr.io/acme/reviewer".to_owned())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// A valid session record with every field filled: active, owned, and in a worktree.
fn full_session(sessions: &Sessions, id: SessionId, identity: Identity) -> SessionRecord {
    let run = SessionRun {
        run_id: run_id(1),
        activated_at: time("2026-11-09T06:12:03Z"),
    };
    let workspace = generated_workspace_dir(sessions.data_dir(), &WorkspaceOwner::Session(id));
    SessionRecord {
        id,
        name: Some(SessionName::try_new("pr-12").expect("a name")),
        created_at: time("2026-11-09T06:12:03Z"),
        updated_at: time("2026-11-09T06:20:00Z"),
        state: SessionState::Active,
        removal: None,
        owner: Some(run_id(2)),
        agent: AgentRef {
            identity,
            package_digest: format!("sha256:{}", "ab".repeat(32))
                .parse()
                .expect("a digest"),
            approval: crate::PackageApproval::default(),
        },
        target: Some("work".to_owned()),
        harness: HarnessKind::ClaudeCode,
        instructions_mode: None,
        added_instructions: Vec::new(),
        preload: None,
        environment: Some("cd".repeat(32)),
        generation: Some("ef".repeat(32)),
        conversation: Some(NativeConversation {
            id: "6f1c2a8e-0d4b-4c1e-9a7f-3b2d1e0c9f8a".to_owned(),
            path: Some("/home/me/session.jsonl".to_owned()),
        }),
        resumable: true,
        workspace: WorkspaceRecord {
            path: workspace.to_str().expect("a UTF-8 path").to_owned(),
            kind: WorkspaceKind::Worktree(WorktreeRecord {
                common_dir: "/home/me/repo/.git".to_owned(),
                branch: format!("pandra/{}", id.short()),
                start_commit: "01".repeat(20),
            }),
        },
        lineage: Some(Lineage {
            kind: LineageKind::Fork,
            session: session_id(9),
        }),
        ancestry: Some(SessionAncestry {
            parent_run: run_id(3),
            parent_session: Some(session_id(8)),
            root_run: run_id(4),
        }),
        runs: vec![run],
        shares_with: None,
        workspace_quest: None,
        vm: Some(SessionVm {
            disk: "0123456789abcdef0123456789abcdef"
                .parse()
                .expect("a disk ID"),
            image: format!("ghcr.io/pandra-io/vm-base@sha256:{}", "12".repeat(32)),
            image_digest: format!("sha256:{}", "34".repeat(32))
                .parse()
                .expect("a digest"),
            image_env: vec![("PATH".to_owned(), "/usr/bin".to_owned())],
        }),
        guild: Some(GuildLabel {
            guild: MemberLabel {
                file: "/home/me/app/pandra-guild.toml".to_owned(),
                identity: "/home/me/app/pandra-guild.toml".to_owned(),
                member: "checker".parse().expect("a member name"),
                profile: Some("cross-review".parse().expect("a profile name")),
            },
            quest: Some(QuestLabel {
                name: "change".parse().expect("a quest name"),
                id: QUEST_ID.parse().expect("a quest ID"),
                attempt: 1,
                step: "style".parse().expect("a check name"),
                check_of: Some("implement".parse().expect("a step name")),
            }),
        }),
    }
}

/// A valid run record with every field filled, one level below the root.
fn full_run(id: RunId) -> RunRecord {
    RunRecord {
        id,
        interaction: InteractionMode::Headless,
        started_at: time("2026-11-09T06:12:03Z"),
        ended_at: Some(time("2026-11-09T06:20:00Z")),
        outcome: Some(Outcome::Completed),
        exit_code: Some(0),
        usage: Usage {
            input_tokens: Some(1200),
            output_tokens: Some(300),
            cached_input_tokens: Some(800),
            cost_usd: Some(0.25),
        },
        owner_pid: 4242,
        socket: Some("/home/me/.local/share/pandra/run/sock/0123456789ab.sock".to_owned()),
        launch: Some(LaunchRecord {
            pid: 4244,
            started_at: "18446744".to_owned(),
        }),
        ancestry: RunAncestry {
            parent_run: Some(run_id(2)),
            parent_session: Some(session_id(3)),
            root_run: run_id(2),
            depth: 1,
        },
        active_session: Some(session_id(1)),
        sessions_created: vec![session_id(1)],
        sessions_activated: vec![session_id(1), session_id(4)],
        pandra_skill: true,
        effective: EffectiveConfig {
            harness: Some(HarnessKind::ClaudeCode),
            harness_path: Some("/usr/local/bin/claude".to_owned()),
            harness_version: Some("2.1.285".to_owned()),
            permission_mode: Some(PermissionMode::Auto),
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            provider: Some("anthropic".to_owned()),
            harness_args: 2,
            output_schema_sha256: Some("12".repeat(32)),
            environment: Some("cd".repeat(32)),
            generation: Some("ef".repeat(32)),
            mcp_configurations: std::collections::BTreeMap::new(),
        },
        nested: NestedLimits::default(),
        runtime_mcp_servers: Vec::new(),
        added: pandra_protocol::AddedRun::default(),
        pandra_version: "0.1.0".to_owned(),
        guild: Some(RunGuildLabel {
            guild: MemberLabel {
                file: "/home/me/app/pandra-guild.toml".to_owned(),
                identity: "/home/me/app/pandra-guild.toml".to_owned(),
                member: "coder".parse().expect("a member name"),
                profile: Some("cross-review".parse().expect("a profile name")),
            },
            quest: Some(RunQuestLabel {
                quest: QuestLabel {
                    name: "change".parse().expect("a quest name"),
                    id: QUEST_ID.parse().expect("a quest ID"),
                    attempt: 1,
                    step: "implement".parse().expect("a step name"),
                    check_of: None,
                },
                turn: 2,
            }),
        }),
        skills: vec![SessionSkills {
            session_id: session_id(1),
            skills: RunSkills {
                loaded: vec!["review".to_owned()],
                preloaded: vec!["notes".to_owned()],
                not_loaded: vec!["simplify".to_owned()],
                loaded_in_run: vec!["review".to_owned()],
            },
        }],
        vm: Some(Box::new(RunVm {
            image: "ghcr.io/acme/base:1".to_owned(),
            image_digest: format!("sha256:{}", "56".repeat(32))
                .parse()
                .expect("a digest"),
            kernel: Some("6.12.1".to_owned()),
            cpus: 2,
            memory: "2GiB".parse().expect("a size"),
            network: pandra_protocol::NetworkPreset::Balanced,
            allow_hosts: vec!["a.test:443".to_owned(), "b.test:8443".to_owned()],
            publish: vec!["8080:3000".to_owned()],
        })),
    }
}

#[test]
fn records_round_trip() {
    let (_home, sessions) = open();
    let started = "2026-11-09T07:00:00Z";
    // Each identity kind, written with its kind, since the text alone does not tell an OCI
    // repository from a Git one; two rows also carry a removal intent, forced and not.
    let rows = [
        (
            Identity::LocalName(LocalName::try_new("reviewer").expect("a name")),
            json!({"kind": "local_name", "key": "reviewer"}),
            None,
            Value::Null,
        ),
        (
            Identity::LocalPath("/home/me/agents/reviewer".to_owned()),
            json!({"kind": "local_path", "key": "/home/me/agents/reviewer"}),
            Some(Force::Yes),
            json!({"started_at": started, "forced": true}),
        ),
        (
            oci(),
            json!({"kind": "oci", "key": "ghcr.io/acme/reviewer"}),
            Some(Force::No),
            json!({"started_at": started, "forced": false}),
        ),
        (
            Identity::Git("github.com/acme/agents".to_owned()),
            json!({"kind": "git", "key": "github.com/acme/agents"}),
            None,
            Value::Null,
        ),
    ];
    for (byte, (identity, identity_json, force, removal_json)) in (1..).zip(rows) {
        let id = session_id(byte);
        let mut record = full_session(&sessions, id, identity);
        if let Some(force) = force {
            record.state = SessionState::Removing;
            record.owner = None;
            record.removal = Some(RemovalIntent {
                started_at: time(started),
                force,
            });
        }
        sessions.insert(&record, None).expect("insert");
        assert_eq!(
            sessions.read(&id).expect("read"),
            Some(record),
            "{identity_json}"
        );

        let path = sessions.layout.session_record(&id);
        let written: Value =
            serde_json::from_slice(&fs::read(&path).expect("read the file")).expect("JSON");
        assert_eq!(written["agent"]["identity"], identity_json);
        assert_eq!(written["removal"], removal_json, "{identity_json}");
        assert_eq!(
            written["vm"],
            json!({
                "disk": "0123456789abcdef0123456789abcdef",
                "image": format!("ghcr.io/pandra-io/vm-base@sha256:{}", "12".repeat(32)),
                "image_digest": format!("sha256:{}", "34".repeat(32)),
                "image_env": [["PATH", "/usr/bin"]],
            }),
            "{identity_json}"
        );
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&sessions.layout.session_dir(&id)), 0o700);
    }

    // A host session's record has no `vm` key.
    let host = crate::testing::session_record(sessions.data_dir(), session_id(6));
    sessions.insert(&host, None).expect("insert");
    let written: Value = serde_json::from_slice(
        &fs::read(sessions.layout.session_record(&host.id)).expect("read the file"),
    )
    .expect("JSON");
    assert_eq!(written.get("vm"), None);
    assert_eq!(sessions.read(&host.id).expect("read"), Some(host));

    sessions
        .write_run(&full_run(run_id(7)))
        .expect("write the run");

    let layout = &sessions.layout;
    for dir in [
        layout.sessions(),
        layout.runs(),
        layout.sockets(),
        layout.workspaces(),
        layout.locks(),
        layout.tmp(),
    ] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
}

/// A run's record reads back as written, with its VM; a host run's has no `vm` key.
#[test]
fn run_records_round_trip() {
    let (_home, sessions) = open();
    let run = full_run(run_id(7));
    sessions.write_run(&run).expect("write the run");
    assert_eq!(sessions.read_run(&run.id).expect("read the run"), Some(run));
    assert_eq!(mode(&sessions.layout.run_record(&run_id(7))), 0o600);
    let written: Value = serde_json::from_slice(
        &fs::read(sessions.layout.run_record(&run_id(7))).expect("read the file"),
    )
    .expect("JSON");
    assert_eq!(
        written["vm"],
        json!({
            "image": "ghcr.io/acme/base:1",
            "image_digest": format!("sha256:{}", "56".repeat(32)),
            "kernel": "6.12.1",
            "cpus": 2,
            "memory": "2GiB",
            "network": "balanced",
            "allow_hosts": ["a.test:443", "b.test:8443"],
            "publish": ["8080:3000"],
        })
    );
    // A host run's record has no `vm` key.
    let host_run = crate::testing::run_record(run_id(8));
    sessions.write_run(&host_run).expect("write the run");
    let written: Value = serde_json::from_slice(
        &fs::read(sessions.layout.run_record(&run_id(8))).expect("read the file"),
    )
    .expect("JSON");
    assert_eq!(written.get("vm"), None);
    assert_eq!(
        sessions.read_run(&run_id(8)).expect("read the run"),
        Some(host_run)
    );
}

#[test]
fn the_backend_follows_the_vm() {
    let (_home, sessions) = open();
    let host_session = crate::testing::session_record(sessions.data_dir(), session_id(1));
    let vm_session = full_session(&sessions, session_id(2), oci());
    let rows = [
        ("a host session", host_session.backend(), Backend::Host),
        ("a VM session", vm_session.backend(), Backend::Vm),
        (
            "a host run",
            crate::testing::run_record(run_id(1)).backend(),
            Backend::Host,
        ),
        ("a VM run", full_run(run_id(2)).backend(), Backend::Vm),
    ];
    for (name, backend, expected) in rows {
        assert_eq!(backend, expected, "{name}");
    }
}

#[test]
fn insert_never_replaces_a_record() {
    let (_home, sessions) = open();
    let first = full_session(&sessions, session_id(1), oci());
    sessions.insert(&first, None).expect("insert");
    let mut second = first.clone();
    second.name = None;
    let error = sessions
        .insert(&second, None)
        .expect_err("the session exists");
    assert!(matches!(error, SessionError::Io { .. }), "{error}");
    assert_eq!(sessions.read(&first.id).expect("read"), Some(first));
}

/// Added instructions as a record holds them.
fn recorded_instructions() -> RecordedInstructions {
    RecordedInstructions {
        source: AddedSource::Pandra,
        paths: vec!["/home/me/.config/pandra/AGENTS.md".to_owned()],
        sha256: "34".repeat(32),
    }
}

#[test]
fn a_session_record_with_unknown_fields_reads_as_without_them() {
    let (_home, sessions) = open();
    let id = session_id(1);
    let mut record = full_session(&sessions, id, oci());
    record.state = SessionState::Removing;
    record.owner = None;
    record.removal = Some(RemovalIntent {
        started_at: time("2026-11-09T07:00:00Z"),
        force: Force::Yes,
    });
    record.added_instructions = vec![recorded_instructions()];
    sessions.insert(&record, None).expect("insert");
    let before = sessions.read(&id).expect("read");

    pandra_test_support::add_unknown_fields(
        &sessions.layout.session_record(&id),
        &[
            "",
            "/agent",
            "/agent/identity",
            "/removal",
            "/conversation",
            "/workspace",
            "/workspace/kind/worktree",
            "/lineage",
            "/ancestry",
            "/runs/0",
            "/guild",
            "/guild/quest",
            "/added_instructions/0",
        ],
    );

    assert_eq!(sessions.read(&id).expect("read"), before);
}

#[test]
fn a_run_record_with_unknown_fields_reads_as_without_them() {
    let (_home, sessions) = open();
    let mut run = full_run(run_id(7));
    run.runtime_mcp_servers = vec![RuntimeMcpServer {
        name: "files".to_owned(),
        transport: RuntimeTransport::Stdio,
        program_or_origin: "files-server".to_owned(),
    }];
    run.added.instructions = vec![recorded_instructions()];
    run.effective.mcp_configurations = BTreeMap::from([(
        "github".to_owned(),
        McpUse {
            configuration: Some("work".to_owned()),
            method: "remote:https://api.githubcopilot.com/mcp/".to_owned(),
            replaced: false,
        },
    )]);
    sessions.write_run(&run).expect("write the run");
    let before = sessions.read_run(&run.id).expect("read");

    pandra_test_support::add_unknown_fields(
        &sessions.layout.run_record(&run.id),
        &[
            "",
            "/launch",
            "/ancestry",
            "/effective",
            "/effective/mcp_configurations/github",
            "/nested",
            "/runtime_mcp_servers/0",
            "/added",
            "/added/instructions/0",
            "/guild",
            "/guild/quest",
        ],
    );

    assert_eq!(sessions.read_run(&run.id).expect("read"), before);
}

/// Whether a problem is the one a planted record must be reported with.
type Expected = fn(&RecordProblem) -> bool;

/// An invalid record planted in the data directory.
struct Planted {
    id: SessionId,
    path: PathBuf,
    bytes: Vec<u8>,
    expected: Expected,
    /// Whether it is of an older form, which a forced removal may act on.
    older_form: bool,
}

/// `value` with the version a record carries.
fn versioned(value: Value) -> Vec<u8> {
    let Value::Object(mut fields) = value else {
        panic!("a record is a JSON object");
    };
    fields.insert("version".to_owned(), json!(1));
    serde_json::to_vec_pretty(&fields).expect("JSON serializes")
}

/// A row of [`plant_invalid`]: the ID's byte, the record's bytes, and the problem expected.
type Row = (u8, Vec<u8>, Expected);

/// A valid record of `session_id(byte)` with `change` made to it, as the bytes of its file.
fn changed(sessions: &Sessions, byte: u8, change: &dyn Fn(&mut Value)) -> Vec<u8> {
    let mut value = serde_json::to_value(full_session(sessions, session_id(byte), oci()))
        .expect("a record serializes");
    change(&mut value);
    versioned(value)
}

/// Records that are not of an older form: not JSON, too large, newer, or not the session's own.
fn other_unusable_rows(sessions: &Sessions) -> Vec<Row> {
    let mismatch: Expected = |problem| *problem == RecordProblem::Mismatch;
    vec![
        (10, vec![b' '; 5 * 1024 * 1024], |problem| {
            *problem
                == RecordProblem::TooLarge {
                    limit: MAX_RECORD_BYTES,
                }
        }),
        (11, b"{".to_vec(), |problem| {
            matches!(problem, RecordProblem::NotJson(_))
        }),
        (12, br#"{"version": 2}"#.to_vec(), |problem| {
            *problem == RecordProblem::Newer { version: 2 }
        }),
        (13, changed(sessions, 99, &|_| {}), mismatch),
        // Another session's record, or one without an ID, is never this one's older form.
        (
            28,
            changed(sessions, 99, &|value| value["resumable"] = json!("yes")),
            mismatch,
        ),
        (
            29,
            changed(sessions, 29, &|value| {
                value.as_object_mut().expect("an object").remove("id");
            }),
            mismatch,
        ),
    ]
}

/// Records of an older form: the session's own, with a field that cannot be used or breaks a
/// rule.
fn older_form_rows(sessions: &Sessions) -> Vec<Row> {
    // Inside the data directory as given, and as resolved, which is how an external
    // workspace is recorded; the two differ when the data directory's path has a link.
    let given = sessions.data_dir().join("elsewhere");
    let given = given.to_str().expect("a UTF-8 path");
    let resolved = fs::canonicalize(sessions.data_dir())
        .expect("resolve the data directory")
        .join("elsewhere");
    let resolved = resolved.to_str().expect("a UTF-8 path");
    let inconsistent: Expected = |problem| matches!(problem, RecordProblem::Inconsistent(_));
    let fields: Expected = |problem| matches!(problem, RecordProblem::Fields(_));
    let workspace = |byte: u8, workspace: Value| {
        (
            byte,
            changed(sessions, byte, &|value| {
                value["workspace"] = workspace.clone();
            }),
            inconsistent,
        )
    };
    vec![
        workspace(17, json!({"path": "/etc", "kind": "generated"})),
        workspace(18, json!({"path": "reviews", "kind": "external"})),
        workspace(19, json!({"path": given, "kind": "external"})),
        workspace(20, json!({"path": resolved, "kind": "external"})),
        // The label is input an agent can write; its values are checked as the rest are.
        (
            21,
            changed(sessions, 21, &|value| {
                value["guild"]["member"] = json!("check\u{1b}er");
            }),
            fields,
        ),
        (
            23,
            changed(sessions, 23, &|value| {
                value["guild"]["quest"]["id"] = json!("7d3e01a2b3c4");
            }),
            fields,
        ),
        // Fields an older Pandra wrote in another form.
        (
            25,
            changed(sessions, 25, &|value| value["resumable"] = json!("yes")),
            fields,
        ),
        (
            26,
            changed(sessions, 26, &|value| {
                value
                    .as_object_mut()
                    .expect("an object")
                    .remove("resumable");
            }),
            fields,
        ),
        (
            27,
            changed(sessions, 27, &|value| value["state"] = json!("paused")),
            fields,
        ),
        // A disk's ID is a directory's name.
        (
            30,
            changed(sessions, 30, &|value| value["vm"]["disk"] = json!("../x")),
            fields,
        ),
    ]
}

/// Plants one invalid session record for each way a record can fail, each in the directory of
/// its own ID; every record-shaped one differs from a valid record in one field.
fn plant_invalid(sessions: &Sessions) -> Vec<Planted> {
    let older = older_form_rows(sessions).into_iter().map(|row| (row, true));
    let other = other_unusable_rows(sessions)
        .into_iter()
        .map(|row| (row, false));
    other
        .chain(older)
        .map(|((byte, bytes, expected), older_form)| {
            let id = session_id(byte);
            let path = sessions.layout.session_record(&id);
            fs::create_dir(path.parent().expect("the session's directory"))
                .expect("create the session's directory");
            fs::write(&path, &bytes).expect("plant");
            Planted {
                id,
                path,
                bytes,
                expected,
                older_form,
            }
        })
        .collect()
}

#[test]
fn list_reports_invalid_records() {
    let (_home, sessions) = open();
    let valid = full_session(&sessions, session_id(1), oci());
    sessions.insert(&valid, None).expect("insert");
    let planted = plant_invalid(&sessions);

    let mut records = Vec::new();
    let mut invalid = BTreeMap::new();
    for listed in sessions.list().expect("list") {
        match listed {
            Listed::Record(record) => records.push(record),
            Listed::Invalid { path, problem, .. } => {
                invalid.insert(path, problem);
            }
        }
    }
    assert_eq!(records, [valid]);
    assert_eq!(invalid.len(), planted.len(), "{invalid:?}");
    for row in &planted {
        let problem = &invalid[&row.path];
        assert!(
            (row.expected)(problem),
            "{}: {problem:?}",
            row.path.display()
        );
    }
}

#[test]
fn only_older_forms_can_be_removed() {
    let (_home, sessions) = open();
    for row in plant_invalid(&sessions) {
        let error = sessions.read(&row.id).expect_err("invalid");
        let SessionError::Invalid { problem, .. } = error else {
            panic!("{}: {error}", row.id);
        };
        assert!((row.expected)(&problem), "{}: {problem:?}", row.id);
        assert_eq!(
            problem.is_older_form(),
            row.older_form,
            "{}: {problem:?}",
            row.id
        );
    }
}

#[test]
fn only_a_newer_record_is_kept_from_removal() {
    let rows = [
        ("too large", RecordProblem::TooLarge { limit: 1 }, true),
        ("not JSON", RecordProblem::NotJson("{".to_owned()), true),
        ("fields", RecordProblem::Fields("x".to_owned()), true),
        ("newer", RecordProblem::Newer { version: 2 }, false),
        ("mismatch", RecordProblem::Mismatch, true),
        (
            "inconsistent",
            RecordProblem::Inconsistent("x".to_owned()),
            true,
        ),
    ];
    for (label, problem, removable) in rows {
        assert_eq!(problem.is_removable(), removable, "{label}");
    }
}

#[test]
fn invalid_records_are_never_rewritten() {
    let (_home, sessions) = open();
    let planted = plant_invalid(&sessions);
    sessions.list().expect("list");
    for row in &planted {
        assert!(
            fs::read(&row.path).expect("read") == row.bytes,
            "{} changed",
            row.path.display()
        );
    }
}

#[test]
fn read_run_reports_invalid_records() {
    let (_home, sessions) = open();
    // A child that claims to be a root, as a run record edited to escape the nesting limit
    // would.
    let mut root_with_parent = full_run(run_id(1));
    root_with_parent.ancestry.depth = 0;
    sessions.write_run(&root_with_parent).expect("write");
    // Another run's record under this run's name.
    write_record(
        &sessions.layout.run_record(&run_id(2)),
        &full_run(run_id(3)),
    )
    .expect("plant");
    // A valid record with one field of its label changed.
    let changed_label = |byte: u8, change: &dyn Fn(&mut Value)| {
        let mut value = serde_json::to_value(full_run(run_id(byte))).expect("a record serializes");
        change(&mut value["guild"]);
        fs::write(sessions.layout.run_record(&run_id(byte)), versioned(value)).expect("plant");
    };
    changed_label(4, &|guild| {
        guild["quest"]["step"] = json!("imple\u{1b}ment");
    });
    let not_json: Expected = |problem| matches!(problem, RecordProblem::NotJson(_));

    let rows: [(RunId, Expected); 3] = [
        (run_id(1), |problem| {
            matches!(problem, RecordProblem::Inconsistent(_))
        }),
        (run_id(2), |problem| *problem == RecordProblem::Mismatch),
        (run_id(4), not_json),
    ];
    for (id, expected) in rows {
        let error = sessions.read_run(&id).expect_err("invalid");
        let SessionError::Invalid { path, problem } = error else {
            panic!("{id}: {error}");
        };
        assert_eq!(path, sessions.layout.run_record(&id));
        assert!(expected(&problem), "{id}: {problem:?}");
    }
}

#[test]
fn effective_config_has_no_value_fields() {
    let value = serde_json::to_value(EffectiveConfig::default()).expect("serializes");
    let mut keys: Vec<&str> = value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "effort",
            "environment",
            "generation",
            "harness",
            "harness_args",
            "harness_path",
            "harness_version",
            "mcp_configurations",
            "model",
            "output_schema_sha256",
            "permission_mode",
            "provider",
        ]
    );
}
