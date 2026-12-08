//! The endpoint's end: input that closes during a start, requests after a close, and stdin's close
//! or SIGTERM, which close every session.

use super::*;

#[tokio::test]
async fn input_end_during_a_start_closes_the_session() {
    let f = Fixture::new(&Scenario::answers(&[])).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        client
            .request(
                "session/new",
                json!({"cwd": f.work_text(), "mcpServers": []}),
            )
            .await;
        // The input ends at once, while the session starts.
    })
    .await;

    let sessions = Sessions::open(f.context().dirs()).expect("open the sessions");
    for listed in sessions.list().expect("list") {
        let pandra_state::Listed::Record(record) = listed else {
            panic!("a readable record");
        };
        assert_eq!(record.owner, None, "released");
    }
}

#[tokio::test]
async fn requests_after_a_close_are_answered() {
    let f = Fixture::new(&Scenario::slow_until_interrupt()).await;

    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        // Two closes during a turn: both are answered.
        let session = new_session(client, &f.work_text()).await;
        let running = send_prompt(client, &session, "one").await;
        f.acknowledged(PROMPT_ACK).await;
        let first = client
            .request("session/close", json!({"sessionId": session}))
            .await;
        let second = client
            .request("session/close", json!({"sessionId": session}))
            .await;
        // A prompt behind the close, while or after the turn ends, finds the session closed.
        let late = send_prompt(client, &session, "late").await;
        let mut answers = BTreeMap::new();
        while answers.len() < 2 {
            let message = client.next().await.expect("the endpoint answers");
            for id in [&running, &late] {
                if message.get("method").is_none() && message["id"] == *id {
                    answers.insert(id.to_string(), message.clone());
                }
            }
        }
        let late = &answers[&late.to_string()];
        assert_eq!(late["error"]["code"], -32002, "{late}");
        assert_eq!(stop_reason(&answers[&running.to_string()]), "cancelled");
        let (_, first) = client.until_response(&first).await;
        let (_, second) = client.until_response(&second).await;
        assert_eq!(
            (&first["result"], &second["result"]),
            (&json!({}), &json!({}))
        );
    })
    .await;

    let f = Fixture::new(&Scenario::answers(&[])).await;
    serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        // A prompt right behind a close of an idle session finds it closed.
        let session = new_session(client, &f.work_text()).await;
        let close = client
            .request("session/close", json!({"sessionId": session}))
            .await;
        let late = send_prompt(client, &session, "late").await;
        let (_, late) = client.until_response(&late).await;
        assert_eq!(late["error"]["code"], -32002, "{late}");
        let (_, close) = client.until_response(&close).await;
        assert_eq!(close["result"], json!({}));
    })
    .await;
}

/// Asserts that every harness of the fixture is gone, that the session `running` read the
/// prompt `text` and is `idle` and free, and that the other session, which never had a
/// conversation, was removed as it closed.
fn assert_all_closed(f: &Fixture, running: &str, text: &str) {
    let conversations = f.conversations();
    assert_eq!(conversations.len(), 2, "two harnesses started");
    for invocation in &conversations {
        let pid = Pid::from_raw(invocation.pid).expect("a process ID");
        assert!(
            test_kill_process(pid).is_err(),
            "harness {} is gone",
            invocation.pid
        );
    }
    assert!(
        conversations.iter().any(|invocation| prompts(invocation)
            .iter()
            .any(|prompt| prompt.contains(text))),
        "the running turn's prompt reached its harness"
    );
    let sessions = Sessions::open(f.context().dirs()).expect("open the sessions");
    let records: Vec<_> = sessions
        .list()
        .expect("list")
        .into_iter()
        .map(|listed| match listed {
            pandra_state::Listed::Record(record) => record,
            other @ pandra_state::Listed::Invalid { .. } => panic!("a readable record: {other:?}"),
        })
        .collect();
    let ids: Vec<SessionId> = records.iter().map(|record| record.id).collect();
    assert_eq!(
        ids,
        [running.parse().expect("a session ID")],
        "the running session"
    );
    for record in records {
        assert_eq!(record.owner, None, "released");
        for run in &record.runs {
            let ended = sessions
                .read_run(&run.run_id)
                .expect("a readable run")
                .and_then(|run| run.ended_at);
            assert!(ended.is_some(), "run {} ended", run.run_id);
        }
    }
    assert_eq!(
        f.record(running).state,
        SessionState::Idle,
        "the running session is idle"
    );
}

#[tokio::test]
async fn stdin_close_stops_every_session() {
    // One session's harness is interrupted mid-turn; the other's waits for a prompt and ends
    // when its input closes.
    let f = Fixture::new(&Scenario::slow_until_interrupt()).await;

    let running = serving(&f, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let running = new_session(client, &f.work_text()).await;
        send_prompt(client, &running, "the running turn").await;
        f.acknowledged(PROMPT_ACK).await;
        new_session(client, &f.work_text()).await;
        // The input ends here.
        running
    })
    .await;

    assert_all_closed(&f, &running, "the running turn");
}

#[tokio::test]
async fn sigterm_closes_like_stdin() {
    let f = Fixture::new(&Scenario::slow_until_interrupt()).await;
    let cx = f.context();
    let interrupt = cx.cancel().clone();

    let running = serving_in(&f, cx, None, async |client| {
        initialize(client, Offers::Nothing).await;
        let running = new_session(client, &f.work_text()).await;
        let prompt = send_prompt(client, &running, "the running turn").await;
        f.acknowledged(PROMPT_ACK).await;
        new_session(client, &f.work_text()).await;
        interrupt.cancel();
        let (_, answer) = client.until_response(&prompt).await;
        assert_eq!(stop_reason(&answer), "cancelled");
        // The endpoint ends with the client's input still open.
        while client.next().await.is_some() {}
        running
    })
    .await;

    assert_all_closed(&f, &running, "the running turn");
}
