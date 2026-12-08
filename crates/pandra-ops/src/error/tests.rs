use std::io;
use std::path::PathBuf;

use pandra_config::ConfigOrigin;
use pandra_fs::{Cancelled, EnvFlagError, FsError, WalkError};
use pandra_git::GitError;
use pandra_mcp::CompileError;
use pandra_package::{
    Digest, JcsError, LayoutError, NameKind, OciError, PackageError, Unsupported,
};
use pandra_project::{
    BuildError, BuildWarning, ComponentRef, Definition, FileProblem, Limit, Location, LockChange,
    Lockfile, NamespaceUse, OmitReason, ProjectError, SkillOrigin, SkipReason, SourceProblem,
    Staleness, UncommittedFile,
};
use pandra_protocol::{
    CommandLine, ErrorCode, ErrorObject, Identity, Issue, IssueCode, LocalName, Origin,
    RemediationStep, ReservedEnv,
};
use pandra_state::{
    ApprovalSubject, DamagedRecord, NameInUseReason, OlderKind, OlderRecord, PackageUser,
    RecordProblem, SessionError, StoreRecord, UnusableRecord,
};
use serde_json::json;

use super::*;

mod store_records;

fn uncommitted(path: &str, problem: FileProblem) -> UncommittedFile {
    UncommittedFile {
        path: path.into(),
        problem,
    }
}

fn codes(error: &OpError) -> (ErrorCode, Vec<IssueCode>) {
    let object = error.to_error_object();
    (
        object.code,
        object.issues.iter().map(|issue| issue.code).collect(),
    )
}

