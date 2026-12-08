//! `session prune` and sessions whose records are of an older form: it removes them, skips a
//! worktree and one another process holds, and leaves a damaged one with its step.

use super::*;

/// Makes the record of the idle session `id` one of an older form: `resumable` holds a string.
fn make_older(f: &Fixture, id: &SessionId) {
    let file =
        f.cx.dirs()
            .data_dir()
            .join("sessions")
            .join(id.to_string())
            .join("session.json");
    let text = fs::read_to_string(&file).expect("read the record");
    assert_eq!(text.matches(r#""resumable": true"#).count(), 1, "{text}");
    fs::write(
        &file,
        text.replace(r#""resumable": true"#, r#""resumable": "yes""#),
    )
    .expect("write the record");
}

/// An idle session of an older form whose workspace holds `files`.
async fn older(f: &Fixture, files: &[&str]) -> SessionId {
    let id = f
        .ended(SessionState::Idle, files, PlannedWorkspace::Generated)
        .await;
    make_older(f, &id);
    id
}

/// The lock of the session `id`, held as another process would hold it.
fn hold(f: &Fixture, id: &SessionId) -> SessionLock {
    let sessions = Sessions::open(f.cx.dirs()).expect("open the sessions");
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(id).expect("tried") else {
        panic!("the session is free");
    };
    lock
}

/// Every entry under the directories a session's ID names: its directory, home, and workspace.
fn files_of(f: &Fixture, id: &SessionId) -> Vec<PathBuf> {
    let data = f.cx.dirs().data_dir();
    [
        data.join("sessions").join(id.to_string()),
        data.join("environments/homes").join(id.to_string()),
        f.workspace(id),
    ]
    .into_iter()
    .filter(|path| fs::symlink_metadata(path).is_ok())
    .collect()
}

/// When asked, rewrites the record at `record` into a readable idle one and puts a `.git` file in
/// its `workspace`, as another Pandra that repairs it while the person reads the question, and
/// puts a `.git` file in `worktree`, as a worktree made there meanwhile; then answers yes.
#[derive(Debug)]
struct RepairsASession {
    record: PathBuf,
    workspace: PathBuf,
    worktree: PathBuf,
    asked: Mutex<Vec<Question>>,
}

impl Prompter for RepairsASession {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.asked
            .lock()
            .expect("not poisoned")
            .push(question.clone());
        let text = fs::read_to_string(&self.record).expect("read the record");
        fs::write(
            &self.record,
            text.replace(r#""resumable": "yes""#, r#""resumable": true"#),
        )
        .expect("repair the record");
        fs::write(self.workspace.join(".git"), "gitdir: elsewhere\n").expect("a .git file");
        fs::write(self.worktree.join(".git"), "gitdir: elsewhere\n").expect("a .git file");
        Ok(Answer::Yes)
    }
}

#[tokio::test]
async fn prune_removes_sessions_of_an_older_form() {
    let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::Yes).await;
    let s1 = older(&f, &["notes.md"]).await;
    let s2 = older(&f, &[]).await;
    fs::write(f.workspace(&s2).join(".git"), "gitdir: elsewhere\n").expect("a .git file");
    let s3 = older(&f, &[]).await;
    let s4 = older(&f, &[]).await;
    let s6 = older(&f, &[]).await;
    let s5 = f
        .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;
    let s5_record =
        f.cx.dirs()
            .data_dir()
            .join(format!("sessions/{s5}/session.json"));
    fs::write(&s5_record, "{").expect("damage the record");
    let _held = hold(&f, &s3);
    let kept: Vec<_> = [s2, s3, s4, s5, s6]
        .into_iter()
        .map(|id| (id, files_of(&f, &id)))
        .collect();
    let asked = Arc::new(RepairsASession {
        record: f
            .cx
            .dirs()
            .data_dir()
            .join(format!("sessions/{s4}/session.json")),
        workspace: f.workspace(&s4),
        worktree: f.workspace(&s6),
        asked: Mutex::new(Vec::new()),
    });
    let cx =
        f.cx.clone()
            .with_prompter(Arc::<RepairsASession>::clone(&asked));

    let document = session_prune(&cx).await.expect("pruned");

    let asked = asked.asked.lock().expect("not poisoned").clone();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one confirmation was asked: {asked:?}");
    };
    assert_eq!(
        message,
        "Remove 3 sessions? 1 workspace with content will be deleted with them."
    );
    assert_eq!(document.removed.len(), 1, "{document:?}");
    assert_eq!(document.removed[0].session_id, s1);
    assert!(document.removed[0].workspace_removed);
    assert!(files_of(&f, &s1).is_empty(), "{:?}", files_of(&f, &s1));
    for (id, files) in kept {
        assert_eq!(files_of(&f, &id), files, "{id}");
    }
    let mut skipped: Vec<_> = document
        .skipped
        .iter()
        .map(|skipped| (skipped.session_id, skipped.reason))
        .collect();
    skipped.sort_by_key(|(id, _)| *id);
    let mut expected = vec![
        (s2, IssueCode::WorkspaceProtected),
        (s3, IssueCode::SessionBusy),
        (s6, IssueCode::WorkspaceProtected),
    ];
    expected.sort_by_key(|(id, _)| *id);
    assert_eq!(skipped, expected);
    // The warnings of what stays, in the listing's order, which is that of the IDs.
    let mut left = [s2, s3, s5, s6];
    left.sort();
    let named: Vec<String> = document
        .warnings
        .iter()
        .map(|warning| warning.message.clone())
        .collect();
    assert_eq!(named.len(), 4, "{named:?}");
    for (message, id) in named.iter().zip(left) {
        assert!(
            message.contains(&format!("sessions/{id}/")),
            "{id}: {message}"
        );
    }
    let step = document.warnings[3]
        .details
        .as_ref()
        .and_then(|details| details["remediation"][0]["command"].as_str());
    assert_eq!(
        step,
        Some(
            format!(
                "pandra session remove --force {} {} {} {}",
                left[0], left[1], left[2], left[3]
            )
            .as_str()
        )
    );
    for warning in &document.warnings[..3] {
        assert_eq!(
            warning
                .details
                .as_ref()
                .and_then(|details| details.get("remediation")),
            None
        );
    }
    assert!(f.exists(&s4), "the repaired session stays");
}

/// When asked, takes every permission from `workspace`, so that its `.git` cannot be inspected;
/// then answers yes.
#[derive(Debug)]
struct LocksAWorkspace {
    workspace: PathBuf,
    asked: Mutex<usize>,
}

impl Prompter for LocksAWorkspace {
    fn ask(&self, _: &Question) -> Result<Answer, PromptError> {
        *self.asked.lock().expect("not poisoned") += 1;
        fs::set_permissions(&self.workspace, fs::Permissions::from_mode(0o000))
            .expect("lock the workspace");
        Ok(Answer::Yes)
    }
}

#[tokio::test]
async fn an_older_session_whose_git_cannot_be_inspected_stays() {
    if skip_as_root() {
        return;
    }
    // The workspace's mode when prune starts, and how many questions it asks.
    let rows = [
        ("before the question", 0o000, 0),
        ("under the session's lock", 0o755, 1),
    ];
    for (row, mode, questions) in rows {
        let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::Yes).await;
        let id = older(&f, &[]).await;
        let workspace = f.workspace(&id);
        let files = files_of(&f, &id);
        fs::set_permissions(&workspace, fs::Permissions::from_mode(mode)).expect("set the mode");
        let asked = Arc::new(LocksAWorkspace {
            workspace: workspace.clone(),
            asked: Mutex::new(0),
        });
        let cx =
            f.cx.clone()
                .with_prompter(Arc::<LocksAWorkspace>::clone(&asked));

        let document = session_prune(&cx).await;

        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o755))
            .expect("restore the mode");
        let document = document.expect("pruned");
        assert_eq!(
            *asked.asked.lock().expect("not poisoned"),
            questions,
            "{row}"
        );
        assert_eq!(
            document
                .skipped
                .iter()
                .map(|skipped| (skipped.session_id, skipped.reason))
                .collect::<Vec<_>>(),
            [(id, IssueCode::WorkspaceProtected)],
            "{row}"
        );
        assert_eq!(files_of(&f, &id), files, "{row}");
    }
}

