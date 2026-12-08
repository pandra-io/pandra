//! A lockfile update reads every source within its one budget.

use std::fs;

use pandra_ops::OperationLimits;
use pandra_package::{FileMode, Limits, PackagePath, Tree, to_canonical_vec};
use pandra_project::LockMode;
use pandra_protocol::ErrorCode;

use super::code;
use crate::common::{Fixture, SKILL_V1, SKILL_V2, notes_entry};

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

/// A skill `review` whose `SKILL.md` is `REVIEW`, at `skills/review` of the fixture's repository.
const REVIEW: &str = "---\nname: review\ndescription: Reviews.\n---\nReview the change.\n";

fn review_skill(fixture: &Fixture) -> String {
    format!(
        "\n[skills.review]\ngit = \"{}\"\npath = \"skills/review\"\nbranch = \"main\"\n",
        fixture.git_url()
    )
}

/// A lock charges every source it resolves to its one budget: two Git skills and a registry
/// entry, each smaller than the budget alone, pass it together.
#[tokio::test]
async fn a_lock_charges_every_new_source() {
    let entry = notes_entry("1.4.0", "active", &[]);
    let entry_bytes = to_canonical_vec(&entry.server).expect("canonical").len();
    let sum = u64::try_from(SKILL_V1.len() + REVIEW.len() + entry_bytes).expect("a size");
    let rows = [
        ("one byte short of the sum", sum - 1, false),
        ("exactly the sum", sum, true),
    ];
    for (label, bytes, fits) in rows {
        let fixture = bytes_budget(Fixture::new(), bytes);
        fixture
            .repo
            .write("skills/review/SKILL.md", REVIEW.as_bytes());
        fixture.repo.commit_all("review");
        fixture.serve_registry(vec![entry.clone()]);
        fixture.define(&format!(
            "{}{}{}",
            fixture.tdd_skill("branch = \"main\""),
            review_skill(&fixture),
            fixture.registry_server("notes", "io.github.acme/notes", "")
        ));

        let result = fixture.lock(LockMode::Sync).await;

        let lockfile = fixture.project().join("pandra.lock");
        if fits {
            result.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert!(lockfile.exists(), "{label}");
        } else {
            assert_eq!(code(result), ErrorCode::PackageTooLarge, "{label}");
            assert!(!lockfile.exists(), "{label}");
        }
    }
}

