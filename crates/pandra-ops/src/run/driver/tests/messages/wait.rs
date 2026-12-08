//! Messages sent while the run waits for the harness's background work: a stop that ends a
//! stalled write or a turn whose input closed, and a refused message that leaves the wait as
//! it was.

use pandra_test_support::{background_tasks, local_agent};

use super::*;
use crate::run::driver::background::Waited;

#[tokio::test]
async fn a_stop_in_the_wait_ends_a_write_the_harness_does_not_read() {
    // A message's turn in the wait for background work meets a rejected login, so Pandra
    // interrupts it, and then a question whose denial, which repeats the question's long id,
    // fills the input the harness does not read: the write stalls until the stop. The id is
    // longer than Linux lets a pipe hold by default (`pipe-max-size`, 1 MiB), and the harness
    // waits for 1 KiB unread, more than the message and the interrupt before the denial take
    // and less than any pipe holds, so the denial's write has begun and stalls whatever the
    // pipe's size.
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "NONE",
        vec![
            Step::Emit(json!({
                "type": "system",
                "subtype": "api_retry",
                "attempt": 1,
                "max_retries": 10,
                "error_status": 401,
                "error": "authentication_failed",
            })),
            Step::Emit(json!({
                "type": "control_request",
                "request_id": "a".repeat(2 * 1024 * 1024),
                "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
            })),
            Step::WaitUnread {
                bytes: 1024,
                ack: "stalled.ack".to_owned(),
            },
            Step::WaitSignal,
            Step::Exit(0),
        ],
    );
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            background_idle: LONG,
            follow_settle: LONG,
            ..limits()
        })
        .await;
    bounded(f.submit(&mut controller))
        .await
        .expect("the prompt's turn ends");
    take_messages(&mut f, &mut controller);
    let _sent = Sender::of(&f).send("Use v2.", None);
    pending(&permits(&f), 1).await;

    let stalled = harness.path_dir().join("stalled.ack");
    let stop = f.cancel.clone();
    let (waited, ()) = tokio::join!(
        bounded(controller.wait_background(&f.cx, &mut f.run, &f.session)),
        async move {
            acknowledged(stalled).await;
            stop.cancel();
        }
    );

    let error = waited.expect_err("stopped");
    assert_eq!(
        error.end().map(|end| end.exit.status),
        Some(ExitStatus::Code(0)),
        "the harness exits 0 on SIGTERM, as a stop sends it"
    );
    assert_eq!(code(error), ErrorCode::Interrupted);
}

#[tokio::test]
async fn a_message_refused_in_the_wait_leaves_the_wait_as_it_was() {
    // The harness exits once the refusal reached its sender: the wait, still between turns,
    // ends with the harness, as no message's turn was started.
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "NONE",
        vec![Step::WaitFile("release".to_owned()), Step::Exit(0)],
    );
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            background_idle: LONG,
            follow_settle: LONG,
            ..limits()
        })
        .await;
    controller.commands = vec!["mcp".to_owned()];
    take_messages(&mut f, &mut controller);
    bounded(f.submit(&mut controller))
        .await
        .expect("the prompt's turn ends");
    let sender = Sender::of(&f);
    let release = harness.path_dir().join("release");

    let (waited, refused) = tokio::join!(
        bounded(controller.wait_background(&f.cx, &mut f.run, &f.session)),
        async {
            let refused = sender.send("/mcp list", None).await.expect("answered");
            fs::write(&release, "").expect("release the harness");
            refused
        }
    );

    assert!(
        matches!(&refused, Err(ControlError::PromptIsCommand(_))),
        "{refused:?}"
    );
    assert!(matches!(waited, Ok(Waited::Exited)), "{waited:?}");
}

#[test]
fn a_stop_in_a_message_s_turn_of_the_wait_with_the_input_closed_stops_at_once() {
    // A message sent during the wait gets its turn; the harness then closes its input, so the
    // answers to its two questions fail to write, and reports `Asked.`. A stop then cannot
    // interrupt the turn through the protocol. The run is driven on a thread with a runtime of
    // its own, so that a driver that stops yielding fails this test at its bound instead of
    // hanging it.
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let code = runtime.block_on(async {
            let scenario = Scenario::background(
                &[background_tasks(&[local_agent("a")])],
                "NONE",
                vec![
                    expect_message("message", Some(MESSAGE_ACK)),
                    Step::CloseStdin,
                    permission_ask(),
                    permission_ask(),
                    Step::Emit(assistant_text("Asked.")),
                    Step::WaitSignal,
                    Step::Exit(0),
                ],
            );
            let (mut f, _harness) = Fixture::new(&scenario).await;
            let mut controller = f
                .ready(DriverLimits {
                    background_idle: LONG,
                    follow_settle: LONG,
                    ..limits()
                })
                .await;
            take_messages(&mut f, &mut controller);
            bounded(f.submit(&mut controller))
                .await
                .expect("the prompt's turn ends");
            let (sender, events, stop) = (Sender::of(&f), Arc::clone(&f.events), f.cancel.clone());
            let _sent = sender.send("Use v2.", None);

            let (waited, ()) = tokio::join!(
                controller.wait_background(&f.cx, &mut f.run, &f.session),
                async {
                    reported(&events, "Asked.").await;
                    stop.cancel();
                }
            );

            code(waited.expect_err("stopped"))
        });
        let _ = done.send(code);
    });

    let code = ended.recv_timeout(LIMIT).expect("the wait ends");

    assert_eq!(code, ErrorCode::Interrupted);
}