#[test]
fn error_object_has_every_field() {
    let issue = Issue {
        code: IssueCode::KeyUnknown,
        message: "pandra.toml:1:1: unknown key `nmae`".to_owned(),
        details: None,
    };
    let error = OpError::new(ErrorCode::ProjectInvalid, "m")
        .with_issue(issue.clone())
        .with_remediation(Remediation {
            command: CommandLine::new(["pandra", "init", "--name", "my agent"]),
            needs_user: false,
            description: "Create pandra.toml.".to_owned(),
        });
    assert_eq!(
        error.to_error_object(),
        ErrorObject {
            code: ErrorCode::ProjectInvalid,
            origin: Origin::Pandra,
            message: "m".to_owned(),
            issues: vec![issue],
            details: None,
            remediation: vec![RemediationStep {
                command: Some("pandra init --name 'my agent'".to_owned()),
                needs_user: false,
                description: "Create pandra.toml.".to_owned(),
            }],
        }
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table lists every variant of ProjectError and BuildError"
)]
fn project_errors_map_to_codes() {
    let definition = Definition::parse("version = 5\nnmae = \"x\"\n", &ReservedEnv::pandra())
        .expect_err("invalid");
    let lockfile = Lockfile::parse("version = 2\nextra = 1\n").expect_err("invalid");
    let staleness = Staleness {
        requires_lockfile: true,
        older_version: None,
        changes: vec![
            LockChange::Missing {
                component: ComponentRef::Prompt,
            },
            LockChange::Unused {
                component: ComponentRef::Instructions { index: 1 },
            },
            LockChange::Changed {
                component: ComponentRef::Skill {
                    name: "review".parse().expect("a skill name"),
                },
                field: "tag",
                declared: Some("v2".to_owned()),
                locked: Some("v1".to_owned()),
            },
        ],
    };
    let io_error = || io::Error::other("boom");
    let rows: Vec<(OpError, ErrorCode, Vec<IssueCode>)> = vec![
        (
            ProjectError::NotFound { dir: "/p".into() }.into(),
            ErrorCode::ProjectNotFound,
            vec![],
        ),
        (
            ProjectError::NotUtf8Path.into(),
            ErrorCode::PathInvalid,
            vec![],
        ),
        (
            ProjectError::Definition(definition).into(),
            ErrorCode::ProjectInvalid,
            vec![
                IssueCode::KeyMissing,
                IssueCode::ValueInvalid,
                IssueCode::KeyUnknown,
            ],
        ),
        (
            ProjectError::Lockfile(lockfile).into(),
            ErrorCode::LockfileInvalid,
            vec![IssueCode::ValueInvalid],
        ),
        (
            ProjectError::NotRegularFile {
                path: "/p/pandra.toml".into(),
            }
            .into(),
            ErrorCode::ProjectInvalid,
            vec![],
        ),
        (
            ProjectError::TooLarge {
                path: "/p/pandra.lock".into(),
            }
            .into(),
            ErrorCode::LockfileInvalid,
            vec![],
        ),
        (
            ProjectError::Io {
                path: "/p".into(),
                source: io_error(),
            }
            .into(),
            ErrorCode::IoError,
            vec![],
        ),
        (
            BuildError::Source {
                entry: "[[instructions]] #1".to_owned(),
                location: Location { line: 3, column: 1 },
                problem: SourceProblem::Empty,
            }
            .into(),
            ErrorCode::SourceInvalid,
            vec![],
        ),
        (
            BuildError::SkillDuplicate {
                name: "review".parse().expect("a valid skill name"),
                first: SkillOrigin::Own {
                    location: Location { line: 3, column: 1 },
                },
                second: SkillOrigin::Plugin {
                    plugin: "demo".parse().expect("a namespace"),
                    location: Location { line: 6, column: 1 },
                },
                fix: None,
            }
            .into(),
            ErrorCode::SourceInvalid,
            vec![IssueCode::SkillDuplicate, IssueCode::SkillDuplicate],
        ),
        (
            BuildError::NamespaceDuplicate {
                first: NamespaceUse {
                    namespace: "Demo".parse().expect("a namespace"),
                    table: "[plugins.Demo]".to_owned(),
                    location: Location { line: 3, column: 1 },
                },
                second: NamespaceUse {
                    namespace: "demo".parse().expect("a namespace"),
                    table: "[plugins.demo]".to_owned(),
                    location: Location { line: 6, column: 1 },
                },
            }
            .into(),
            ErrorCode::SourceInvalid,
            vec![IssueCode::NamespaceDuplicate, IssueCode::NamespaceDuplicate],
        ),
        (
            BuildError::PluginKeyMismatch {
                key: "other".parse().expect("a namespace"),
                name: "demo".parse().expect("a namespace"),
                location: Location { line: 6, column: 1 },
            }
            .into(),
            ErrorCode::SourceInvalid,
            vec![IssueCode::PluginNameMismatch],
        ),
        (
            BuildError::ExcludedMissing {
                table: "[plugins.demo]".to_owned(),
                key: "exclude-skills",
                name: "zzz".to_owned(),
                location: Location { line: 8, column: 1 },
                available: vec!["a".to_owned()],
            }
            .into(),
            ErrorCode::SourceInvalid,
            vec![IssueCode::ExcludedNotFound],
        ),
        (
            BuildError::Plugin {
                table: "demo".parse().expect("a namespace"),
                location: Location { line: 6, column: 1 },
                source: pandra_project::PluginError::NotAPlugin,
            }
            .into(),
            ErrorCode::PluginInvalid,
            vec![],
        ),
        (
            BuildError::AddedPlugin {
                path: "/p".into(),
                source: pandra_project::PluginError::NoName,
            }
            .into(),
            ErrorCode::PluginInvalid,
            vec![],
        ),
        (
            BuildError::Limits {
                exceeded: Limit::Entries(10),
            }
            .into(),
            ErrorCode::PackageTooLarge,
            vec![],
        ),
        (
            BuildError::McpEntryMissing {
                name: "github".parse().expect("a valid server name"),
            }
            .into(),
            ErrorCode::LockfileStale,
            vec![],
        ),
        (
            BuildError::LockfileStale(staleness).into(),
            ErrorCode::LockfileStale,
            vec![
                IssueCode::LockfileEntryMissing,
                IssueCode::LockfileEntryUnused,
                IssueCode::LockfileEntryChanged,
            ],
        ),
        (
            BuildError::LockfileStale(Staleness {
                requires_lockfile: true,
                older_version: Some(0),
                changes: vec![LockChange::Changed {
                    component: ComponentRef::Prompt,
                    field: "tag",
                    declared: Some("v2".to_owned()),
                    locked: Some("v1".to_owned()),
                }],
            })
            .into(),
            ErrorCode::LockfileStale,
            vec![
                IssueCode::LockfileVersionOlder,
                IssueCode::LockfileEntryChanged,
            ],
        ),
        (
            BuildError::Package(PackageError::NoManifest).into(),
            ErrorCode::PackageInvalid,
            vec![],
        ),
        (
            BuildError::Io {
                path: "/p/a.md".into(),
                source: io_error(),
            }
            .into(),
            ErrorCode::IoError,
            vec![],
        ),
    ];
    for (index, (error, code, issues)) in rows.into_iter().enumerate() {
        assert_eq!(codes(&error), (code, issues), "row {index}: {error}");
    }
}

