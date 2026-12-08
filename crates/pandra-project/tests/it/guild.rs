//! `pandra-guild.toml` and `pandra-guild.lock`: their members and pins, read from a repository
//! anyone may write.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::process::Command;

use pandra_package::SkillRef;
use pandra_project::{
    Exclusions, GUILD_FILE, GUILD_LOCKFILE, GitRef, Guild, GuildEntry, GuildError, GuildFile,
    Location, MAX_PROJECT_FILE_BYTES, Member, ProjectError, Source,
};
use pandra_protocol::{GitUrl, GitUrlInput, IssueCode};
use pandra_test_support::skip_as_root;

use crate::common::{GuildTree, at, local, mkdir, oci, write};

/// The example of the guild file specification.
const SPEC_GUILD: &str = r#"#:schema https://pandra.io/schemas/guild/v0.schema.json

[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0"

[members.docs-writer]
git = "https://github.com/acme/agents"
path = "docs-writer"
tag = "v0.3.0"

[members.release-notes]
path = "agents/release-notes"
"#;

fn member(name: &str, source: Source, location: Location) -> Member {
    Member {
        name: name.parse().expect("a member name"),
        source,
        preload_skills: None,
        location,
    }
}

pub(crate) fn parse(text: &str) -> GuildFile {
    GuildFile::parse(text).expect("a valid guild file")
}

#[test]
fn members_of_each_kind_are_read() {
    let guild = parse(SPEC_GUILD);
    let docs_writer = Source::Git {
        url: GitUrl::parse("https://github.com/acme/agents", GitUrlInput::Definition)
            .expect("a Git URL"),
        path: Some("docs-writer".to_owned()),
        git_ref: Some(GitRef::Tag("v0.3.0".to_owned())),
    };
    assert_eq!(
        guild.members,
        [
            member("reviewer", oci("ghcr.io/acme/reviewer:1.2.0"), at(3, 1)),
            member("docs-writer", docs_writer, at(6, 1)),
            member("release-notes", local("agents/release-notes"), at(11, 1)),
        ]
    );
}

#[test]
fn inline_member_tables_are_read() {
    let guild = parse(
        "members.reviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\nmembers.notes = { path = \"notes\" }\n",
    );
    let names: Vec<(&str, &Source)> = guild
        .members
        .iter()
        .map(|member| (member.name.as_str(), &member.source))
        .collect();
    assert_eq!(
        names,
        [
            ("reviewer", &oci("ghcr.io/acme/reviewer:1.2.0")),
            ("notes", &local("notes")),
        ]
    );
}

#[test]
fn the_guilds_own_directory_is_a_member() {
    let guild = parse("[members.self]\npath = \".\"\n");
    assert_eq!(guild.members, [member("self", local("."), at(1, 1))]);
}

#[test]
fn a_member_takes_preload_skills() {
    let rows = [
        (
            "under a header",
            "[members.notes]\npath = \"notes\"\n\npreload-skills = [\"review\", \"acme:simplify\"]\n",
            4,
        ),
        (
            "inline",
            "\nmembers.notes = { path = \"notes\", preload-skills = [\"review\", \"acme:simplify\"] }\n",
            2,
        ),
    ];
    let skills: Vec<SkillRef> = ["review", "acme:simplify"]
        .map(|name| name.parse().expect("a skill name"))
        .into();
    for (label, text, line) in rows {
        let guild = parse(text);
        let preload = guild.members[0].preload_skills.as_ref().expect(label);
        assert_eq!(
            (&preload.names, preload.location.line),
            (&skills, line),
            "{label}"
        );
    }
}

/// A name as long as a key may be, over many invalid entries, gives the name's one problem:
/// walking its table would copy the name into a problem for each entry.
#[test]
fn a_long_invalid_member_name_is_not_walked() {
    let long = format!("R{}", "r".repeat(4096));
    let text = format!(
        "[members.{long}]\npreload-skills = [{}]\n",
        ["1"; 1000].join(", ")
    );
    let errors = GuildFile::parse(&text).expect_err("an invalid name");
    let keys: Vec<(&str, IssueCode)> = errors
        .problems()
        .iter()
        .map(|problem| (problem.key.as_str(), problem.kind.code()))
        .collect();
    assert_eq!(
        keys,
        [(format!("members.{long}").as_str(), IssueCode::ValueInvalid)]
    );
}

#[test]
fn a_long_member_preload_list_is_read_in_time() {
    let names: Vec<String> = (0..200_000).map(|i| format!("\"s{i}\"")).collect();
    let text = format!(
        "[members.notes]\npath = \"notes\"\npreload-skills = [{}]\n",
        names.join(",")
    );
    let guild = parse(&text);
    assert!(matches!(
        &guild.members[0].preload_skills,
        Some(Exclusions { names, .. }) if names.len() == 200_000
    ));
}

/// What the guild's parser decides itself; the source rules it shares with `[base]` are
/// `definition.rs`'s rows.
#[test]
fn member_problems() {
    let rows: [(&str, &str, &str, u32, IssueCode); 11] = [
        (
            "a harness",
            "[members.reviewer]\noci = \"ghcr.io/acme/reviewer:1\"\nharness = \"codex\"\n",
            "members.reviewer.harness",
            3,
            IssueCode::KeyUnknown,
        ),
        (
            "an archive",
            "[members.notes]\nurl = \"https://example.com/a.tar.gz\"\n",
            "members.notes.url",
            2,
            IssueCode::ValueInvalid,
        ),
        (
            "no source",
            "\n[members.notes]\n",
            "members.notes",
            2,
            IssueCode::ValueInvalid,
        ),
        (
            "a path out of the directory",
            "[members.notes]\npath = \"agents/../../x\"\n",
            "members.notes.path",
            2,
            IssueCode::ValueInvalid,
        ),
        (
            "a name in upper case",
            "[members.Reviewer]\npath = \"reviewer\"\n",
            "members.Reviewer",
            1,
            IssueCode::ValueInvalid,
        ),
        (
            "a table under an invalid name, not walked",
            "[members.Reviewer]\nharness = \"codex\"\n",
            "members.Reviewer",
            1,
            IssueCode::ValueInvalid,
        ),
        (
            "another table",
            "[members.notes]\npath = \"notes\"\n\n[defaults]\nharness = \"codex\"\n",
            "defaults",
            4,
            IssueCode::KeyUnknown,
        ),
        (
            "a preload with a space",
            "[members.notes]\npath = \"notes\"\npreload-skills = [\"a b\"]\n",
            "members.notes.preload-skills[0]",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a preload with an empty name",
            "[members.notes]\npath = \"notes\"\npreload-skills = [\"ns:\"]\n",
            "members.notes.preload-skills[0]",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a skill preloaded by its bare and its qualified name",
            "[members.notes]\npath = \"notes\"\npreload-skills = [\"review\",\n  \"acme:review\"]\n",
            "members.notes.preload-skills[1]",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a member that is no table",
            "[members]\nnotes = \"notes\"\n",
            "members.notes",
            2,
            IssueCode::ValueInvalid,
        ),
    ];
    for (label, text, key, line, code) in rows {
        let errors = GuildFile::parse(text).expect_err(label);
        let [problem] = errors.problems() else {
            panic!("{label}: one problem: {errors:?}");
        };
        assert_eq!(
            (
                problem.key.as_str(),
                problem.location.line,
                problem.kind.code()
            ),
            (key, line, code),
            "{label}: {problem}"
        );
    }
}

fn tree() -> GuildTree {
    GuildTree::new()
}

#[test]
fn nearest_guild_from_a_subdirectory() {
    let tree = tree();
    // The farther guild file is invalid, so taking it fails the search.
    write(&tree.repo.join(GUILD_FILE), "not a guild file");
    let nearest = tree.repo.join("b");
    write(
        &nearest.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    let start = mkdir(&nearest.join("c/d"));
    let guild = tree.find(&start);
    assert_eq!(guild.dir(), nearest);
    assert_eq!(guild.file().members.len(), 1);
}

#[test]
fn a_start_through_a_link_finds_the_canonical_guild() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    mkdir(&tree.repo.join("notes"));
    let link = tree.outside.join("repo-link");
    symlink(&tree.repo, &link).expect("the link");
    let guild = tree.find(&link);
    assert_eq!(guild.dir(), tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert_eq!(
        guild.project_dir(notes).expect("inside"),
        Some(tree.repo.join("notes"))
    );
}

#[test]
fn search_stops_at_a_git_file() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    let submodule = mkdir(&tree.repo.join("sub"));
    write(&submodule.join(".git"), "gitdir: ../.git/modules/sub\n");
    let start = mkdir(&submodule.join("x"));
    assert_eq!(tree.searched(&start), [start.clone(), submodule]);
}

#[test]
fn outside_a_repository_only_the_current_directory() {
    let tree = tree();
    write(
        &tree.outside.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    let start = mkdir(&tree.outside.join("x"));
    assert_eq!(tree.searched(&start), [start]);
}

#[test]
fn guild_file_over_the_bound_is_refused() {
    let tree = tree();
    let path = tree.repo.join(GUILD_FILE);
    let size = usize::try_from(MAX_PROJECT_FILE_BYTES + 1).expect("the bound fits a usize");
    write(&path, &"#".repeat(size));
    assert!(
        matches!(
            Guild::find(&tree.repo, &tree.env),
            Err(GuildError::Unreadable { path: found, error: ProjectError::TooLarge { .. } })
                if found == path
        ),
        "a guild file one byte over the bound is refused"
    );
}

#[test]
fn locate_finds_the_guild_without_reading_it() {
    let tree = tree();
    write(&tree.repo.join(GUILD_FILE), "not a guild file");
    let start = mkdir(&tree.repo.join("a/b"));
    assert!(
        matches!(
            Guild::find(&start, &tree.env),
            Err(GuildError::Invalid { .. })
        ),
        "find parses the file"
    );
    assert_eq!(
        Guild::locate(&start, &tree.env).expect("located"),
        tree.repo
    );
}

#[test]
fn locate_reads_no_byte_of_the_guild_file() {
    let size = usize::try_from(MAX_PROJECT_FILE_BYTES + 1).expect("the bound fits a usize");
    for (name, bytes) in [
        ("not UTF-8", vec![0xff, 0xfe]),
        ("over the bound", vec![b'#'; size]),
    ] {
        let tree = tree();
        fs::write(tree.repo.join(GUILD_FILE), bytes).expect("the guild file");
        assert!(
            matches!(
                Guild::find(&tree.repo, &tree.env),
                Err(GuildError::Unreadable { .. })
            ),
            "{name}: find reads the file"
        );
        assert_eq!(
            Guild::locate(&tree.repo, &tree.env).expect("located"),
            tree.repo,
            "{name}"
        );
    }
}

#[test]
fn locate_takes_no_directory_or_fifo_for_a_guild_file() {
    let directory = tree();
    mkdir(&directory.repo.join(GUILD_FILE));
    let fifo = tree();
    let status = Command::new("mkfifo")
        .arg(fifo.repo.join(GUILD_FILE))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
    for (name, tree) in [("a directory", directory), ("a FIFO", fifo)] {
        let path = tree.repo.join(GUILD_FILE);
        assert!(
            matches!(
                Guild::locate(&tree.repo, &tree.env),
                Err(GuildError::Unreadable { path: found, error: ProjectError::NotRegularFile { .. } })
                    if found == path
            ),
            "{name} is not a guild file"
        );
    }
}

#[test]
fn guild_lock_over_the_bound_is_refused() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    let path = tree.repo.join(GUILD_LOCKFILE);
    let size = usize::try_from(MAX_PROJECT_FILE_BYTES + 1).expect("the bound fits a usize");
    write(&path, &"#".repeat(size));
    assert!(
        matches!(
            tree.find(&tree.repo).read_lock(),
            Err(GuildError::Unreadable { path: found, error: ProjectError::TooLarge { .. } })
                if found == path
        ),
        "a lockfile one byte over the bound is refused"
    );
}

#[test]
fn a_member_whose_links_loop_is_refused() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"agents\"\n",
    );
    symlink("agents", tree.repo.join("agents")).expect("the link");
    let guild = tree.find(&tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert!(
        matches!(guild.project_dir(notes), Err(GuildError::Escapes { .. })),
        "a link that cannot be resolved is not passed on"
    );
}