/// The new sources of a lock are read before the plugins' optional comparisons with their
/// previous pins, so a comparison never takes the budget a new source needs.
#[tokio::test]
async fn a_lock_reads_new_sources_before_comparisons() {
    const PLUGIN_JSON: &str = r#"{"name":"demo"}"#;
    const SKILL_A: &str = "---\nname: a\ndescription: A.\nallowed-tools: Bash(git:*)\n---\nA\n";
    const SKILL_A2: &str =
        "---\nname: a\ndescription: A.\nallowed-tools: Bash(git:*)\n---\nA, changed\n";
    // The new skill is large enough that what is left after the new plugin holds the previous
    // skill's stored archive, headers included, which its read is limited to.
    let review = format!("{REVIEW}{}\n", "x".repeat(16 * 1024));
    // The new plugin, the new skill, and the previous pin's skill, one byte short.
    let bytes = u64::try_from(PLUGIN_JSON.len() + SKILL_A2.len() + review.len() + SKILL_A.len())
        .expect("a size")
        - 1;
    let fixture = bytes_budget(Fixture::new(), bytes);
    let repo = &fixture.repo;
    repo.write(
        "plugins/demo/.claude-plugin/plugin.json",
        PLUGIN_JSON.as_bytes(),
    );
    repo.write("plugins/demo/skills/a/SKILL.md", SKILL_A.as_bytes());
    repo.commit_all("plugin");
    repo.git(&["tag", "p1"]);
    let plugin = |tag: &str| {
        format!(
            "\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"{tag}\"\n",
            fixture.git_url()
        )
    };
    fixture.define(&format!(
        "{}{}",
        fixture.tdd_skill("tag = \"v1\""),
        plugin("p1")
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    repo.write("plugins/demo/skills/a/SKILL.md", SKILL_A2.as_bytes());
    repo.write("skills/review/SKILL.md", review.as_bytes());
    repo.commit_all("changed");
    repo.git(&["tag", "p2"]);
    fixture.define(&format!(
        "{}{}{}",
        fixture.tdd_skill("tag = \"v1\""),
        plugin("p2"),
        review_skill(&fixture)
    ));

    let document = fixture.lock(LockMode::Sync).await.expect("locked again");

    assert!(
        fixture.lockfile().contains("name = \"review\""),
        "{}",
        fixture.lockfile()
    );
    assert_eq!(document.previous_unavailable, ["plugin demo"]);
}

/// The skills' optional comparisons with their previous pins read within what is left of the
/// update's budget and are charged to it: a previous pin that no longer fits is skipped and named,
/// and one the store holds is never fetched instead.
#[tokio::test]
async fn skill_comparisons_read_within_the_budget() {
    // Each previous pin is large enough that the other one's charge leaves room for its stored
    // archive, headers included, which its read from the store is limited to.
    let tdd_v1 = format!("{SKILL_V1}{}\n", "x".repeat(16 * 1024));
    let review_v1 = format!("{REVIEW}{}\n", "y".repeat(16 * 1024));
    let review_v2 = format!("{REVIEW}Review the tests too.\n");
    // Both new pins and both previous ones, counted by their contents.
    let sum = u64::try_from(SKILL_V2.len() + review_v2.len() + tdd_v1.len() + review_v1.len())
        .expect("a size");
    let rows: [(&str, u64, &[&str]); 2] = [
        // The stored archive of the second previous pin is larger than its contents.
        ("the sum", sum, &["review"]),
        (
            "past the sum by more than the archive's headers",
            sum + 16 * 1024,
            &[],
        ),
    ];
    for (label, bytes, unavailable) in rows {
        let fixture = bytes_budget(Fixture::new(), bytes);
        let repo = &fixture.repo;
        repo.write("skills/tdd/SKILL.md", tdd_v1.as_bytes());
        repo.write("skills/review/SKILL.md", review_v1.as_bytes());
        repo.commit_all("v1");
        fixture.define(&format!(
            "{}{}",
            fixture.tdd_skill("branch = \"main\""),
            review_skill(&fixture)
        ));
        fixture.lock(LockMode::Sync).await.expect("locked");
        repo.write("skills/tdd/SKILL.md", SKILL_V2.as_bytes());
        repo.write("skills/review/SKILL.md", review_v2.as_bytes());
        repo.commit_all("v2");

        let upgraded = fixture
            .lock(LockMode::Upgrade(None))
            .await
            .unwrap_or_else(|error| panic!("{label}: {error}"));

        assert_eq!(upgraded.previous_unavailable, unavailable, "{label}");
    }
}

/// A skill directory of one `SKILL.md`, as an archive.
fn skill_archive(skill_md: &str) -> Vec<u8> {
    let mut tree = Tree::new();
    let path = PackagePath::try_new("SKILL.md").expect("a package path");
    tree.insert_file(path, skill_md.as_bytes().to_vec(), FileMode::Regular)
        .expect("a free path");
    tree.to_archive()
}

/// A previous pin fetched again that no longer has its digest is charged as it was read, so it
/// leaves less of the budget to the comparisons after it.
#[tokio::test]
async fn a_previous_pin_of_other_content_is_charged() {
    const WEB_V1: &str = "---\nname: web\ndescription: W.\n---\nOne.\n";
    const WEB_V2: &str = "---\nname: web\ndescription: W.\n---\nTwo, longer.\n";
    let review_v2 = format!("{REVIEW}Review the tests too.\n");
    // Both new pins, the new content that the previous pin's URL serves now, and the previous
    // review skill.
    let sum = u64::try_from(WEB_V2.len() + review_v2.len() + WEB_V2.len() + REVIEW.len())
        .expect("a size");
    let rows: [(&str, u64, &[&str]); 2] = [
        ("one byte short of the sum", sum - 1, &["web", "review"]),
        ("exactly the sum", sum, &["web"]),
    ];
    for (label, bytes, unavailable) in rows {
        let fixture = bytes_budget(Fixture::new(), bytes);
        fixture.serve("web.tar", &skill_archive(WEB_V1));
        fixture
            .repo
            .write("skills/review/SKILL.md", REVIEW.as_bytes());
        fixture.repo.commit_all("review");
        fixture.define(&format!(
            "\n[skills.web]\nurl = \"{}\"\n{}",
            fixture.file_url("web.tar"),
            review_skill(&fixture)
        ));
        fixture.lock(LockMode::Sync).await.expect("locked");
        fixture.serve("web.tar", &skill_archive(WEB_V2));
        fixture
            .repo
            .write("skills/review/SKILL.md", review_v2.as_bytes());
        fixture.repo.commit_all("v2");
        // As in a fresh checkout, no previous pin is in the store.
        fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("remove the store");

        let upgraded = fixture
            .lock(LockMode::Upgrade(None))
            .await
            .unwrap_or_else(|error| panic!("{label}: {error}"));

        assert_eq!(upgraded.previous_unavailable, unavailable, "{label}");
    }
}
