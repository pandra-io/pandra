//! Every conversation the harness reports, by a switch or a hook, becomes or activates a session.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_ops::{PromptChoice, RemoveOnExit, resume_tui_in, run_tui_in};
use pandra_protocol::{
    GuildLabel, HarnessKind, PermissionMode, SessionId, SessionState, TuiSource,
};
use pandra_state::{LineageKind, SessionRecord};
use pandra_test_support::{Invocation, Scenario, Step, workspace_bin};

use super::turns::tui_resume;
use super::{Fixture, Hooks, drive, tui_request, tui_scenario};
use crate::common::{command_with_env, guild_label};

#[tokio::test]
async fn switches_become_sessions() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let launch = hooks.harness.argv[hooks
            .harness
            .argv
            .iter()
            .position(|arg| arg == "--session-id")
            .expect("--session-id")
            + 1]
        .clone();
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch_id = status.active_session.expect("the launch session");
        let home = f.home(&launch_id);
        fs::write(home.join("t3.jsonl"), "{}\n").expect("a transcript in the home");
        let inside = home.join("t3.jsonl");
        let inside = inside.to_str().expect("UTF-8");
        // (report, the session it answers, how it relates to the session before it, the
        // conversation's recorded path)
        let mut seen = Vec::new();
        let rows: [(&str, TuiSource, &str, Option<&str>); 8] = [
            (
                "startup binds the launch session",
                TuiSource::Startup,
                &launch,
                None,
            ),
            (
                "a repeated startup changes nothing",
                TuiSource::Startup,
                &launch,
                None,
            ),
            (
                "a startup with another ID is a successor",
                TuiSource::Startup,
                "n2",
                Some("/etc/passwd"),
            ),
            ("clear is a successor", TuiSource::Clear, "n3", Some(inside)),
            ("fork is a fork", TuiSource::Fork, "n4", None),
            (
                "a repeated new is the same session",
                TuiSource::New,
                "n4",
                None,
            ),
            ("resume activates", TuiSource::Resume, &launch, None),
            (
                "new after resume is a successor of the launch",
                TuiSource::New,
                "n5",
                None,
            ),
        ];
        for (name, source, native, transcript) in rows {
            let session = hooks.start(native, source, transcript).await.expect(name);
            let active = f.run_record(&hooks.run).active_session;
            seen.push((name, session, active, f.record(&session)));
        }
        let unknown = hooks.start("elsewhere", TuiSource::Resume, None).await;
        hooks.stop().await;
        (launch, seen, unknown)
    };
    let (outcome, (launch_native, seen, unknown)) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let launch = f.launch();
    check_switches(&f, launch, &launch_native, &seen);
    assert!(
        unknown.is_err(),
        "a resume of a conversation of another home: {unknown:?}"
    );
}

/// The answers of `switches_become_sessions`, each with the record it left while the run was live.
type Seen<'a> = Vec<(&'a str, SessionId, Option<SessionId>, SessionRecord)>;

/// Checks the sessions the reports of `switches_become_sessions` made of the launch session
/// `launch`, whose conversation is `launch_native`, from the records each answer left: the
/// sessions whose conversations left no transcript are gone once the run ends.
fn check_switches(f: &Fixture, launch: SessionId, launch_native: &str, seen: &Seen<'_>) {
    let ids: Vec<SessionId> = seen.iter().map(|(_, session, _, _)| *session).collect();
    let [l0, l1, s2, s3, s4, s4b, l6, _] = ids.as_slice().try_into().expect("eight answers");
    let records: Vec<&SessionRecord> = seen.iter().map(|(_, _, _, record)| record).collect();
    let [r0, _, r2, r3, r4, _, _, r7] = records.as_slice().try_into().expect("eight records");
    assert_eq!([l0, l1, l6], [launch; 3], "the launch session");
    assert_eq!(s4, s4b, "a repeated report is the same session");
    for (name, session, active, record) in seen {
        assert_eq!(
            *active,
            Some(*session),
            "{name}: the run record's active session"
        );
        if *session != launch {
            assert_eq!(record.shares_with, Some(launch), "{name}");
        }
    }
    let lineage = |record: &SessionRecord| record.lineage.as_ref().map(|l| (l.kind, l.session));
    assert_eq!(
        lineage(r2),
        Some((LineageKind::Successor, launch)),
        "another startup"
    );
    assert_eq!(lineage(r3), Some((LineageKind::Successor, s2)), "clear");
    assert_eq!(lineage(r4), Some((LineageKind::Fork, s3)), "fork");
    assert_eq!(
        lineage(r7),
        Some((LineageKind::Successor, launch)),
        "new after resume"
    );
    let conversation = |record: &SessionRecord| record.conversation.clone().expect("recorded");
    assert_eq!(conversation(r0).id, launch_native, "startup binds");
    assert_eq!(
        conversation(r2).path,
        None,
        "a transcript outside the home is dropped"
    );
    assert_eq!(
        conversation(r3).path.map(PathBuf::from),
        Some(f.home(&launch).join("t3.jsonl")),
        "a transcript inside the home is kept"
    );
}