#[test]
fn a_member_through_a_dangling_link_is_refused() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"agents/notes\"\n",
    );
    symlink(tree.outside.join("later"), tree.repo.join("agents")).expect("the link");
    let guild = tree.find(&tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert!(
        matches!(guild.project_dir(notes), Err(GuildError::Escapes { .. })),
        "a link whose target may appear later is not passed on"
    );
}

#[test]
fn a_member_behind_a_directory_that_cannot_be_searched_is_refused() {
    if skip_as_root() {
        return;
    }
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"locked/notes\"\n",
    );
    let locked = mkdir(&tree.repo.join("locked"));
    symlink(&tree.outside, locked.join("notes")).expect("the link");
    // Without search permission, the link out in it cannot be seen, nor told from a missing path.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("the mode");
    let guild = tree.find(&tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert!(
        matches!(guild.project_dir(notes), Err(GuildError::Escapes { .. })),
        "a path whose links cannot be resolved is not passed on"
    );
}

#[test]
fn a_missing_member_behind_a_link_is_passed_on_only_when_the_link_stays_inside() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.inside]\npath = \"agents/notes\"\n\n[members.out]\npath = \"away/notes\"\n\n[members.deep]\npath = \"agents/hop/notes\"\n",
    );
    mkdir(&tree.repo.join("real"));
    symlink("real", tree.repo.join("agents")).expect("the link inside");
    // Relative, so a check of absolute targets alone does not refuse it.
    symlink("../outside", tree.repo.join("away")).expect("the link out");
    // Past a link inside, a second link leads out through the first link out.
    symlink("../away", tree.repo.join("real/hop")).expect("the link out deeper");
    let guild = tree.find(&tree.repo);
    let inside = guild.file().member("inside").expect("the member");
    assert_eq!(
        guild.project_dir(inside).expect("a link that stays inside"),
        Some(tree.repo.join("agents/notes"))
    );
    let out = guild.file().member("out").expect("the member");
    assert!(
        matches!(guild.project_dir(out), Err(GuildError::Escapes { .. })),
        "a link to a directory outside is refused though the member is missing"
    );
    let deep = guild.file().member("deep").expect("the member");
    assert!(
        matches!(guild.project_dir(deep), Err(GuildError::Escapes { .. })),
        "a link past a link inside, through another link out, is refused"
    );
}

