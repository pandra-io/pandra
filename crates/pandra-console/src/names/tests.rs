use super::short_names;

/// A row's name, its given names and identities, and the names it shows.
type Row = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

#[test]
fn short_names_add_segments_only_where_names_meet() {
    let rows: [Row; 10] = [
        (
            "unique",
            &[("notifier", "ghcr.io/acme/notifier")],
            &["notifier"],
        ),
        (
            "two",
            &[
                ("reviewer", "ghcr.io/acme/reviewer"),
                ("reviewer", "ghcr.io/other/reviewer"),
                ("notifier", "ghcr.io/acme/notifier"),
            ],
            &["acme/reviewer", "other/reviewer", "notifier"],
        ),
        (
            "deeper",
            &[("r", "a/x/r"), ("r", "b/x/r")],
            &["a/x/r", "b/x/r"],
        ),
        (
            "manifest_name",
            &[("Reviewer Bot", "ghcr.io/acme/reviewer")],
            &["Reviewer Bot"],
        ),
        // Manifests of one name, whose identities differ in their last segment.
        (
            "same_parent",
            &[
                ("reviewer", "ghcr.io/acme/python-reviewer"),
                ("reviewer", "ghcr.io/acme/rust-reviewer"),
            ],
            &["python-reviewer", "rust-reviewer"],
        ),
        // An end chosen for two manifests of one name that another agent's name already shows.
        (
            "an_end_meets_a_name",
            &[
                ("reviewer", "ghcr.io/acme/python-reviewer"),
                ("reviewer", "ghcr.io/other/rust-reviewer"),
                ("python-reviewer", "ghcr.io/third/python-reviewer"),
            ],
            &["acme/python-reviewer", "rust-reviewer", "python-reviewer"],
        ),
        // An end that another name's identities share but already show longer than it.
        (
            "an_end_shared_with_longer_ends",
            &[
                ("reviewer", "ghcr.io/acme/python-reviewer"),
                ("reviewer", "ghcr.io/acme/rust-reviewer"),
                ("checker", "ghcr.io/third/python-reviewer"),
                ("checker", "ghcr.io/fourth/python-reviewer"),
            ],
            &[
                "python-reviewer",
                "rust-reviewer",
                "third/python-reviewer",
                "fourth/python-reviewer",
            ],
        ),
        // Git identities whose repository ends at `//` in different places read apart by it.
        (
            "subdirectories",
            &[
                ("tool", "https://git.example.com/acme//dir/tool"),
                ("tool", "https://git.example.com/acme/dir//tool"),
            ],
            &["dir/tool", "dir//tool"],
        ),
        // A local name whose identity is its name, beside a remote agent of that name.
        (
            "local_and_remote",
            &[
                ("reviewer", "reviewer"),
                ("reviewer", "ghcr.io/acme/reviewer"),
            ],
            &["reviewer", "acme/reviewer"],
        ),
        // Two references of one identity, such as two tags, are one agent: their name stays.
        (
            "one_identity",
            &[
                ("reviewer", "ghcr.io/acme/reviewer"),
                ("reviewer", "ghcr.io/acme/reviewer"),
            ],
            &["reviewer", "reviewer"],
        ),
    ];
    for (row, given, want) in rows {
        assert_eq!(short_names(given), want, "{row}");
    }
}

/// Two identities deep in segments, which share all but their first, are named whole without
/// work that grows with the square of their depth: a loop that adds one segment a pass over
/// names built again each pass would not end within the test's time.
#[test]
fn deep_identities_are_named_in_one_sort() {
    let deep = "x/".repeat(100_000);
    let one = format!("a/{deep}r");
    let two = format!("b/{deep}r");
    assert_eq!(
        short_names(&[("r", one.as_str()), ("r", two.as_str())]),
        [one.clone(), two.clone()]
    );
}
