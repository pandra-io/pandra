//! Format-preserving edits of the members of `pandra-guild.toml`: the member's table changes, and
//! every other byte stays.

use std::fmt::Write as _;

use pandra_package::AgentName;
use pandra_project::{GUILD_FILE, Guild, GuildEdit, GuildFile, Source};
use pandra_protocol::{GitUrl, GitUrlInput};
use pandra_test_support::TempDir;

use crate::common::{local, oci};

fn edit(text: &str) -> GuildEdit {
    GuildEdit::open(text).expect("a TOML document")
}

fn name(text: &str) -> AgentName {
    text.parse().expect("a member name")
}

fn tagged(url: &str, path: &str, tag: &str) -> Source {
    Source::Git {
        url: GitUrl::parse(url, GitUrlInput::Definition).expect("URL"),
        path: Some(path.to_owned()),
        git_ref: Some(pandra_project::GitRef::Tag(tag.to_owned())),
    }
}

/// The edited text, checked to be a valid guild file.
fn edited(edit: &GuildEdit) -> String {
    let text = edit.to_text();
    GuildFile::parse(&text).unwrap_or_else(|errors| panic!("{text}\n{errors:?}"));
    text
}

#[test]
fn a_new_member_follows_the_last_member() {
    let mut edit = edit(
        r#"[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0"

[members.notes]
path = "agents/notes"

[quests.change]
path = "quests/change"

[profiles.empty]
"#,
    );
    edit.set_member(
        &name("docs-writer"),
        &tagged("https://github.com/acme/agents", "docs-writer", "v0.3.0"),
    );
    assert_eq!(
        edited(&edit),
        r#"[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0"

[members.notes]
path = "agents/notes"

[members.docs-writer]
git = "https://github.com/acme/agents"
path = "docs-writer"
tag = "v0.3.0"

[quests.change]
path = "quests/change"

[profiles.empty]
"#
    );
}

#[test]
fn the_first_member_goes_before_quests_and_profiles() {
    let mut edit = edit(
        r#"#:schema https://pandra.io/schemas/guild/v0.schema.json

[quests.change]
path = "quests/change"

[profiles.empty]
"#,
    );
    edit.set_member(&name("notes"), &local("agents/notes"));
    assert_eq!(
        edited(&edit),
        r#"#:schema https://pandra.io/schemas/guild/v0.schema.json

[members.notes]
path = "agents/notes"

[quests.change]
path = "quests/change"

[profiles.empty]
"#
    );
}

#[test]
fn a_new_file_gets_its_first_member() {
    let dir = TempDir::new();
    let (guild, text) = Guild::new_in(dir.path().to_owned()).expect("a new guild");
    assert_eq!(guild.path(), dir.path().join(GUILD_FILE));
    let mut edit = edit(&text);
    edit.set_member(&name("reviewer"), &oci("ghcr.io/acme/reviewer:1.2.0"));
    assert_eq!(
        edited(&edit),
        "#:schema https://pandra.io/schemas/guild/v0.schema.json\n\n[members.reviewer]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\n"
    );
}

#[test]
fn the_first_table_has_no_blank_line_above_it() {
    let mut empty = edit("");
    empty.set_member(&name("notes"), &local("agents/notes"));
    assert_eq!(
        edited(&empty),
        "[members.notes]\npath = \"agents/notes\"\n",
        "an empty file"
    );

    let mut first = edit(
        "[members.reviewer]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\n\n[members.notes]\npath = \"agents/notes\"\n",
    );
    first.remove_member(&name("reviewer"));
    assert_eq!(
        edited(&first),
        "[members.notes]\npath = \"agents/notes\"\n",
        "the first member removed"
    );
}

