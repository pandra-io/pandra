//! The rewrite of an older lockfile reads within the update's one budget, before the update's
//! optional comparisons.

use std::fs;

use pandra_ops::OperationLimits;
use pandra_package::{Limits, to_canonical_vec};
use pandra_project::LockMode;
use pandra_protocol::ErrorCode;

use super::{
    HOOKS, PLUGIN_JSON, Pinned, SCRIPT, SKILL_A, SKILL_A2, no_extra, old, pin_project, pinned_with,
    tables,
};
use crate::common::{Fixture, SKILL_V1, notes_entry};

/// The fixture with a read budget of `bytes` bytes of content and as many entries as it reads.
fn bytes_budget(fixture: Fixture, bytes: u64) -> Fixture {
    fixture.with_limits(OperationLimits {
        read: Limits {
            max_entries: usize::MAX,
            max_bytes: bytes,
        },
        ..OperationLimits::default()
    })
}

/// What the server's entry is charged: its canonical bytes.
fn entry_bytes() -> usize {
    let entry = notes_entry("1.4.0", "active", &[]);
    to_canonical_vec(&entry.server).expect("canonical").len()
}

fn size(bytes: usize) -> u64 {
    u64::try_from(bytes).expect("a size")
}

/// Removes the skill's content from the data directory, so that the rewrite fetches it at its
/// pin, a read limited by its content, where a read from the store is limited by its stored
/// archive, headers included.
fn unstore_the_skill(pinned: &Pinned) {
    let text = &pinned.current;
    let entry = &text[text.find("[[skill]]").expect("a [[skill]] entry")..];
    let digest = entry
        .lines()
        .find_map(|line| line.strip_prefix("digest = \"sha256:"))
        .expect("the skill's digest")
        .trim_end_matches('"');
    let blob = pinned
        .fixture
        .dirs()
        .data_dir()
        .join("sources/sha256")
        .join(digest);
    fs::remove_file(blob).expect("the stored skill");
}

/// The rewrite's reads come before the comparison of a plugin pinned again with its previous pin,
/// so the comparison, not a re-read, is what no longer fits.
#[tokio::test]
async fn a_rewrite_reads_what_it_needs_before_comparisons() {
    // Large enough that what is left after the new plugin holds the previous skill's stored
    // archive, headers included, which its read from the store is limited to.
    let skill = format!("{SKILL_V1}{}\n", "x".repeat(16 * 1024));
    let pinned = pinned_with(&skill, no_extra).await;
    old(&pinned);
    unstore_the_skill(&pinned);
    pinned.plugins.git(&["tag", "p2"]);
    // The new plugin, the re-read skill and server, and the previous pin's skill, one byte short.
    let new_plugin = PLUGIN_JSON.len() + SKILL_A2.len() + HOOKS.len() + SCRIPT.len();
    let bytes = size(new_plugin + skill.len() + entry_bytes() + SKILL_A.len()) - 1;
    let fixture = bytes_budget(pinned.fixture, bytes);
    fixture.define(&tables(&fixture, "branch = \"main\"", "tag = \"p2\""));

    let document = fixture.lock(LockMode::Sync).await.expect("rewritten");

    assert_eq!(document.previous_unavailable, ["plugin demo"]);
    let skill_entry = |text: &str| {
        let start = text.find("[[skill]]").expect("a [[skill]] entry");
        text[start..].to_owned()
    };
    assert_eq!(
        skill_entry(&fixture.lockfile()),
        skill_entry(&pinned.current)
    );
}

/// The rewrite's reads are charged to the update's budget, so the last of them is refused when
/// the others took their share.
#[tokio::test]
async fn a_rewrite_past_the_budget_is_refused() {
    let pinned = pin_project().await;
    old(&pinned);
    unstore_the_skill(&pinned);
    let plugin = PLUGIN_JSON.len() + SKILL_A.len() + HOOKS.len() + SCRIPT.len();
    let bytes = size(SKILL_V1.len() + entry_bytes() + plugin) - 1;
    let fixture = bytes_budget(pinned.fixture, bytes);
    let older = fixture.lockfile();

    let error = fixture.lock(LockMode::Sync).await.expect_err("refused");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge);
    assert_eq!(fixture.lockfile(), older);
}
