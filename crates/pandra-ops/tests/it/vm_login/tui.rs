//! A VM TUI run whose host login expired midway.

use std::time::Duration;

use pandra_ops::RunRequest;
use pandra_protocol::ErrorCode;
use pandra_test_support::TempDir;

use super::{
    Provider, START, V1, ask, credentials, fixture, no_item, placeholder, request, run_ca,
};
use crate::common::vm::harness_started;

/// A login that expired midway ends a TUI run as it ends a headless one: the keeper's
/// `vm_login_expired`, not the interruption its stop of the harness would read as.
#[tokio::test]
async fn a_login_error_ends_the_tui() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        &provider,
        &crate::tui::tui_scenario(),
        Some(&credentials(V1, 3600)),
    )
    .await;
    let drive = async {
        harness_started(&f).await;
        let placeholder = placeholder(&f);
        let ca = run_ca(&f);
        provider.clock.set(START + 7200);
        provider.accept("expired");
        ask(&net, &ca, &placeholder).await
    };
    let tui = RunRequest {
        interaction: pandra_protocol::InteractionMode::Tui,
        prompt: pandra_ops::PromptChoice::Text(String::new()),
        ..request()
    };

    let cx = f.context(&[]);
    // A run the keeper fails to stop would wait for its harness without end.
    let run = tokio::time::timeout(
        Duration::from_secs(20),
        pandra_ops::run_tui_in(&cx, tui, f.temp.path()),
    );
    let (outcome, status) = tokio::join!(run, drive);
    let outcome = outcome.expect("the run stopped");

    assert_eq!(status, "401");
    assert_eq!(outcome.exit_code, 1, "{}", f.events());
    assert_eq!(f.last_error().code, ErrorCode::VmLoginExpired);
}
