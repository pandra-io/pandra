//! `pandra-guild.lock`: its entries, how it is compared with the guild file, and how a lock of the
//! guild plans its pins.

use pandra_package::AgentName;
use pandra_project::{
    BasePlan, GuildChangeKind, GuildLock, GuildLockChange, GuildUpgrade, guild_staleness,
    plan_guild_lock,
};
use pandra_protocol::IssueCode;

use crate::guild::parse;

const DIGEST: &str = "sha256:4f2a000000000000000000000000000000000000000000000000000000000001";
const REVISION: &str = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d";

/// The lockfile of the guild specification's example, with real pins.
fn spec_lock() -> String {
    format!(
        r#"version = 1

[[member]]
name = "reviewer"
oci = "ghcr.io/acme/reviewer:1.2.0"
digest = "{DIGEST}"

[[member]]
name = "docs-writer"
git = "https://github.com/acme/agents"
path = "docs-writer"
tag = "v0.3.0"
revision = "{REVISION}"
digest = "{DIGEST}"
"#
    )
}

fn lock(text: &str) -> GuildLock {
    GuildLock::parse(text).expect("a valid guild lockfile")
}

/// An entry that pins `source_keys` (one key per line) under `name`; `revision` goes with Git.
fn entry(name: &str, source_keys: &str) -> String {
    let revision = if source_keys.starts_with("git") {
        format!("revision = \"{REVISION}\"\n")
    } else {
        String::new()
    };
    format!("\n[[member]]\nname = \"{name}\"\n{source_keys}\n{revision}digest = \"{DIGEST}\"\n")
}

#[test]
fn guild_lock_round_trips() {
    let text = spec_lock();
    let lock = lock(&text);
    let names: Vec<&str> = lock.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["reviewer", "docs-writer"]);
    assert_eq!(lock.to_text(), text);
}

#[test]
fn inline_lock_entries_are_read() {
    let text = format!(
        "version = 1\nmember = [\n  {{ name = \"reviewer\", oci = \"ghcr.io/acme/reviewer:1.2.0\", digest = \"{DIGEST}\" }},\n  {{ name = \"docs-writer\", git = \"https://github.com/acme/agents\", path = \"docs-writer\", tag = \"v0.3.0\", revision = \"{REVISION}\", digest = \"{DIGEST}\" }},\n]\n"
    );
    assert_eq!(lock(&text).to_text(), spec_lock());
}

/// The guild lockfile ignores keys it does not know, and reads no version but its own, though
/// this build reads `pandra.lock` at version 0.
#[test]
fn a_guild_lockfile_ignores_unknown_keys() {
    let text = spec_lock()
        .replacen("version = 1\n", "version = 1\nfuture = 1\n", 1)
        .replacen("[[member]]\n", "[[member]]\nsize = 1\n", 1);
    assert_eq!(lock(&text).to_text(), spec_lock());

    let older = spec_lock().replacen("version = 1\n", "version = 0\n", 1);
    let errors = GuildLock::parse(&older).expect_err("version 0");
    let [problem] = errors.problems() else {
        panic!("one problem: {errors:?}");
    };
    assert_eq!(
        (problem.key.as_str(), problem.kind.code()),
        ("version", IssueCode::ValueInvalid),
        "{problem}"
    );
}

/// What a guild's entry adds to `[base]`'s; the entry's own rules are `lockfile.rs`'s rows.
#[test]
fn guild_lock_problems() {
    let reviewer = entry("reviewer", "oci = \"ghcr.io/acme/reviewer:1\"");
    let rows: [(&str, String, &str, IssueCode); 4] = [
        (
            "an entry without a name",
            format!(
                "version = 1\n{}",
                reviewer.replace("name = \"reviewer\"\n", "")
            ),
            "member[0].name",
            IssueCode::KeyMissing,
        ),
        (
            "two entries with one name",
            format!("version = 1\n{reviewer}{reviewer}"),
            "member[1].name",
            IssueCode::ValueInvalid,
        ),
        (
            "no version",
            reviewer.clone(),
            "version",
            IssueCode::KeyMissing,
        ),
        (
            "a name that is no member name",
            format!(
                "version = 1\n{}",
                reviewer.replace("\"reviewer\"", "\"Reviewer\"")
            ),
            "member[0].name",
            IssueCode::ValueInvalid,
        ),
    ];
    for (label, text, key, code) in rows {
        let errors = GuildLock::parse(&text).expect_err(label);
        let [problem] = errors.problems() else {
            panic!("{label}: one problem: {errors:?}");
        };
        assert_eq!(
            (problem.key.as_str(), problem.kind.code()),
            (key, code),
            "{label}: {problem}"
        );
    }
}

fn changes(rows: &[(&str, GuildChangeKind)]) -> Vec<GuildLockChange> {
    rows.iter()
        .map(|(member, kind)| GuildLockChange {
            member: member.parse().expect("a member name"),
            kind: kind.clone(),
        })
        .collect()
}