#[test]
fn a_broken_lock_is_read_only_on_demand() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    write(&tree.repo.join(GUILD_LOCKFILE), "version = ");
    let guild = tree.find(&tree.repo);
    assert!(
        matches!(guild.read_lock(), Err(GuildError::Lockfile { path, .. }) if path == tree.repo.join(GUILD_LOCKFILE))
    );
}

#[test]
fn path_member_through_a_link_is_refused() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.inside]\npath = \"inside\"\n\n[members.notes]\npath = \"agents\"\n",
    );
    mkdir(&tree.repo.join("inside"));
    symlink(&tree.outside, tree.repo.join("agents")).expect("the link");
    let guild = tree.find(&tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    let error = guild.project_dir(notes).expect_err("the link is refused");
    let message = error.to_string();
    assert!(
        message.ends_with(":4:1: the member `notes` leads out of the guild's directory"),
        "{message}"
    );
    match error {
        GuildError::Escapes {
            path,
            entry,
            location,
        } => assert_eq!(
            (path, entry, location.line),
            (
                tree.repo.join(GUILD_FILE),
                GuildEntry::Member("notes".parse().expect("a name")),
                4
            )
        ),
        other => panic!("the link is refused: {other:?}"),
    }
    let inside = guild.file().member("inside").expect("the member");
    assert_eq!(
        guild.project_dir(inside).expect("inside"),
        Some(tree.repo.join("inside"))
    );
}

