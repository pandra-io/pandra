//! `add --mcp` reads its selected entry within the budget of the lockfile update that follows.

use pandra_fs::NetworkMode;
use pandra_ops::{OperationLimits, add};
use pandra_package::{Limits, to_canonical_vec};
use pandra_protocol::ErrorCode;

use super::{definition, mcp};
use crate::common::{Fixture, SKILL_V1, notes_entry};

/// `add --mcp` charges the entry it selects to the budget the rest of its lockfile update reads
/// within, so the entry and a new Git skill pass the budget together.
#[tokio::test]
async fn an_added_entry_shares_the_update_budget() {
    let entry = notes_entry("1.4.0", "active", &[]);
    let entry_bytes = to_canonical_vec(&entry.server).expect("canonical").len();
    let sum = u64::try_from(entry_bytes + SKILL_V1.len()).expect("a size");
    for (label, bytes, fits) in [
        ("one byte short of the sum", sum - 1, false),
        ("exactly the sum", sum, true),
    ] {
        let fixture = Fixture::new().with_limits(OperationLimits {
            read: Limits {
                max_entries: usize::MAX,
                max_bytes: bytes,
            },
            ..OperationLimits::default()
        });
        fixture.serve_registry(vec![entry.clone()]);
        fixture.define(&fixture.tdd_skill("tag = \"v1\""));
        let before = definition(&fixture);

        let result = add(
            &fixture.default_registry_context(NetworkMode::Online),
            mcp("io.github.acme/notes", None, None),
        )
        .await;

        if fits {
            result.unwrap_or_else(|error| panic!("{label}: {error}"));
        } else {
            let error = result.expect_err(label);
            assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{label}");
            assert_eq!(definition(&fixture), before, "{label}");
            assert!(!fixture.project().join("pandra.lock").exists(), "{label}");
        }
    }
}
