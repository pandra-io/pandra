//! A VM conversation of an ACP endpoint whose host login expired midway.

use pandra_fs::CancelToken;
use pandra_ops::{
    Conversation, ConversationStart, EndpointRequest, LockfileMode, OpenSession, Requests,
    resolve_endpoint_in,
};
use pandra_protocol::{ErrorCode, Outcome};
use pandra_test_support::{Scenario, TempDir};

use super::{
    Provider, START, V1, ask, credentials, fixture, no_item, placeholder, request, run_ca,
};
use crate::common::vm::harness_started;

/// The keeper's stop of an expired login ends the conversation's run as `vm_login_expired`, a
/// failure, not as the interruption its stop of the harness would read as.
#[tokio::test]
async fn a_login_error_ends_the_conversation() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        &provider,
        &Scenario::slow_until_interrupt(),
        Some(&credentials(V1, 3600)),
    )
    .await;
    let cx = f.context(&[]);
    let mut conversation = start(&f, &cx).await;
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        provider.clock.set(START + 7200);
        provider.accept("expired");
        ask(&net, &ca, &placeholder).await
    };

    let turn_cancel = CancelToken::new();
    let (turn, status) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(conversation.prompt(&cx, "Go.", &turn_cancel), drive)
    })
    .await
    .expect("the keeper ends the turn");
    let session = *conversation.session_id();
    let _ = conversation.close(&cx).await;

    assert_eq!(status, "401");
    let error = turn.expect_err("the turn failed");
    assert_eq!(
        error.code(),
        ErrorCode::VmLoginExpired,
        "what the client gets"
    );
    assert_eq!(
        last_run(&f, &session),
        (Some(Outcome::Failed), Some(1)),
        "{}",
        f.events()
    );
}

/// A new conversation of the fixture's project on the VM backend, its harness ready.
async fn start(f: &crate::common::runs::RunFixture, cx: &pandra_ops::Context) -> Conversation {
    let endpoint = EndpointRequest {
        reference: ".".to_owned(),
        target: None,
        harness: None,
        provider: None,
        lockfile: LockfileMode::Frozen,
        options: request().options,
    };
    let endpoint = resolve_endpoint_in(cx, endpoint, f.temp.path())
        .await
        .expect("the endpoint resolves its agent");
    let start = ConversationStart {
        session: OpenSession::New {
            workspace: f.project(),
        },
        requests: Requests::Headless,
        servers: Vec::new(),
    };
    Box::pin(Conversation::start(cx, &endpoint, start))
        .await
        .expect("the conversation starts")
}

/// The outcome and exit code of the last run of `session`.
fn last_run(
    f: &crate::common::runs::RunFixture,
    session: &pandra_protocol::SessionId,
) -> (Option<Outcome>, Option<i32>) {
    let record = f.record(session);
    let run = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read the run")
        .expect("a run record");
    (run.outcome, run.exit_code)
}

/// The keeper's stop of an expired login between prompts ends the conversation as
/// `vm_login_expired` too: closing it returns the error, and the run record ends failed.
#[tokio::test]
async fn a_login_error_between_prompts_ends_the_conversation() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        &provider,
        &Scenario::answer("Done."),
        Some(&credentials(V1, 3600)),
    )
    .await;
    let cx = f.context(&[]);
    let mut conversation = start(&f, &cx).await;
    conversation
        .prompt(&cx, "Go.", &CancelToken::new())
        .await
        .expect("the turn completes");
    let placeholder = placeholder(&f);
    let ca = run_ca(&f);
    provider.clock.set(START + 7200);
    provider.accept("expired");

    assert_eq!(ask(&net, &ca, &placeholder).await, "401");
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        conversation.stop_token().cancelled(),
    )
    .await
    .expect("the keeper stops the run");
    let session = *conversation.session_id();
    let error = conversation.close(&cx).await.expect_err("the run failed");

    assert_eq!(error.code(), ErrorCode::VmLoginExpired);
    assert_eq!(last_run(&f, &session), (Some(Outcome::Failed), Some(1)));
}