/// The sessions a TUI run creates, `/new` and forks included, take its guild label; a TUI
/// resume, which no guild starts, records none and gives none to the sessions it creates.
#[tokio::test]
async fn sessions_take_the_runs_guild_label() {
    let f = Fixture::with(&tui_scenario()).await;
    let label = guild_label();
    let mut request = tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep);
    request.options.guild = Some(label.clone());
    let tui = run_tui_in(&f.cx, request, f.temp.path());
    let (outcome, (run, created)) = drive(Box::pin(tui), new_and_fork(&f, 0, ["n2", "n3"])).await;
    assert_eq!(outcome.exit_code, 0);
    let launch = f.launch();
    assert_eq!(f.run_record(&run).guild, Some(label.clone()));
    let labeled = Some(GuildLabel::from(&label));
    for session in [launch].iter().chain(&created) {
        assert_eq!(f.record(session).guild, labeled, "{session}");
    }

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let (outcome, (run, created)) = drive(Box::pin(tui), new_and_fork(&f, 1, ["n4", "n5"])).await;
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(f.run_record(&run).guild, None, "the resume's run");
    assert_eq!(f.record(&launch).guild, labeled, "the resumed session");
    for session in &created {
        assert_eq!(f.record(session).guild, None, "{session}");
    }
}

/// Reports a `/new` and then a fork to the TUI run whose harness is invocation `invocation`, and
/// stops it; returns the run and the two sessions.
async fn new_and_fork(
    f: &Fixture,
    invocation: usize,
    [new, fork]: [&str; 2],
) -> (pandra_protocol::RunId, [SessionId; 2]) {
    let mut hooks = Hooks::connect(f, invocation).await;
    let created = hooks
        .start_saved(f, new, TuiSource::New)
        .await
        .expect("new");
    let forked = hooks
        .start_saved(f, fork, TuiSource::Fork)
        .await
        .expect("fork");
    let run = hooks.run;
    hooks.stop().await;
    (run, [created, forked])
}

#[tokio::test]
async fn reported_conversations_are_active() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let before = f.record(&launch).state;
        let native = f.record(&launch).conversation.expect("recorded").id;
        hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("started");
        let cleared = hooks
            .start("n2", TuiSource::Clear, None)
            .await
            .expect("created");
        let seen = (before, f.record(&launch).state, f.record(&cleared).state);
        hooks.stop().await;
        seen
    };
    let (_, seen) = drive(Box::pin(tui), script).await;
    assert_eq!(
        seen,
        (
            SessionState::Creating,
            SessionState::Active,
            SessionState::Active
        ),
        "a session is creating until the harness reports its conversation"
    );
}

#[tokio::test]
async fn native_ids_are_bounded() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let longest = "a".repeat(256);
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let mut answers = Vec::new();
        for (name, native) in [
            ("256 bytes", longest.clone()),
            ("257 bytes", format!("{longest}a")),
            ("a control character", "a\u{1b}b".to_owned()),
            ("empty", String::new()),
            ("a path", "/h/projects/x/c1.jsonl".to_owned()),
            ("a name with a space", "my session".to_owned()),
            ("an option", "-c".to_owned()),
        ] {
            let started = hooks.start(&native, TuiSource::New, None).await.is_ok();
            let checked = hooks
                .client
                .tui_turn_check(&hooks.run, &native)
                .await
                .is_ok();
            answers.push((name, started, checked));
        }
        // Counted while the run holds them: a conversation without a transcript is gone after it.
        let recorded = f.sessions().list().expect("listed").len();
        hooks.stop().await;
        (answers, recorded)
    };
    let (_, (answers, recorded)) = drive(Box::pin(tui), script).await;
    assert_eq!(
        answers,
        [
            ("256 bytes", true, true),
            ("257 bytes", false, false),
            ("a control character", false, false),
            ("empty", false, false),
            ("a path", false, false),
            ("a name with a space", false, false),
            ("an option", false, false),
        ]
    );
    assert_eq!(
        recorded, 2,
        "the launch session and the 256-byte conversation's"
    );
}

