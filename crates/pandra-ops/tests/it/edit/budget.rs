//! `add` reads what it selects within the budget of the lockfile update that follows.

use pandra_fs::NetworkMode;
use pandra_ops::OperationLimits;
use pandra_package::Limits;
use pandra_protocol::{ComponentKind, ErrorCode};

use super::{add_in, code, definition, input};
use crate::common::{Fixture, SKILL_V1};

/// `add` charges the content it selects to the budget the rest of its lockfile update reads
/// within, so added instructions and a Git skill not pinned yet pass the budget together.
#[tokio::test]
async fn added_content_shares_the_update_budget() {
    const BASE: &[u8] = b"Base instructions.\n";
    let sum = u64::try_from(BASE.len() + SKILL_V1.len()).expect("a size");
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
        fixture.serve("base.md", BASE);
        fixture.define(&fixture.tdd_skill("branch = \"main\""));
        let before = definition(&fixture);

        let result = add_in(
            &fixture,
            NetworkMode::Online,
            input(&fixture.file_url("base.md")),
            ComponentKind::Instructions,
            &[],
        )
        .await;

        let lockfile = fixture.project().join("pandra.lock");
        if fits {
            result.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert!(lockfile.exists(), "{label}");
        } else {
            assert_eq!(code(result), ErrorCode::PackageTooLarge, "{label}");
            assert_eq!(definition(&fixture), before, "{label}");
            assert!(!lockfile.exists(), "{label}");
        }
    }
}