#[test]
fn a_member_s_source_is_replaced_where_it_is() {
    let mut edit = edit(
        r#"[members.notes]
path = "agents/notes"

# the release
[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0" # the release
preload-skills = ["review"] # first

[members.docs-writer]
git = "https://github.com/acme/agents"
path = "docs-writer"
tag = "v1" # pinned
"#,
    );
    edit.set_member(&name("reviewer"), &local("agents/reviewer"));
    edit.set_member(
        &name("docs-writer"),
        &tagged("https://github.com/acme/agents", "docs-writer", "v2"),
    );
    assert_eq!(
        edited(&edit),
        r#"[members.notes]
path = "agents/notes"

# the release
[members.reviewer]
path = "agents/reviewer"
preload-skills = ["review"] # first

[members.docs-writer]
git = "https://github.com/acme/agents"
path = "docs-writer"
tag = "v2" # pinned
"#
    );
}

/// An edit a row of `inline_members_are_edited_inline` makes, given the sources of `notes` and
/// `reviewer`.
type Act = fn(&mut GuildEdit, &Source, &Source);

/// The rows of `inline_members_are_edited_inline`: a label, the text, the edit, and the text it
/// gives.
const INLINE_ROWS: [(&str, &str, Act, &str); 17] = [
    (
        "a new entry of a members table",
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\n",
        |edit, notes, _| edit.set_member(&name("notes"), notes),
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\nnotes = { path = \"agents/notes\" }\n",
    ),
    (
        "a changed entry of a members table",
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\n",
        |edit, _, reviewer| edit.set_member(&name("reviewer"), reviewer),
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.3.0\" }\n",
    ),
    (
        "a removed entry of a members table",
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\nnotes = { path = \"agents/notes\" }\n",
        |edit, _, _| edit.remove_member(&name("reviewer")),
        "[members]\nnotes = { path = \"agents/notes\" }\n",
    ),
    (
        "a new entry of an inline members",
        "members = { reviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" } }\n",
        |edit, notes, _| edit.set_member(&name("notes"), notes),
        "members = { reviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }, notes = { path = \"agents/notes\" } }\n",
    ),
    (
        "a changed entry of an inline members",
        "members = { reviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" } }\n",
        |edit, _, reviewer| edit.set_member(&name("reviewer"), reviewer),
        "members = { reviewer = { oci = \"ghcr.io/acme/reviewer:1.3.0\" } }\n",
    ),
    (
        "a removed entry of an inline members",
        "members = { reviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }, notes = { path = \"agents/notes\" } }\n",
        |edit, _, _| edit.remove_member(&name("reviewer")),
        "members = { notes = { path = \"agents/notes\" } }\n",
    ),
    (
        "a new member after a header member that follows inline ones",
        "[members]\none = { path = \"one\" }\n\n[members.two]\npath = \"two\"\n",
        |edit, notes, _| edit.set_member(&name("notes"), notes),
        "[members]\none = { path = \"one\" }\n\n[members.two]\npath = \"two\"\n\n[members.notes]\npath = \"agents/notes\"\n",
    ),
    (
        "a comment above a removed entry",
        "[members]\n# keep this\none = { path = \"one\" }\ntwo = { path = \"two\" }\n",
        |edit, _, _| edit.remove_member(&name("one")),
        "[members]\n# keep this\ntwo = { path = \"two\" }\n",
    ),
    (
        "a comment above the last removed entry",
        "[members]\none = { path = \"one\" }\n# keep this\ntwo = { path = \"two\" }\n\n[quests.change]\npath = \"quests/change\"\n",
        |edit, _, _| edit.remove_member(&name("two")),
        "[members]\none = { path = \"one\" }\n# keep this\n\n[quests.change]\npath = \"quests/change\"\n",
    ),
    (
        "spacing of the entries already there",
        "members = { one={path=\"one\"},  two = { path = 'two' } }\n",
        |edit, notes, _| edit.set_member(&name("notes"), notes),
        "members = { one={path=\"one\"},  two = { path = 'two' }, notes = { path = \"agents/notes\" } }\n",
    ),
    (
        "a source replaced where it is",
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\", preload-skills = [\"review\"] }\n",
        |edit, notes, _| edit.set_member(&name("reviewer"), notes),
        "[members]\nreviewer = { path = \"agents/notes\", preload-skills = [\"review\"] }\n",
    ),
    (
        "a source of another kind, whose keys end the entry",
        "[members]\nreviewer = { oci = \"ghcr.io/acme/reviewer:1.2.0\" }\n",
        |edit, notes, _| edit.set_member(&name("reviewer"), notes),
        "[members]\nreviewer = { path = \"agents/notes\" }\n",
    ),
    (
        "a new member after inline ones that follow a header member",
        "[members.two]\npath = \"two\"\n\n[members]\none = { path = \"one\" }\n",
        |edit, notes, _| edit.set_member(&name("notes"), notes),
        "[members.two]\npath = \"two\"\n\n[members]\none = { path = \"one\" }\nnotes = { path = \"agents/notes\" }\n",
    ),
    (
        "a comment above a removed entry that a dotted member follows",
        "[members]\n# keep me\none = { path = \"one\" }\ntwo.path = \"two\"\n",
        |edit, _, _| edit.remove_member(&name("one")),
        "[members]\n# keep me\ntwo.path = \"two\"\n",
    ),
    (
        "a comment above the last removed entry, with a table before the members",
        "[quests.change]\npath = \"quests/change\"\n\n[members]\none = { path = \"one\" }\n# keep this\ntwo = { path = \"two\" }\n\n[profiles.empty]\n",
        |edit, _, _| edit.remove_member(&name("two")),
        "[quests.change]\npath = \"quests/change\"\n\n[members]\none = { path = \"one\" }\n# keep this\n\n[profiles.empty]\n",
    ),
    (
        "a source whose last key stays and is no longer last",
        "[members]\nwriter = { git = \"https://github.com/acme/agents\", path = \"docs-writer\" }\n",
        |edit, _, _| {
            edit.set_member(
                &name("writer"),
                &tagged("https://github.com/acme/agents", "docs-writer", "v2"),
            );
        },
        "[members]\nwriter = { git = \"https://github.com/acme/agents\", path = \"docs-writer\", tag = \"v2\" }\n",
    ),
    (
        "the spacing before a comma of a kept key",
        "[members]\nreviewer = { preload-skills = [\"review\"] , oci = \"ghcr.io/acme/reviewer:1.2.0\" }\n",
        |edit, notes, _| edit.set_member(&name("reviewer"), notes),
        "[members]\nreviewer = { preload-skills = [\"review\"] , path = \"agents/notes\" }\n",
    ),
];