#[test]
fn guild_file_link_keeps_its_directory() {
    let tree = tree();
    write(
        &tree.outside.join("guild.toml"),
        "[members.notes]\npath = \"notes\"\n",
    );
    mkdir(&tree.outside.join("notes"));
    mkdir(&tree.repo.join("notes"));
    symlink(tree.outside.join("guild.toml"), tree.repo.join(GUILD_FILE)).expect("the link");
    let guild = tree.find(&tree.repo);
    assert_eq!(guild.dir(), tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert_eq!(
        guild.project_dir(notes).expect("the member's directory"),
        Some(tree.repo.join("notes"))
    );
}

#[test]
fn missing_member_directory_is_passed_on() {
    let tree = tree();
    write(
        &tree.repo.join(GUILD_FILE),
        "[members.notes]\npath = \"missing\"\n",
    );
    let guild = tree.find(&tree.repo);
    let notes = guild.file().member("notes").expect("the member");
    assert_eq!(
        guild
            .project_dir(notes)
            .expect("a missing directory cannot escape"),
        Some(tree.repo.join("missing"))
    );
}

#[test]
fn open_reads_only_its_directory() {
    let tree = tree();
    // The parent's guild file is invalid, so a search that went up would fail on it.
    write(&tree.repo.join(GUILD_FILE), "not a guild file");
    let with = tree.repo.join("with");
    write(
        &with.join(GUILD_FILE),
        "[members.notes]\npath = \"notes\"\n",
    );
    let guild = Guild::open(&with).expect("the guild file in the directory");
    assert_eq!(guild.dir(), with);
    assert_eq!(guild.file().members.len(), 1);
    let without = mkdir(&tree.repo.join("without"));
    assert!(
        matches!(
            Guild::open(&without),
            Err(GuildError::NotFound { searched }) if searched == [without.clone()]
        ),
        "a directory without a guild file"
    );
    let missing = tree.repo.join("missing");
    assert!(
        matches!(
            Guild::open(&missing),
            Err(GuildError::NotFound { searched }) if searched == [missing.clone()]
        ),
        "a directory that is gone"
    );
    let looped = tree.repo.join("looped");
    symlink(&looped, &looped).expect("a link to itself");
    assert!(
        matches!(
            Guild::open(&looped),
            Err(GuildError::Unreadable { path, .. }) if path == looped
        ),
        "a directory that cannot be resolved"
    );
}

#[test]
fn a_browser_page_member_names_the_keys() {
    let errors = GuildFile::parse(
        "[members.hello-world]\ngit = \"https://github.com/pandra-io/pandra/tree/main/examples/hello-world\"\n",
    )
    .expect_err("a browser page is no repository");
    let [problem] = errors.problems() else {
        panic!("one problem: {errors:?}");
    };
    assert_eq!(
        problem.to_string(),
        "2:7: `members.hello-world.git`: is a page a browser shows, not a repository: write `git = \"https://github.com/pandra-io/pandra\"` with the ref in `tag`, `branch`, or `rev` and the directory in `path`, such as `branch = \"main\"` and `path = \"examples/hello-world\"`"
    );
}
