//! The settings an agent's removal leaves: the tables the configuration file holds for an
//! identity, and whether a removal leaves anything of the identity that `agent list` lists.

use std::fs;
use std::path::Path;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    ApplyMode, ApplyRequest, BuildOutput, BuildRequest, Context, ContextOptions, Force, ListScope,
    LockfileMode, Reviewed, SettingsLeft, agent_ls, agent_settings, build, check_settings_removal,
    config_apply, leaves_identity, remove_with_settings,
};
use pandra_package::Digest;
use pandra_protocol::{AgentEntry, AgentReference, CommandLine, ErrorCode, HeldByKind, LocalName};
use pandra_test_support::{TempDir, hermetic_env, skip_as_root};

/// A context in `temp` whose configuration file, named on the command line, holds `text`.
fn with_config(temp: &Path, text: &str) -> Context {
    with_config_named(temp, "config.toml", text)
}

/// [`with_config`], the file named `name`.
fn with_config_named(temp: &Path, name: &str, text: &str) -> Context {
    let file = temp.join(name);
    fs::write(&file, text).expect("write the configuration");
    ContextBuilder::new(temp)
        .vars(hermetic_env(temp))
        .options(ContextOptions {
            config_file: Some(file),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context")
}

#[test]
fn agent_settings_lists_both_tables() {
    let rows: [(&str, &str, &str, Option<&[&str]>); 4] = [
        (
            "both tables",
            "[agents.\"notes\"]\nenv.REGION = \"eu\"\n\n[allowed-servers.\"notes\".slack]\nurl = \"https://mcp.slack.com/mcp\"\n",
            "notes",
            Some(&["agents.notes", "allowed-servers.notes"]),
        ),
        (
            "records alone",
            "[allowed-servers.\"notes\".slack]\nurl = \"https://mcp.slack.com/mcp\"\n",
            "notes",
            Some(&["allowed-servers.notes"]),
        ),
        (
            "a remote identity, quoted",
            "[agents.\"ghcr.io/acme/reviewer\"]\nenv.REGION = \"eu\"\n",
            "ghcr.io/acme/reviewer",
            Some(&["agents.\"ghcr.io/acme/reviewer\""]),
        ),
        (
            "another agent's table",
            "[agents.\"other\"]\nenv.REGION = \"eu\"\n",
            "notes",
            None,
        ),
    ];
    for (row, text, identity, keys) in rows {
        let temp = TempDir::new();
        let cx = with_config(temp.path(), text);

        let left = agent_settings(&cx, identity).expect(row);

        let file = temp.path().join("config.toml");
        let expected = keys.map(|keys| {
            (
                "config.toml".to_owned(),
                keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>(),
                keys.iter()
                    .map(|key| {
                        CommandLine::new([
                            "pandra",
                            "--config-file",
                            file.to_str().expect("a UTF-8 path"),
                            "config",
                            "unset",
                            key,
                        ])
                    })
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(
            left.map(|left| (left.file, left.keys, left.commands)),
            expected,
            "{row}"
        );
    }
}

/// An entry of `identity` held by each of `references`.
fn entry(identity: &str, references: &[&str]) -> AgentEntry {
    AgentEntry {
        agent: identity.to_owned(),
        reference: references[0].to_owned(),
        name: identity.to_owned(),
        references: references
            .iter()
            .map(|reference| AgentReference {
                reference: (*reference).to_owned(),
                label: "-".to_owned(),
                held_by: HeldByKind::Installed,
                lockfile: None,
            })
            .collect(),
        package_digest: Digest::sha256(identity.as_bytes()),
        description: None,
        harness: None,
        ready: true,
        blockers: Vec::new(),
    }
}

/// A row of [`leaves_identity_reads_every_reference`]: its name, the entries, the identity, the
/// references removed, and whether nothing of the identity is left.
type LeavesRow = (
    &'static str,
    Vec<AgentEntry>,
    &'static str,
    &'static [&'static str],
    bool,
);

#[test]
fn leaves_identity_reads_every_reference() {
    const REVIEWER: &str = "ghcr.io/acme/reviewer";
    const TAG: &str = "ghcr.io/acme/reviewer:1.2.0";
    const BRANCH: &str = "ghcr.io/acme/reviewer:main";
    let rows: [LeavesRow; 5] = [
        (
            "one reference of two removed",
            vec![entry(REVIEWER, &[TAG, BRANCH])],
            REVIEWER,
            &[TAG],
            false,
        ),
        (
            "both references removed",
            vec![entry(REVIEWER, &[TAG, BRANCH])],
            REVIEWER,
            &[TAG, BRANCH],
            true,
        ),
        (
            "a local name alone",
            vec![entry("notes", &["notes"])],
            "notes",
            &["notes"],
            true,
        ),
        (
            "two_packages",
            vec![entry(REVIEWER, &[TAG]), entry(REVIEWER, &[BRANCH])],
            REVIEWER,
            &[TAG],
            false,
        ),
        (
            "another identity's reference",
            vec![entry("notes", &["notes"]), entry(REVIEWER, &[BRANCH])],
            "notes",
            &["notes"],
            true,
        ),
    ];
    for (row, entries, identity, removed, leaves) in rows {
        assert_eq!(
            leaves_identity(&entries, identity, removed),
            leaves,
            "{row}"
        );
    }
}

/// The references and local names `agent list` lists.
async fn listed(cx: &Context) -> Vec<String> {
    agent_ls(cx, ListScope::Held)
        .await
        .expect("the agents")
        .agents
        .iter()
        .flat_map(|entry| &entry.references)
        .map(|held| held.reference.clone())
        .collect()
}

/// The check of unsetting every key of `settings`, and those changes.
async fn checked(cx: &Context, settings: &SettingsLeft) -> Reviewed {
    config_apply(
        cx,
        ApplyRequest {
            changes: settings.unsets(),
            mode: ApplyMode::Check,
            expected: None,
        },
    )
    .await
    .expect("check")
    .preview
    .expect("a preview")
    .reviewed
}

/// The configuration of [`stored_notes`].
const SETTINGS: &str =
    "[agents.\"notes\"]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n";

/// A context in `temp` whose file `name` holds [`SETTINGS`], with the project `notes` built to
/// the store, and the settings its removal leaves.
async fn stored_notes(temp: &Path, name: &str) -> (Context, SettingsLeft) {
    let cx = with_config_named(temp, name, SETTINGS);
    let project = temp.join("notes");
    fs::create_dir(&project).expect("create the project");
    fs::write(
        project.join("pandra.toml"),
        "name = \"notes\"\n\n[[instructions]]\ntext = \"Take notes.\"\n",
    )
    .expect("write pandra.toml");
    let in_project = ContextBuilder::new(&project)
        .vars(hermetic_env(temp))
        .build()
        .expect("a context");
    build(
        &in_project,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new("notes").expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");
    let settings = agent_settings(&cx, "notes")
        .expect("read the settings")
        .expect("settings");
    (cx, settings)
}

#[tokio::test]
async fn a_removal_check_names_the_settings_of_the_text_it_read() {
    let temp = TempDir::new();
    let cx = with_config(temp.path(), SETTINGS);
    let read = agent_settings(&cx, "notes")
        .expect("read the settings")
        .expect("settings");
    // An allowance added after the settings were read, before the check reads the file.
    fs::write(
        temp.path().join("config.toml"),
        format!(
            "{SETTINGS}\n[allowed-servers.\"notes\".slack]\nurl = \"https://mcp.slack.com/mcp\"\n"
        ),
    )
    .expect("add an allowance");

    let (settings, checked) = check_settings_removal(&cx, read).await;

    assert_eq!(settings.keys, ["agents.notes", "allowed-servers.notes"]);
    let commands: Vec<String> = checked
        .expect("check")
        .preview
        .expect("a preview")
        .commands
        .iter()
        .map(|command| command.args()[3..].join(" "))
        .collect();
    assert_eq!(
        commands,
        [
            "config unset agents.notes",
            "config unset allowed-servers.notes"
        ]
    );
}

#[tokio::test]
async fn remove_with_settings_holds_the_reviewed_file() {
    let temp = TempDir::new();
    let (cx, settings) = stored_notes(temp.path(), "config.toml").await;
    let file = temp.path().join("config.toml");

    // The file changed after its check: nothing is removed.
    let reviewed = checked(&cx, &settings).await;
    let edited = format!("# edited\n{SETTINGS}");
    fs::write(&file, &edited).expect("edit the file");
    let refused = remove_with_settings(&cx, "notes", Force::No, &settings, &reviewed)
        .await
        .expect_err("refused");
    assert_eq!(refused.code(), ErrorCode::ConfigurationChanged);
    assert_eq!(listed(&cx).await, ["notes"]);
    assert_eq!(fs::read_to_string(&file).expect("read the file"), edited);

    // The file as its check read it: the agent and its table go.
    let reviewed = checked(&cx, &settings).await;
    let removed = remove_with_settings(&cx, "notes", Force::No, &settings, &reviewed)
        .await
        .expect("removed");
    assert_eq!(removed.removed[0].reference, "notes");
    assert_eq!(listed(&cx).await, Vec::<String>::new());
    let text = fs::read_to_string(&file).expect("read the file");
    assert!(!text.contains("[agents"), "{text}");
}

#[tokio::test]
async fn a_save_that_fails_after_the_removal_names_the_settings_left() {
    use std::os::unix::fs::PermissionsExt as _;

    if skip_as_root() {
        return;
    }
    let temp = TempDir::new();
    // A file name with a line break, which the message shows escaped.
    let (cx, settings) = stored_notes(temp.path(), "con\nfig.toml").await;
    let reviewed = checked(&cx, &settings).await;
    // The file's directory takes no new file, so the save fails once the agent is removed.
    let mode = |mode| fs::set_permissions(temp.path(), fs::Permissions::from_mode(mode));
    mode(0o555).expect("make the directory read-only");
    let failed = remove_with_settings(&cx, "notes", Force::No, &settings, &reviewed).await;
    mode(0o755).expect("make the directory writable");
    let failed = failed.expect_err("the save fails");
    assert_eq!(listed(&cx).await, Vec::<String>::new());
    // The settings' one `config unset`, as `agent remove` names it, is the step.
    assert_eq!(settings.commands.len(), 1);
    assert!(failed.offers(&settings.commands[0]), "{failed:?}");
    let error = failed.to_error_object();
    assert_eq!(error.remediation.len(), 1);
    assert!(
        error
            .message
            .starts_with("removed notes; its settings stay in con\\nfig.toml: "),
        "{}",
        error.message
    );
    assert_eq!(
        error.details.expect("details")["removed"][0]["reference"],
        "notes"
    );
    let text = fs::read_to_string(temp.path().join("con\nfig.toml")).expect("read the file");
    assert_eq!(text, SETTINGS);
}

/// Cancels its token once an operation waits for the store's lock.
#[derive(Debug)]
struct CancelAtStoreWait(pandra_fs::CancelToken);

impl pandra_ops::EventSink for CancelAtStoreWait {
    fn emit(&self, event: pandra_protocol::Event) {
        if matches!(
            event,
            pandra_protocol::Event::LockWait {
                lock: pandra_protocol::LockKind::Store
            }
        ) {
            self.0.cancel();
        }
    }
}

#[tokio::test]
async fn a_removal_cancelled_while_it_waits_for_the_store_removes_nothing() {
    let temp = TempDir::new();
    let (cx, settings) = stored_notes(temp.path(), "config.toml").await;
    let reviewed = checked(&cx, &settings).await;
    let cancel = pandra_fs::CancelToken::new();
    let cancelled = cx
        .clone()
        .with_cancel(cancel.clone())
        .with_events(std::sync::Arc::new(CancelAtStoreWait(cancel.clone())));
    // The store's lock held, as by another command, while the console closes.
    let store = pandra_state::Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let held = locks.store(|| {}).await.expect("the store lock");
    let removal = tokio::spawn(async move {
        remove_with_settings(&cancelled, "notes", Force::No, &settings, &reviewed).await
    });
    for _ in 0..1000 {
        if cancel.is_cancelled() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        cancel.is_cancelled(),
        "the removal waits for the store lock"
    );
    drop(held);

    let error = removal
        .await
        .expect("the removal ran")
        .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(listed(&cx).await, ["notes"]);
    let text = fs::read_to_string(temp.path().join("config.toml")).expect("read the file");
    assert_eq!(text, SETTINGS);
}
