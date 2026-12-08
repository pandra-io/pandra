//! A component's change as the labelled fields of a diff.

use pandra_package::Escaped;
use pandra_protocol::{ComponentKind, ComponentUpdate};

use crate::plugin::ref_text;
use crate::project::short_commit;

/// One side of a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    /// Before the change.
    Old,
    /// After the change.
    New,
}

/// The fields of `update` on `side`, in the order a diff shows them: `source`, then `ref`,
/// `version`, `method`, and `commit` when the side has them, and `digest` for a side with a
/// pinned digest and no commit, never for an MCP server. Each value is shown inert. A source, a
/// branch or tag, a version, and a method are shown whole, so two that differ never show alike,
/// and the files they come from are read within their limits; a commit, a `rev`, and a digest
/// show their first 12 hexadecimal digits.
pub(crate) fn update_fields(update: &ComponentUpdate, side: Side) -> Vec<(&'static str, String)> {
    let (source, git_ref, version, method, revision, digest) = match side {
        Side::Old => (
            &update.old_source,
            &update.old_ref,
            &update.old_version,
            &update.old_method,
            &update.old_revision,
            update.old_digest,
        ),
        Side::New => (
            &update.source,
            &update.new_ref,
            &update.new_version,
            &update.new_method,
            &update.new_revision,
            update.new_digest,
        ),
    };
    let text = |value: &str| Escaped(value).to_string();
    let mut fields = vec![("source", text(source))];
    fields.extend(git_ref.as_deref().map(|git_ref| ("ref", ref_text(git_ref))));
    fields.extend(version.as_deref().map(|version| ("version", text(version))));
    fields.extend(method.as_deref().map(|method| ("method", text(method))));
    match (revision, digest) {
        (Some(revision), _) => fields.push(("commit", text(short_commit(revision)))),
        (None, Some(digest)) if update.component != ComponentKind::McpServer => {
            fields.push(("digest", digest.short()));
        }
        _ => {}
    }
    fields
}

#[cfg(test)]
mod tests {
    use pandra_package::Digest;
    use pandra_protocol::{ComponentKind, ComponentUpdate};

    use super::{Side, update_fields};

    /// The digest of 64 copies of `byte`.
    fn digest(byte: char) -> Digest {
        format!("sha256:{}", byte.to_string().repeat(64))
            .parse()
            .expect("a digest")
    }

    /// An update of `component` from `old_source` to `source`, without refs, versions, methods,
    /// or pins.
    fn update(component: ComponentKind, old_source: &str, source: &str) -> ComponentUpdate {
        ComponentUpdate {
            component,
            name: None,
            index: None,
            source: source.to_owned(),
            old_source: old_source.to_owned(),
            old_ref: None,
            new_ref: None,
            old_version: None,
            new_version: None,
            old_method: None,
            new_method: None,
            old_revision: None,
            new_revision: None,
            old_digest: None,
            new_digest: None,
            hook: None,
        }
    }

    /// A row's fields as `label value` texts.
    fn texts(fields: &[(&str, String)]) -> Vec<String> {
        fields
            .iter()
            .map(|(label, value)| format!("{label} {value}"))
            .collect()
    }