/// Runs `pandra __tui-hook pi <event>` as Pandra's Pi extension does, in the environment of the
/// TUI's harness, with `payload` on its standard input; returns its exit code and standard error.
async fn pi_hook(harness: &Invocation, event: &str, payload: serde_json::Value) -> (i32, String) {
    hook_as("pi", harness, event, payload).await
}

/// Runs `pandra __tui-hook <name> <event>` in the environment of the TUI's harness, with
/// `payload` on its standard input; returns its exit code and standard error.
async fn hook_as(
    name: &str,
    harness: &Invocation,
    event: &str,
    payload: serde_json::Value,
) -> (i32, String) {
    let env = EnvVars::from_vars(["PANDRA_TUI_SOCKET", "PANDRA_RUN_ID"].map(|name| {
        let value = harness.env.get(name).expect("the hook's variable");
        (OsString::from(name), OsString::from(value))
    }));
    let (name, event) = (name.to_owned(), event.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut child = command_with_env(workspace_bin("pandra"), &env)
            .args(["__tui-hook", &name, &event])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start the hook");
        std::io::Write::write_all(
            &mut child.stdin.take().expect("its input"),
            payload.to_string().as_bytes(),
        )
        .expect("write the payload");
        let output = child.wait_with_output().expect("the hook ends");
        (
            output.status.code().expect("an exit code"),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    })
    .await
    .expect("the hook's thread")
}

#[tokio::test]
async fn pi_reports_switches_through_the_hook() {
    let f = Fixture::with_program(
        "pi",
        &Scenario {
            version: "1.5.2".to_owned(),
            steps: vec![Step::WaitSignal],
        },
    )
    .await;
    let request = {
        let mut request = tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep);
        request.harness = Some(HarnessKind::Pi);
        request.options.permission = Some(PermissionMode::Bypass);
        request
    };
    let tui = run_tui_in(&f.cx, request, f.temp.path());
    let created = "2026-11-13T02-39-55-252Z_01a1d2c6-a174-7732-9e06-81498648119a";
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let sessions = f.home(&launch).join("sessions");
        let file = |stem: &str| sessions.join(format!("{stem}.jsonl")).display().to_string();
        // Pi has written the new session's file by the time it reports it.
        fs::create_dir_all(&sessions).expect("create Pi's sessions directory");
        fs::write(file(created), "{}\n").expect("the new session's file");
        // Pi names a new session's file `<timestamp>_<uuid>.jsonl`, and a resume its target.
        let startup = serde_json::json!({
            "event": "session_start", "sessionFile": file(&launch.as_uuid()), "reason": "startup",
        });
        let new = serde_json::json!({
            "event": "session_start", "sessionFile": file(created), "reason": "new",
        });
        let unknown = serde_json::json!({
            "event": "session_before_switch", "sessionFile": file("elsewhere"), "reason": "resume",
        });
        let answers = [
            pi_hook(&hooks.harness, "session-start", startup).await,
            pi_hook(&hooks.harness, "session-start", new).await,
            pi_hook(&hooks.harness, "switch", unknown).await,
        ];
        let active = f.run_record(&hooks.run).active_session;
        hooks.stop().await;
        (launch, answers, active)
    };
    let (outcome, (launch, answers, active)) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let codes: Vec<i32> = answers.iter().map(|(code, _)| *code).collect();
    assert_eq!(codes, [0, 0, 2], "{answers:?}");
    assert!(
        answers[2].1.contains("not a Pandra session"),
        "the reason: {}",
        answers[2].1
    );
    let created_id = active.expect("the new session is active");
    assert_ne!(created_id, launch);
    let record = f.record(&created_id);
    assert_eq!(
        record.conversation.map(|c| c.id).as_deref(),
        Some(created),
        "the session file's stem is the conversation"
    );
    assert_eq!(
        record
            .lineage
            .map(|lineage| (lineage.kind, lineage.session)),
        Some((LineageKind::Successor, launch))
    );
}

/// The hook payload of `agy` in `home` for the conversation `id` at `event`, after writing the
/// conversation's two transcripts, which `agy` has written by the time it reports its start; the
/// payload names the compact one, as `agy` does, while Pandra reads the full one.
fn agy_payload(home: &Path, id: &str, event: &str) -> serde_json::Value {
    let logs = home.join(format!(
        ".gemini/antigravity-cli/brain/{id}/.system_generated/logs"
    ));
    fs::create_dir_all(&logs).expect("the conversation's folder");
    for file in ["transcript.jsonl", "transcript_full.jsonl"] {
        fs::write(logs.join(file), "{}\n").expect("a transcript");
    }
    let path = logs.join("transcript.jsonl");
    serde_json::json!({
        "conversationId": id, "rootConversationId": id, "hookEventName": event,
        "transcriptPath": path.display().to_string(), "lastUserInput": "hi",
    })
}

