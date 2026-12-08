//! Where the summary says the agent runs, and the note of a policy the host does not enforce.

use pandra_package::Digest;
use pandra_protocol::Backend;
use serde_json::json;

use super::{manifest, package};
use crate::approval::{ConfiguredPolicy, approval_summary, summary_text};

/// Every summary ends with where the agent runs; a host run whose agent has a policy configured
/// adds the note that the host does not enforce it, while neither a VM run nor a host run without
/// a policy has that note.
#[test]
fn the_summary_ends_with_where_the_agent_runs_and_its_policy() {
    let summary = approval_summary(
        &package(&manifest(&json!({}), &[]), &[]),
        &Digest::sha256(b"p"),
        "x",
        None,
    );
    let secrets = "  Secrets requested:     GH_TOKEN (a token)";
    let host = "  Runs on:               the host as you; --backend vm runs it in a VM";
    let vm = "  Runs on:               a VM";
    let rows: [(&str, Backend, ConfiguredPolicy, &[&str]); 4] = [
        (
            "a host run with a policy",
            Backend::Host,
            ConfiguredPolicy::Set,
            &[
                host,
                "  Policy:                not enforced on the host backend; --backend vm enforces it",
            ],
        ),
        (
            "a host run without one",
            Backend::Host,
            ConfiguredPolicy::Unset,
            &[secrets, host],
        ),
        (
            "a VM run with a policy",
            Backend::Vm,
            ConfiguredPolicy::Set,
            &[secrets, vm],
        ),
        (
            "a VM run without one",
            Backend::Vm,
            ConfiguredPolicy::Unset,
            &[secrets, vm],
        ),
    ];
    for (name, backend, policy, last) in rows {
        let text = summary_text(&summary, backend, policy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(&lines[lines.len() - 2..], last, "{name}");
    }
}