    #[test]
    fn long_values_are_shown_whole() {
        let long = "a".repeat(210);
        let update = ComponentUpdate {
            old_ref: Some(format!("refs/heads/{long}x")),
            new_ref: Some(format!("refs/heads/{long}y")),
            ..update(
                ComponentKind::Skill,
                &format!("{long}x"),
                &format!("{long}y"),
            )
        };

        let shown = [Side::Old, Side::New].map(|side| texts(&update_fields(&update, side)));

        assert_eq!(
            shown,
            [
                [format!("source {long}x"), format!("ref branch {long}x")],
                [format!("source {long}y"), format!("ref branch {long}y")],
            ]
        );
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one row per kind of pin")]
    fn update_fields_names_each_pin() {
        let commit_a = Some("aaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned());
        let commit_c = Some("ccccccccccccdddddddddddddddddddddddddddd".to_owned());
        let git = "https://example.test/skills//skills/tdd";
        let rows: Vec<(&str, ComponentUpdate, [&[&str]; 2])> = vec![
            (
                "a Git skill",
                ComponentUpdate {
                    old_ref: Some("refs/tags/v1".to_owned()),
                    new_ref: Some("refs/heads/main".to_owned()),
                    old_revision: commit_a.clone(),
                    new_revision: commit_c.clone(),
                    old_digest: Some(digest('1')),
                    new_digest: Some(digest('2')),
                    ..update(ComponentKind::Skill, git, git)
                },
                [
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref tag v1",
                        "commit aaaaaaaaaaaa",
                    ],
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref branch main",
                        "commit cccccccccccc",
                    ],
                ],
            ),
            (
                "an OCI base",
                ComponentUpdate {
                    old_digest: Some(digest('1')),
                    new_digest: Some(digest('2')),
                    ..update(ComponentKind::Base, "r.test/a:1.2.0", "r.test/a:1.3.0")
                },
                [
                    &["source r.test/a:1.2.0", "digest sha256:111111111111"],
                    &["source r.test/a:1.3.0", "digest sha256:222222222222"],
                ],
            ),
            (
                "a Git base replacing an OCI base",
                ComponentUpdate {
                    new_ref: Some("refs/heads/main".to_owned()),
                    new_revision: commit_c.clone(),
                    old_digest: Some(digest('1')),
                    new_digest: Some(digest('2')),
                    ..update(
                        ComponentKind::Base,
                        "r.test/a:1.2.0",
                        "https://example.test/a//base",
                    )
                },
                [
                    &["source r.test/a:1.2.0", "digest sha256:111111111111"],
                    &[
                        "source https://example.test/a//base",
                        "ref branch main",
                        "commit cccccccccccc",
                    ],
                ],
            ),
            (
                "an MCP server",
                ComponentUpdate {
                    old_version: Some("1.3.0".to_owned()),
                    new_version: Some("1.4.0".to_owned()),
                    old_digest: Some(digest('1')),
                    new_digest: Some(digest('2')),
                    ..update(ComponentKind::McpServer, "io.github/x", "io.github/x")
                },
                [
                    &["source io.github/x", "version 1.3.0"],
                    &["source io.github/x", "version 1.4.0"],
                ],
            ),
            (
                "a plugin",
                ComponentUpdate {
                    old_ref: Some("refs/heads/main".to_owned()),
                    new_ref: Some("refs/heads/main".to_owned()),
                    old_version: Some("1.1.0".to_owned()),
                    new_version: Some("1.2.0".to_owned()),
                    old_revision: commit_a,
                    new_revision: commit_c,
                    ..update(ComponentKind::Plugin, git, git)
                },
                [
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref branch main",
                        "version 1.1.0",
                        "commit aaaaaaaaaaaa",
                    ],
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref branch main",
                        "version 1.2.0",
                        "commit cccccccccccc",
                    ],
                ],
            ),
            (
                "a path base",
                update(ComponentKind::Base, "../base", "../other"),
                [&["source ../base"], &["source ../other"]],
            ),
            (
                "a branch and a tag of one name",
                ComponentUpdate {
                    old_ref: Some("refs/heads/release".to_owned()),
                    new_ref: Some("refs/tags/release".to_owned()),
                    ..update(ComponentKind::Skill, git, git)
                },
                [
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref branch release",
                    ],
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref tag release",
                    ],
                ],
            ),
            (
                "a base pinned by rev moving to the default branch",
                ComponentUpdate {
                    old_ref: Some("5c0d7f1fe629e23306b30ea5e950cfa14179c244".to_owned()),
                    old_revision: Some("5c0d7f1fe629e23306b30ea5e950cfa14179c244".to_owned()),
                    new_revision: Some("96608e078b2d1f0e9a7c3b5d4e6f8a0b1c2d3e4f".to_owned()),
                    ..update(ComponentKind::Base, git, git)
                },
                [
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "ref rev 5c0d7f1fe629",
                        "commit 5c0d7f1fe629",
                    ],
                    &[
                        "source https://example.test/skills//skills/tdd",
                        "commit 96608e078b2d",
                    ],
                ],
            ),
            (
                "a ref with an escape",
                ComponentUpdate {
                    new_ref: Some("refs/tags/v\u{1b}[2J".to_owned()),
                    ..update(ComponentKind::Skill, git, git)
                },
                [
                    &["source https://example.test/skills//skills/tdd"],
                    &[
                        "source https://example.test/skills//skills/tdd",
                        r"ref tag v\u{1b}[2J",
                    ],
                ],
            ),
        ];
        for (name, update, [old, new]) in rows {
            assert_eq!(
                [
                    texts(&update_fields(&update, Side::Old)),
                    texts(&update_fields(&update, Side::New))
                ],
                [old, new],
                "{name}"
            );
        }
    }
}