#[tokio::test]
async fn older_sessions_alone_are_asked_about() {
    let rows = [
        ("declined", Interaction::Terminal, None),
        (
            "nobody to ask",
            Interaction::NonInteractive,
            Some(ErrorCode::ConfirmationRequired),
        ),
    ];
    for (row, interaction, refused) in rows {
        let f = Fixture::new(interaction, Confirmations::Ask, Answer::No).await;
        let id = older(&f, &[]).await;
        let files = files_of(&f, &id);

        let result = session_prune(&f.cx).await;

        assert_eq!(
            result.as_ref().err().map(pandra_ops::OpError::code),
            refused,
            "{row}: {result:?}"
        );
        assert_eq!(files_of(&f, &id), files, "{row}");
    }
}

#[tokio::test]
async fn a_busy_older_session_alone_asks_nothing() {
    let f = Fixture::new(Interaction::NonInteractive, Confirmations::Ask, Answer::No).await;
    let id = older(&f, &[]).await;
    let files = files_of(&f, &id);
    let _held = hold(&f, &id);

    let document = session_prune(&f.cx).await.expect("nothing to ask");

    assert_eq!(document.removed, []);
    assert_eq!(
        document
            .skipped
            .iter()
            .map(|skipped| (skipped.session_id, skipped.reason))
            .collect::<Vec<_>>(),
        [(id, IssueCode::SessionBusy)]
    );
    assert_eq!(files_of(&f, &id), files);
}

#[tokio::test]
async fn kept_sessions_count_those_of_an_older_form() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    older(&f, &[]).await;
    f.ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;
    let fallback_root = TempDir::new();

    let document = system_prune_in(&f.cx, PruneRequest::default(), fallback_root.path())
        .await
        .expect("pruned");

    assert_eq!(document.sessions_kept.map(|kept| kept.sessions), Some(2));
}