#[test]
fn guild_staleness_rows() {
    let oci_member = "[members.r]\noci = \"ghcr.io/acme/r:1\"\n";
    let oci_entry = entry("r", "oci = \"ghcr.io/acme/r:1\"");
    let git_member =
        "[members.d]\ngit = \"https://github.com/acme/agents\"\npath = \"d\"\ntag = \"v1\"\n";
    let git_entry = entry(
        "d",
        "git = \"https://github.com/acme/agents\"\npath = \"d\"\ntag = \"v1\"",
    );
    let fresh = format!("version = 1\n{oci_entry}{git_entry}");
    let both = format!("{oci_member}{git_member}");
    let rows: [(&str, String, Option<String>, Vec<GuildLockChange>); 10] = [
        (
            "a fresh lock",
            both.clone(),
            Some(fresh.clone()),
            Vec::new(),
        ),
        (
            "a Git tag edited",
            both.replace("tag = \"v1\"", "tag = \"v2\""),
            Some(fresh.clone()),
            changes(&[("d", guild_changed("tag", "v2", "v1"))]),
        ),
        (
            "an OCI tag edited",
            both.replace("r:1", "r:2"),
            Some(fresh.clone()),
            changes(&[(
                "r",
                guild_changed("oci", "ghcr.io/acme/r:2", "ghcr.io/acme/r:1"),
            )]),
        ),
        (
            "a registry changed under the same tag",
            both.replace("ghcr.io/acme/r:1", "quay.io/acme/r:1"),
            Some(fresh.clone()),
            changes(&[
                ("r", GuildChangeKind::Removed),
                ("r", GuildChangeKind::Added),
            ]),
        ),
        (
            "a Git path changed",
            both.replace("path = \"d\"", "path = \"e\""),
            Some(fresh.clone()),
            changes(&[
                ("d", GuildChangeKind::Removed),
                ("d", GuildChangeKind::Added),
            ]),
        ),
        (
            "a kind changed from oci to git",
            format!("[members.r]\ngit = \"https://github.com/acme/r\"\n{git_member}"),
            Some(fresh.clone()),
            changes(&[
                ("r", GuildChangeKind::Removed),
                ("r", GuildChangeKind::Added),
            ]),
        ),
        (
            "a member added",
            format!("{both}[members.n]\noci = \"ghcr.io/acme/n:1\"\n"),
            Some(fresh.clone()),
            changes(&[("n", GuildChangeKind::Added)]),
        ),
        (
            "a member removed",
            git_member.to_owned(),
            Some(fresh.clone()),
            changes(&[("r", GuildChangeKind::Removed)]),
        ),
        (
            "a remote member made local",
            format!("[members.r]\npath = \"r\"\n{git_member}"),
            Some(fresh),
            changes(&[("r", GuildChangeKind::Removed)]),
        ),
        (
            "a remote member without a lockfile",
            oci_member.to_owned(),
            None,
            changes(&[("r", GuildChangeKind::Added)]),
        ),
    ];
    for (label, guild, lock_text, expected) in rows {
        let lock = lock_text.as_deref().map(lock);
        let staleness = guild_staleness(&parse(&guild), lock.as_ref());
        assert_eq!(staleness.changes, expected, "{label}");
        assert!(staleness.requires_lockfile, "{label}");
    }
    let only_local = guild_staleness(&parse("[members.notes]\npath = \"notes\"\n"), None);
    assert!(!only_local.requires_lockfile && !only_local.is_stale());
}

#[test]
fn plan_keeps_resolves_and_removes() {
    let pinned = format!("ghcr.io/acme/p:1@{DIGEST}");
    let guild = parse(&format!(
        "[members.kept]\noci = \"ghcr.io/acme/kept:1\"\n\
         [members.steady]\noci = \"ghcr.io/acme/steady:1\"\n\
         [members.edited]\ngit = \"https://github.com/acme/agents\"\ntag = \"v2\"\n\
         [members.new]\noci = \"ghcr.io/acme/new:1\"\n\
         [members.pinned]\noci = \"{pinned}\"\n\
         [members.notes]\npath = \"notes\"\n"
    ));
    let lock = lock(&format!(
        "version = 1\n{}{}{}{}{}",
        entry("kept", "oci = \"ghcr.io/acme/kept:1\""),
        entry("steady", "oci = \"ghcr.io/acme/steady:1\""),
        entry(
            "edited",
            "git = \"https://github.com/acme/agents\"\ntag = \"v1\""
        ),
        entry("pinned", &format!("oci = \"{pinned}\"")),
        entry("gone", "oci = \"ghcr.io/acme/gone:1\""),
    ));
    let upgrade_of = |name: &str| Some(GuildUpgrade::Member(name.parse().expect("a member name")));
    let (keep, resolve, absent) = (BasePlan::Keep, BasePlan::Resolve, BasePlan::Absent);
    let rows: [(&str, Option<GuildUpgrade>, [BasePlan; 6]); 4] = [
        (
            "no upgrade",
            None,
            [keep, keep, resolve, resolve, keep, absent],
        ),
        (
            "one member upgraded",
            upgrade_of("kept"),
            [resolve, keep, resolve, resolve, keep, absent],
        ),
        (
            "every member upgraded",
            Some(GuildUpgrade::All),
            [resolve, resolve, resolve, resolve, keep, absent],
        ),
        (
            "a digest upgraded",
            upgrade_of("pinned"),
            [keep, keep, resolve, resolve, keep, absent],
        ),
    ];
    let names = ["kept", "steady", "edited", "new", "pinned", "notes"];
    for (label, upgrade, expected) in rows {
        let plan = plan_guild_lock(&guild, Some(&lock), upgrade.as_ref());
        let planned: Vec<(&str, BasePlan)> = plan
            .members
            .iter()
            .map(|member| (member.name.as_str(), member.plan))
            .collect();
        assert_eq!(
            planned,
            names.into_iter().zip(expected).collect::<Vec<_>>(),
            "{label}"
        );
        let removed: Vec<&str> = plan.removed.iter().map(AgentName::as_str).collect();
        assert_eq!(removed, ["gone"], "{label}");
    }
}

/// A member's change in `field`, from `locked` to `declared`.
fn guild_changed(field: &'static str, declared: &str, locked: &str) -> GuildChangeKind {
    GuildChangeKind::Changed {
        field,
        declared: Some(declared.to_owned()),
        locked: Some(locked.to_owned()),
    }
}