#[tokio::test]
async fn antigravity_reports_switches_through_the_hook() {
    // The effort query, a print-mode run, gives no answer, so it ends at once.
    let f = Fixture::with_program(
        "agy",
        &Scenario {
            version: "1.5.24".to_owned(),
            steps: vec![Step::Printed(vec![Step::Exit(1)]), Step::WaitSignal],
        },
    )
    .await;
    let request = {
        let mut request = tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep);
        request.harness = Some(HarnessKind::Antigravity);
        request
    };
    let tui = run_tui_in(&f.cx, request, f.temp.path());
    let (first, second) = (
        "145a6c31-fbe3-460f-9de0-bc1c2eacce71",
        "b1186bf2-da52-406e-a7d1-95efac8b76e2",
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let home = f.home(&launch);
        let payload = |id: &str, event: &str| agy_payload(&home, id, event);
        let answers = [
            hook_as(
                "antigravity",
                &hooks.harness,
                "session-start",
                payload(first, "SessionStart"),
            )
            .await,
            hook_as(
                "antigravity",
                &hooks.harness,
                "prompt",
                payload(first, "PreInvocation"),
            )
            .await,
            hook_as(
                "antigravity",
                &hooks.harness,
                "session-start",
                payload(second, "SessionStart"),
            )
            .await,
            // `/resume` of a conversation of no Pandra session.
            hook_as(
                "antigravity",
                &hooks.harness,
                "prompt",
                payload("0c8d6a2f-0000-4000-8000-000000000000", "PreInvocation"),
            )
            .await,
        ];
        let active = f.run_record(&hooks.run).active_session;
        hooks.stop().await;
        (launch, home, answers, active)
    };
    let (outcome, (launch, home, answers, active)) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let codes: Vec<i32> = answers.iter().map(|(code, _)| *code).collect();
    assert_eq!(codes, [0, 0, 0, 2], "{answers:?}");
    assert!(
        answers[3].1.contains("not a Pandra session"),
        "the reason: {}",
        answers[3].1
    );
    let logs = |id: &str| {
        home.join(format!(
            ".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript_full.jsonl"
        ))
        .display()
        .to_string()
    };
    let launched = f
        .record(&launch)
        .conversation
        .expect("the launch's conversation");
    assert_eq!(
        (launched.id.as_str(), launched.path),
        (first, Some(logs(first))),
        "the first start binds the launch session"
    );
    let created_id = active.expect("the second conversation is active");
    assert_ne!(created_id, launch);
    let record = f.record(&created_id);
    assert_eq!(
        record.conversation.map(|c| (c.id, c.path)),
        Some((second.to_owned(), Some(logs(second))))
    );
    assert_eq!(
        record
            .lineage
            .map(|lineage| (lineage.kind, lineage.session)),
        Some((LineageKind::Successor, launch))
    );
}

/// A TUI run on the host holds as many sessions as its conversations: the 64th new one, the
/// run's 65th conversation, becomes a session, and a turn in it is allowed.
#[tokio::test]
async fn a_host_run_holds_a_65th_session() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let mut created = Vec::new();
        for n in 1..=64 {
            let native = format!("n{n}");
            created.push(hooks.start(&native, TuiSource::New, None).await);
        }
        let turn = hooks.turn("n64").await;
        hooks.stop().await;
        (created, turn)
    };
    let (_, (created, turn)) = drive(Box::pin(tui), script).await;

    let last = created.last().expect("64 reports");
    assert!(last.is_ok(), "the 65th conversation: {last:?}");
    assert_eq!(turn, pandra_protocol::TuiTurn::Allowed);
}

/// A host harness's transcript is recorded when its path passes a link inside the session's
/// home: the harness is the user's own, and the file is inside the home.
#[tokio::test]
async fn a_transcript_through_a_link_in_the_home_is_recorded() {
    let f = Fixture::with(&tui_scenario()).await;
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let home = f.home(f.record(&launch).home_id());
        fs::create_dir_all(home.join("real")).expect("a directory in the home");
        fs::write(home.join("real/n2.jsonl"), "{}\n").expect("a transcript");
        std::os::unix::fs::symlink(home.join("real"), home.join("link")).expect("a link");
        let transcript = home.join("link/n2.jsonl");
        let session = hooks
            .start("n2", TuiSource::New, transcript.to_str())
            .await
            .expect("a new conversation");
        let path = f.record(&session).conversation.and_then(|c| c.path);
        hooks.stop().await;
        (path, transcript)
    };
    let (_, (path, transcript)) = drive(Box::pin(tui), script).await;

    assert_eq!(path.as_deref(), transcript.to_str());
}
