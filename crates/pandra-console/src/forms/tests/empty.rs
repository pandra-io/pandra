//! What a form's field says an empty answer means.

use pandra_protocol::HarnessKind;

use super::open;
use crate::forms::defaults::NewVariable;
use crate::forms::shared::Sharing;
use crate::forms::target::{TargetEdit, TargetField};
use crate::style::Coloring;
use crate::testing::{Sandbox, answer_field, popup_lines, wait_until};

#[test]
fn a_targets_provider_says_what_empty_means() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.p]\nharness = \"pi\"\n");
    let mut app = sandbox.app(Coloring::Off);
    open(
        &mut app,
        "target p",
        TargetEdit {
            name: "p".to_owned(),
            harness: HarnessKind::Pi,
            field: TargetField::Provider,
            current: None,
            sharing: Sharing::default(),
        },
    );
    let rows = popup_lines(&mut app, 100, 30);
    assert_eq!(
        rows[..2],
        ["◆ Provider  optional", "│ › pi's default"],
        "{rows:#?}"
    );
}

#[test]
fn a_new_default_variable_says_empty_is_kept_as_empty() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    open(&mut app, "Environment", NewVariable);
    answer_field(&mut app, "REGION");
    wait_until(&mut app, |shown| shown.contains("◆ Value"));
    let rows = popup_lines(&mut app, 100, 30);
    let at = rows
        .iter()
        .position(|row| row.starts_with("◆ Value"))
        .expect("the value's question");
    assert_eq!(
        rows[at..at + 2],
        ["◆ Value  optional", "│ › empty value"],
        "{rows:#?}"
    );
}
