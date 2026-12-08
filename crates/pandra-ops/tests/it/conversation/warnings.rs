//! The warnings of a built project's build in a conversation of an ACP endpoint.

use pandra_protocol::IssueCode;
use pandra_test_support::Scenario;

use super::{endpoint_on, start_with};
use crate::common::runs::RunFixture;
use crate::common::{link_license_files, warnings_before_session};

/// The warnings the build of the project gave are reported, each of them, before the session of
/// a new conversation, when it starts rather than when its endpoint resolves the agent.
#[tokio::test]
async fn a_build_warning_is_reported_before_the_session() {
    let f = RunFixture::with_scenario(&Scenario::answers(&[])).await;
    link_license_files(&f.project(), f.temp.path());
    let cx = f.context(&[]);
    let endpoint = endpoint_on(&f, &cx, None).await;
    f.forget_events();

    let conversation = start_with(&f, &cx, &endpoint, Vec::new())
        .await
        .unwrap_or_else(|error| panic!("started: {error:?}\n{}", f.events()));

    let events = f.recorded();
    conversation.close(&cx).await.expect("closed");
    assert_eq!(
        warnings_before_session(&events),
        [
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file LICENSE".to_owned()
            ),
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file NOTICE".to_owned()
            ),
        ]
    );
}