#[test]
fn inline_members_are_edited_inline() {
    let notes = local("agents/notes");
    let reviewer = oci("ghcr.io/acme/reviewer:1.3.0");
    for (label, text, act, expected) in INLINE_ROWS {
        let mut edit = edit(text);
        act(&mut edit, &notes, &reviewer);
        assert_eq!(edited(&edit), expected, "{label}");
    }
}

#[test]
fn a_removed_member_leaves_the_comments_above_it() {
    let mut edit = edit(
        r#"[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0"

# Notes, kept for the release.
# Ask before removing.
[members.notes]
path = "agents/notes"

[members.docs-writer]
path = "agents/docs-writer"
"#,
    );
    edit.remove_member(&name("notes"));
    assert_eq!(
        edited(&edit),
        r#"[members.reviewer]
oci = "ghcr.io/acme/reviewer:1.2.0"

# Notes, kept for the release.
# Ask before removing.

[members.docs-writer]
path = "agents/docs-writer"
"#
    );
}

#[test]
fn an_edit_sets_aside_only_the_problems_of_its_member() {
    const PAGE: &str =
        "[members.page]\ngit = \"https://github.com/acme/agents/tree/main/editor\"\n";
    const NOTES: &str = "[members.notes]\npath = \"notes\"\n";
    // Each row: the text, the member edited, and the members it reads with that member set
    // aside, or the keys of its problems.
    // The members read and whether the member was set aside, or the keys of the problems.
    type Read = Result<(Vec<&'static str>, bool), Vec<&'static str>>;
    let rows: Vec<(&str, String, &str, Read)> = vec![
        (
            "a page in the member's git",
            format!("{PAGE}{NOTES}"),
            "page",
            Ok((vec!["notes"], true)),
        ),
        (
            "an unknown key in the member",
            format!("[members.page]\noci = \"ghcr.io/acme/page:1\"\nbrnch = \"main\"\n{NOTES}"),
            "page",
            Ok((vec!["notes"], true)),
        ),
        (
            "a profile that names the member",
            format!("{PAGE}{NOTES}[profiles.deep.members.page]\neffort = \"high\"\n"),
            "page",
            Ok((vec!["notes"], true)),
        ),
        (
            "a valid member",
            format!("[members.page]\npath = \"page\"\n{NOTES}"),
            "page",
            Ok((vec!["page", "notes"], false)),
        ),
        (
            "a member that is not a table",
            "[members]\npage = \"x\"\nnotes = { path = \"notes\" }\n".to_owned(),
            "page",
            Err(vec!["members.page"]),
        ),
        (
            "a name that is no member's",
            "[members.Page]\npath = \"page\"\n".to_owned(),
            "Page",
            Err(vec!["members.Page"]),
        ),
        (
            "another member's problem too",
            format!(
                "{PAGE}[members.notes]\ngit = \"https://github.com/acme/agents/tree/main/notes\"\n"
            ),
            "page",
            Err(vec!["members.page.git", "members.notes.git"]),
        ),
        (
            "a problem before the member's and one after it",
            format!(
                "[members.first]\ngit = \"https://github.com/acme/agents/tree/main/first\"\n{PAGE}[members.last]\ngit = \"https://github.com/acme/agents/tree/main/last\"\n"
            ),
            "page",
            Err(vec![
                "members.first.git",
                "members.page.git",
                "members.last.git",
            ]),
        ),
        (
            "a problem outside the members",
            format!("{PAGE}{NOTES}[profiles.deep.members.notes]\nmodel = \"opus\"\n"),
            "page",
            Err(vec![
                "members.page.git",
                "profiles.deep.members.notes.model",
            ]),
        ),
    ];
    for (label, text, name, expected) in rows {
        let read = GuildFile::parse_for_edit(&text, name)
            .map(|(file, set_aside)| {
                let names: Vec<String> = file
                    .members
                    .iter()
                    .map(|member| member.name.to_string())
                    .collect();
                (names, set_aside)
            })
            .map_err(|errors| {
                errors
                    .problems()
                    .iter()
                    .map(|problem| problem.key.clone())
                    .collect::<Vec<_>>()
            });
        let expected = expected
            .map(|(names, set_aside)| {
                (
                    names.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                    set_aside,
                )
            })
            .map_err(|keys| keys.into_iter().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(read, expected, "{label}");
    }
}

#[test]
fn an_edit_does_not_set_aside_a_member_once_the_key_budget_is_spent() {
    // Enough short unknown keys in the member's own table to take its keys and problems past the
    // walker's 16 MiB, in a text well under the 4 MiB Pandra reads of a guild file.
    let mut text = String::from("[members.page]\npath = \"page\"\n");
    for index in 0..120_000 {
        writeln!(text, "k{index} = 1").expect("a string takes every write");
    }
    assert!(text.len() < 4 * 1024 * 1024, "{} bytes", text.len());

    let errors = GuildFile::parse_for_edit(&text, "page").expect_err("the budget is spent");

    assert!(
        errors.problems().iter().any(|problem| problem
            .to_string()
            .contains("so the file is read no further")),
        "{errors}"
    );
}

#[test]
fn an_edit_does_not_set_aside_a_member_whose_last_key_spends_the_key_budget() {
    // Short unknown keys that take most of the walker's 16 MiB, then a long unknown key whose
    // name the budget still takes and whose problem it does not, so the budget runs out at the
    // file's last problem and no problem after it is counted.
    let mut text = String::from("[members.page]\npath = \"page\"\n");
    for index in 0..72_000 {
        writeln!(text, "k{index} = 1").expect("a string takes every write");
    }
    let long = "x".repeat(3 * 1024 * 1024);
    writeln!(text, "{long} = 1").expect("a string takes every write");
    assert!(text.len() < 4 * 1024 * 1024, "{} bytes", text.len());

    let errors = GuildFile::parse_for_edit(&text, "page").expect_err("the budget is spent");

    let spent: Vec<&str> = errors
        .problems()
        .iter()
        .filter(|problem| {
            problem
                .to_string()
                .contains("so the file is read no further")
        })
        .map(|problem| problem.key.as_str())
        .collect();
    assert!(
        spent == [format!("members.page.{long}")],
        "the budget runs out at the long key's problem"
    );
}