#[test]
fn an_mcp_compile_error_names_the_server_in_each_issue() {
    let error: OpError = BuildError::McpServer {
        name: "time".parse().expect("a valid server name"),
        error: CompileError::Unsupported(vec![Unsupported::RunnerEnvVar(
            "NODE_OPTIONS".to_owned(),
        )]),
    }
    .into();
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::ProjectInvalid);
    let [issue] = object.issues.as_slice() else {
        panic!("one issue: {object:?}");
    };
    assert_eq!(issue.code, IssueCode::ValueInvalid);
    assert_eq!(issue.details, Some(json!({"server": "time"})));
    assert!(issue.message.contains("NODE_OPTIONS"), "{}", issue.message);
}

#[test]
fn other_errors_map_to_codes_and_exit_codes() {
    let rows: Vec<(OpError, ErrorCode, u8)> = vec![
        (
            GitError::WorkTreeElsewhere {
                path: "/p".into(),
                work_dir: "/w".into(),
            }
            .into(),
            ErrorCode::RepositoryUnsupported,
            1,
        ),
        (
            GitError::Repository {
                repository: "/p".into(),
                message: "broken".to_owned(),
            }
            .into(),
            ErrorCode::IoError,
            1,
        ),
        (
            EnvFlagError {
                name: "PANDRA_NO_INTERACTIVE".to_owned(),
                value: "maybe".into(),
            }
            .into(),
            ErrorCode::UsageError,
            2,
        ),
        (
            FsError::Exists {
                path: "/p/pandra.toml".into(),
            }
            .into(),
            ErrorCode::IoError,
            1,
        ),
        (
            WalkError::TooManyBytes { limit: 10 }.into(),
            ErrorCode::PackageTooLarge,
            1,
        ),
        (
            WalkError::Links {
                links: vec![PathBuf::from("a")],
            }
            .into(),
            ErrorCode::IoError,
            1,
        ),
        (Cancelled.into(), ErrorCode::Interrupted, 130),
        (
            LayoutError::Tag {
                tag: "-x".to_owned(),
            }
            .into(),
            ErrorCode::PackageInvalid,
            1,
        ),
    ];
    for (index, (error, code, exit_code)) in rows.into_iter().enumerate() {
        assert_eq!(
            (error.code(), error.exit_code()),
            (code, exit_code),
            "row {index}: {error}"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table lists every variant of StoreError and ConfigError"
)]
fn store_configuration_and_reference_errors_map_to_codes() {
    let name = || LocalName::try_new("reviewer").expect("a valid name");
    let digest = Digest::sha256(b"package");
    let path = || PathBuf::from("/d/store/names.json");
    let rows: Vec<(OpError, ErrorCode, u8)> = vec![
        (
            StoreError::Io {
                path: path(),
                source: io::Error::other("boom"),
            }
            .into(),
            ErrorCode::IoError,
            1,
        ),
        (
            StoreError::SessionsUnreadable(UnusableRecord {
                path: path(),
                removable: None,
            })
            .into(),
            ErrorCode::RecordInvalid,
            1,
        ),
        (
            StoreError::Corrupt {
                digest,
                reason: "its content has another digest".to_owned(),
            }
            .into(),
            ErrorCode::StoreCorrupt,
            1,
        ),
        (
            StoreError::NameInUse {
                name: name(),
                reason: NameInUseReason::Configuration,
            }
            .into(),
            ErrorCode::NameInUse,
            1,
        ),
        (
            StoreError::NameNotFound { name: name() }.into(),
            ErrorCode::AgentNotFound,
            1,
        ),
        (
            StoreError::NameMoved {
                name: name(),
                now: digest,
            }
            .into(),
            ErrorCode::NameMoved,
            1,
        ),
        (
            StoreError::InUse { users: Vec::new() }.into(),
            ErrorCode::PackageInUse,
            1,
        ),
        (
            ConfigError::NamedFileMissing {
                path: path(),
                origin: ConfigOrigin::Environment,
            }
            .into(),
            ErrorCode::ConfigurationNotFound,
            1,
        ),
        (
            ConfigError::Io {
                path: path(),
                source: io::Error::other("boom"),
            }
            .into(),
            ErrorCode::IoError,
            1,
        ),
        (
            ReferenceError::NotAHost {
                input: "acme/reviewer".to_owned(),
            }
            .into(),
            ErrorCode::UsageError,
            2,
        ),
        (
            NameError {
                kind: NameKind::Agent,
                value: "Reviewer".to_owned(),
            }
            .into(),
            ErrorCode::UsageError,
            2,
        ),
    ];
    for (index, (error, code, exit_code)) in rows.into_iter().enumerate() {
        assert_eq!(
            (error.code(), error.exit_code()),
            (code, exit_code),
            "row {index}: {error}"
        );
    }
}

#[test]
fn session_errors_map_to_codes() {
    let path = || PathBuf::from("/d/sessions/x/session.json");
    let rows: Vec<(SessionError, ErrorCode)> = vec![
        (
            SessionError::Io {
                path: path(),
                source: io::Error::other("boom"),
            },
            ErrorCode::IoError,
        ),
        (
            SessionError::Invalid {
                path: path(),
                problem: RecordProblem::Mismatch,
            },
            ErrorCode::RecordInvalid,
        ),
        (SessionError::WrongLock, ErrorCode::IoError),
        (
            SessionError::NameTaken {
                name: "pr-12".parse().expect("a session name"),
                session: "9f2c4e1a7b3d4c6e8f90a1b2c3d4e5f6"
                    .parse()
                    .expect("a session ID"),
            },
            ErrorCode::SessionNameTaken,
        ),
        (
            SessionError::Store(StoreError::SessionsUnreadable(UnusableRecord {
                path: path(),
                removable: None,
            })),
            ErrorCode::RecordInvalid,
        ),
    ];
    for (index, (error, code)) in rows.into_iter().enumerate() {
        let error = OpError::from(error);
        assert_eq!(error.code(), code, "row {index}: {error}");
    }
}

#[test]
fn messages_show_fields_escaped_and_each_cause_once() {
    let json = serde_json::from_slice::<serde_json::Value>(b"{").expect_err("truncated");
    let json_message = format!("manifest is not canonical JSON: invalid JSON: {json}");
    let rows: Vec<(OpError, String)> = vec![
        (
            ProjectError::Io {
                path: "/p/a\u{1b}b".into(),
                source: io::Error::other("boom"),
            }
            .into(),
            r"cannot read /p/a\u{1b}b: boom".to_owned(),
        ),
        (
            FsError::Io {
                operation: "create the file",
                path: "/p/x\u{7}".into(),
                source: io::Error::other("boom"),
            }
            .into(),
            r"/p/x\u{7}: cannot create the file: boom".to_owned(),
        ),
        (
            WalkError::RootIsLink {
                root: "/p/skills".into(),
                target: "../t\u{1b}".into(),
            }
            .into(),
            r"/p/skills: the path is a symbolic link to ../t\u{1b}".to_owned(),
        ),
        (
            EnvFlagError {
                name: "PANDRA_NO_INTERACTIVE".to_owned(),
                value: "maybe\u{1b}".into(),
            }
            .into(),
            r"PANDRA_NO_INTERACTIVE=maybe\u{1b}: the environment variable holds neither a true nor a false value".to_owned(),
        ),
        (
            LayoutError::Oci(OciError::Json(JcsError::Parse(json))).into(),
            json_message,
        ),
        (
            StoreError::InvalidRecord {
                record: "/d/names\u{1b}.json".into(),
                reason: "expected `,` at \"\u{1b}[31m\"".to_owned(),
            }
            .into(),
            r#"/d/names\u{1b}.json: the record cannot be used: expected `,` at \"\u{1b}[31m\""#
                .to_owned(),
        ),
        (
            ConfigError::NamedFileMissing {
                path: "/c/config\u{7}.toml".into(),
                origin: ConfigOrigin::Environment,
            }
            .into(),
            r"/c/config\u{7}.toml: the configuration file chosen by PANDRA_CONFIG_FILE does not exist"
                .to_owned(),
        ),
        (
            StoreError::SessionsUnreadable(UnusableRecord {
                path: "/d/sessions/a\u{1b}/session.json".into(),
                removable: None,
            })
            .into(),
            r"/d/sessions/a\u{1b}/session.json: a session record cannot be read, so no package it may name is deleted".to_owned(),
        ),
        (
            StoreError::InUse {
                users: vec![
                    PackageUser {
                        session_id: "s1".to_owned(),
                    },
                    PackageUser {
                        session_id: "s2".to_owned(),
                    },
                ],
            }
            .into(),
            "sessions use the package, and this is its last reference or local name: s1, s2".to_owned(),
        ),
    ];
    for (index, (error, message)) in rows.into_iter().enumerate() {
        assert_eq!(error.to_error_object().message, message, "row {index}");
    }
}

/// A duplicate's issues name each origin with its table and line, and an added source
/// escaped in the message and exact in the details.
#[test]
fn duplicate_issues_name_each_origin() {
    let duplicate = BuildError::SkillDuplicate {
        name: "review".parse().expect("a valid skill name"),
        first: SkillOrigin::Own {
            location: Location { line: 3, column: 1 },
        },
        second: SkillOrigin::Added {
            source: "skills/b\u{1b}".to_owned(),
        },
        fix: None,
    };
    let object = OpError::from(duplicate).to_error_object();
    assert_eq!(object.message, "two skills are named `review`");
    assert_eq!(
        object.issues,
        [
            Issue {
                code: IssueCode::SkillDuplicate,
                message: "review   from [skills.review] (pandra.toml:3)".to_owned(),
                details: Some(json!({
                    "name": "review",
                    "namespace": null,
                    "table": "[skills.review]",
                    "line": 3,
                })),
            },
            Issue {
                code: IssueCode::SkillDuplicate,
                message: r"review   from skills/b\u{1b}".to_owned(),
                details: Some(json!({
                    "name": "review",
                    "namespace": null,
                    "table": "skills/b\u{1b}",
                    "line": null,
                })),
            },
        ]
    );
}

/// A plugin's name that is no bare TOML key is quoted in the table to write, which TOML
/// would otherwise read as two tables.
#[test]
fn a_plugin_name_that_is_no_bare_key_is_quoted() {
    let issues = OpError::from(BuildError::PluginKeyMismatch {
        key: "other".parse().expect("a namespace"),
        name: "a.b".parse().expect("a namespace"),
        location: Location { line: 9, column: 1 },
    })
    .to_error_object()
    .issues;
    assert_eq!(
        issues,
        [Issue {
            code: IssueCode::PluginNameMismatch,
            message: "pandra.toml: `[plugins.other]` names a plugin whose own name is `a.b`"
                .to_owned(),
            details: Some(json!({
                "key": "other",
                "name": "a.b",
                "line": 9,
                "rename_to": "[plugins.\"a.b\"]",
            })),
        }]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table lists an issue of each kind with its exact message and details"
)]
fn issues_carry_locations_and_exact_values() {
    let unknown_key = Definition::parse("name = \"a\"\n\"x\\u001b\" = 1\n", &ReservedEnv::pandra())
        .expect_err("invalid");
    let stale = BuildError::LockfileStale(Staleness {
        requires_lockfile: true,
        older_version: None,
        changes: vec![
            LockChange::Changed {
                component: ComponentRef::Skill {
                    name: "review".parse().expect("a skill name"),
                },
                field: "tag",
                declared: Some("v2\u{1b}".to_owned()),
                locked: Some("v1".to_owned()),
            },
            LockChange::Changed {
                component: ComponentRef::Base,
                field: "rev",
                declared: Some("a".repeat(40)),
                locked: None,
            },
        ],
    });
    let stale_issues = OpError::from(stale).to_error_object().issues;
    let older = BuildError::LockfileStale(Staleness {
        requires_lockfile: true,
        older_version: Some(0),
        changes: Vec::new(),
    });
    let older_issues = OpError::from(older).to_error_object().issues;
    let rows: Vec<(Vec<Issue>, Issue)> = vec![
        (
            OpError::from(unknown_key).to_error_object().issues,
            Issue {
                code: IssueCode::KeyUnknown,
                message: r"pandra.toml:2:1: unknown key `x\u{1b}`".to_owned(),
                details: Some(json!({"line": 2, "column": 1, "key": "x\u{1b}"})),
            },
        ),
        (
            stale_issues[..1].to_vec(),
            Issue {
                code: IssueCode::LockfileEntryChanged,
                message: r"[skills.review] differs from its pandra.lock entry in `tag`: v2\u{1b} in pandra.toml, v1 in pandra.lock".to_owned(),
                details: Some(json!({
                    "component": "skill",
                    "name": "review",
                    "field": "tag",
                    "declared": "v2\u{1b}",
                    "locked": "v1",
                })),
            },
        ),
        (
            stale_issues[1..].to_vec(),
            Issue {
                code: IssueCode::LockfileEntryChanged,
                message: "[base] differs from its pandra.lock entry in `rev`: aaaaaaaaaaaa in pandra.toml, not set in pandra.lock".to_owned(),
                details: Some(json!({
                    "component": "base",
                    "field": "rev",
                    "declared": "a".repeat(40),
                    "locked": null,
                })),
            },
        ),
        (
            older_issues,
            Issue {
                code: IssueCode::LockfileVersionOlder,
                message:
                    "pandra.lock is at version 0, which an older Pandra wrote; this Pandra writes version 1"
                        .to_owned(),
                details: Some(json!({"found": 0, "current": 1})),
            },
        ),
        (
            vec![warning_issue(&BuildWarning::LicenseFileSkipped {
                path: "/p/LICENSE\u{1b}[31m".into(),
                reason: SkipReason::Executable,
            })],
            Issue {
                code: IssueCode::LicenseFileSkipped,
                message: r"left out the license file /p/LICENSE\u{1b}[31m: it is executable"
                    .to_owned(),
                details: Some(json!({"path": "/p/LICENSE\u{1b}[31m", "reason": "executable"})),
            },
        ),
        (
            vec![warning_issue(&BuildWarning::ProvenanceOmitted {
                reason: OmitReason::Files(vec![
                    uncommitted("/p/a.md", FileProblem::Modified),
                    uncommitted("/p/b.md", FileProblem::Untracked),
                ]),
            })],
            Issue {
                code: IssueCode::ProvenanceOmitted,
                message: "the package records no source repository: /p/a.md is modified and /p/b.md is not committed".to_owned(),
                details: Some(json!({"reason": "files", "files": [
                    {"path": "/p/a.md", "problem": "modified"},
                    {"path": "/p/b.md", "problem": "untracked"},
                ]})),
            },
        ),
        (
            vec![warning_issue(&BuildWarning::ProvenanceOmitted {
                reason: OmitReason::Files(vec![
                    uncommitted("/p/a.md", FileProblem::Modified),
                    uncommitted("/p/b.md", FileProblem::Untracked),
                    uncommitted("/q/c.md", FileProblem::Outside),
                ]),
            })],
            Issue {
                code: IssueCode::ProvenanceOmitted,
                message: "the package records no source repository: /p/a.md is modified, /p/b.md is not committed, and /q/c.md is outside the repository".to_owned(),
                details: Some(json!({"reason": "files", "files": [
                    {"path": "/p/a.md", "problem": "modified"},
                    {"path": "/p/b.md", "problem": "untracked"},
                    {"path": "/q/c.md", "problem": "outside"},
                ]})),
            },
        ),
        (
            vec![warning_issue(&BuildWarning::ProvenanceOmitted {
                reason: OmitReason::Files(vec![
                    uncommitted("/p/a.md", FileProblem::AssumeUnchanged),
                    uncommitted("/p/b.md", FileProblem::Modified),
                    uncommitted("/p/s/c d.md", FileProblem::SkipWorktree),
                    uncommitted("/p/e.md", FileProblem::AssumeUnchanged),
                ]),
            })],
            Issue {
                code: IssueCode::ProvenanceOmitted,
                message: "the package records no source repository: /p/a.md is marked assume-unchanged in Git's index, /p/b.md is modified, /p/s/c d.md is marked skip-worktree in Git's index, and /p/e.md is marked assume-unchanged in Git's index".to_owned(),
                details: Some(json!({"reason": "files", "files": [
                    {"path": "/p/a.md", "problem": "assume_unchanged"},
                    {"path": "/p/b.md", "problem": "modified"},
                    {"path": "/p/s/c d.md", "problem": "skip_worktree"},
                    {"path": "/p/e.md", "problem": "assume_unchanged"},
                ], "remediation": [
                    {
                        "command": "git -C /p update-index --no-assume-unchanged -- /p/a.md /p/e.md",
                        "needs_user": false,
                        "description": "clear the assume-unchanged mark",
                    },
                    {
                        "command": "git -C /p/s update-index --no-skip-worktree -- '/p/s/c d.md'",
                        "needs_user": false,
                        "description": "clear the skip-worktree mark",
                    },
                ]})),
            },
        ),
        (
            vec![warning_issue(&BuildWarning::ProvenanceOmitted {
                reason: OmitReason::NoRemote,
            })],
            Issue {
                code: IssueCode::ProvenanceOmitted,
                message: "the package records no source repository: no remote has a URL that a package can record".to_owned(),
                details: Some(json!({"reason": "no_remote"})),
            },
        ),
    ];
    for (index, (issues, want)) in rows.into_iter().enumerate() {
        assert_eq!(issues, vec![want], "row {index}");
    }
}

/// The details keep every file, past the ten the message names.
#[test]
fn provenance_files_past_ten_are_counted() {
    for count in [11, 12] {
        let files: Vec<UncommittedFile> = (0..count)
            .map(|index| uncommitted(&format!("/p/{index}.md"), FileProblem::Untracked))
            .collect();
        let issue = warning_issue(&BuildWarning::ProvenanceOmitted {
            reason: OmitReason::Files(files),
        });
        let details = issue.details.expect("details");
        assert_eq!(details["files"].as_array().map(Vec::len), Some(count));
    }
}
