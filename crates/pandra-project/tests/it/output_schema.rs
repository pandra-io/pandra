//! A step's or a check's `output-schema` file, read from the quest's directory only through links
//! that stay inside it.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use pandra_fs::EnvVars;
use pandra_package::AgentName;
use pandra_project::{GUILD_FILE, Guild, GuildError, MAX_PROJECT_FILE_BYTES, ProjectError};
use pandra_test_support::{TempDir, git_env, one_step, write_quest};

use super::quest::at;

/// The guild's one member.
const IMPLEMENTER: &str = "[members.implementer]\npath = \"implementer\"\n";

/// A repository with a guild file whose quest `q`, in `quests/q`, has a step per schema file,
/// each named after it, and the directory beside the repository.
struct SchemaTree {
    _temp: TempDir,
    repo: PathBuf,
    /// The quest's directory, which holds `schemas/`.
    quest: PathBuf,
    outside: PathBuf,
}

impl SchemaTree {
    /// Writes `text` as the quest file of `q`.
    fn write_quest(&self, text: &str) {
        let entry = write_quest(&self.repo, "q", text);
        fs::write(
            self.repo.join(GUILD_FILE),
            format!("{entry}\n{IMPLEMENTER}"),
        )
        .expect("the guild file");
    }
}

fn schema_tree(steps: &[(&str, &str)]) -> SchemaTree {
    let temp = TempDir::new();
    let root = fs::canonicalize(temp.path()).expect("a canonical temporary directory");
    let repo = root.join("repo");
    let outside = root.join("outside");
    fs::create_dir_all(repo.join(".git")).expect("the repository");
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("the repository's HEAD");
    let quest = repo.join("quests/q");
    fs::create_dir_all(quest.join("schemas")).expect("the schema directory");
    fs::create_dir_all(&outside).expect("a directory outside it");
    let mut text = String::new();
    for (name, schema) in steps {
        write!(
            text,
            "[[steps]]\nname = \"{name}\"\nmember = \"implementer\"\noutput-schema = \"{schema}\"\n\n"
        )
        .expect("write to a string");
    }
    let tree = SchemaTree {
        _temp: temp,
        repo,
        quest,
        outside,
    };
    tree.write_quest(&text);
    tree
}

/// The environment that stops the search for a repository above `repo`, at the temporary
/// directory.
fn stopping_above(repo: &Path) -> EnvVars {
    git_env(repo.parent().expect("the temporary directory"))
}

fn read_schema(repo: &Path, step: &str) -> Result<Option<(PathBuf, String)>, GuildError> {
    let guild = Guild::find(repo, &stopping_above(repo)).expect("a guild is found");
    let quest = guild.quest("q").expect("the quest");
    let step = &quest.steps[quest.step(step).expect("the step")];
    guild.read_schema(quest, step)
}

#[test]
fn a_schema_inside_the_quest_s_directory_is_read_through_links_that_stay_inside() {
    let tree = schema_tree(&[("plain", "schemas/a.json"), ("linked", "link.json")]);
    fs::write(tree.quest.join("schemas/a.json"), "{}").expect("the schema");
    symlink("schemas/a.json", tree.quest.join("link.json")).expect("the link");
    let expected = (tree.quest.join("schemas/a.json"), "{}".to_owned());
    for step in ["plain", "linked"] {
        assert_eq!(
            read_schema(&tree.repo, step).expect(step),
            Some(expected.clone()),
            "{step}"
        );
    }
}

#[test]
fn a_step_without_output_schema_has_none() {
    let tree = schema_tree(&[]);
    tree.write_quest(&one_step("a", "implementer"));
    assert_eq!(read_schema(&tree.repo, "a").expect("no schema"), None);
}

/// The places a schema link out of the quest's directory leads to: outside the repository, and
/// elsewhere in the guild's directory.
fn targets(tree: &SchemaTree) -> [(&'static str, PathBuf); 2] {
    let elsewhere = tree.repo.join("other");
    fs::create_dir_all(&elsewhere).expect("another directory of the guild");
    [
        ("outside the repository", tree.outside.join("out.json")),
        ("elsewhere in the guild", elsewhere.join("out.json")),
    ]
}

#[test]
fn a_schema_link_out_of_the_quest_s_directory_is_refused() {
    let tree = schema_tree(&[("plain", "schemas/a.json"), ("out", "schemas/out.json")]);
    for (label, target) in targets(&tree) {
        fs::write(&target, "{}").expect("the schema elsewhere");
        let link = tree.quest.join("schemas/out.json");
        let _ = fs::remove_file(&link);
        symlink(&target, &link).expect("the link");
        assert_schema_escape(read_schema(&tree.repo, "out"), &tree, label);
    }
}

fn assert_schema_escape(
    read: Result<Option<(PathBuf, String)>, GuildError>,
    tree: &SchemaTree,
    label: &str,
) {
    match read {
        Err(GuildError::SchemaEscapes(escape)) => assert_eq!(
            (
                escape.path,
                escape.quest.as_str(),
                escape.step.as_str(),
                escape.check,
                escape.key.as_str(),
                escape.location
            ),
            (
                tree.quest.join("quest.toml"),
                "q",
                "out",
                None,
                "steps[1].output-schema",
                at(6, 1)
            ),
            "{label}"
        ),
        other => panic!("{label}: the link is refused: {other:?}"),
    }
}

/// A repository whose quest `q` has one step, `plain`, with the checks `review`, whose
/// `output-schema` is `schemas/out.json`, and `inside`, whose `output-schema` is `schemas/a.json`.
fn check_schema_tree() -> SchemaTree {
    let tree = schema_tree(&[]);
    tree.write_quest(
        "[[steps]]\nname = \"plain\"\nmember = \"implementer\"\n\n\
         [[steps.checks]]\nname = \"review\"\nmember = \"implementer\"\noutput-schema = \"schemas/out.json\"\n\n\
         [[steps.checks]]\nname = \"inside\"\nmember = \"implementer\"\noutput-schema = \"schemas/a.json\"\n",
    );
    tree
}

fn read_check_schema(repo: &Path, check: usize) -> Result<Option<(PathBuf, String)>, GuildError> {
    let guild = Guild::find(repo, &stopping_above(repo)).expect("a guild is found");
    let quest = guild.quest("q").expect("the quest");
    let step = &quest.steps[0];
    guild.read_check_schema(quest, step, &step.checks[check])
}

#[test]
fn a_check_schema_inside_the_quest_s_directory_is_read() {
    let tree = check_schema_tree();
    fs::write(tree.quest.join("schemas/a.json"), "{}").expect("the schema");
    assert_eq!(
        read_check_schema(&tree.repo, 1).expect("the schema is read"),
        Some((tree.quest.join("schemas/a.json"), "{}".to_owned()))
    );
}

#[test]
fn a_check_schema_link_out_of_the_quest_s_directory_is_refused() {
    let tree = check_schema_tree();
    for (label, target) in targets(&tree) {
        fs::write(&target, "{}").expect("the schema elsewhere");
        let link = tree.quest.join("schemas/out.json");
        let _ = fs::remove_file(&link);
        symlink(&target, &link).expect("the link");
        assert_check_schema_escape(read_check_schema(&tree.repo, 0), &tree, label);
    }
}

fn assert_check_schema_escape(
    read: Result<Option<(PathBuf, String)>, GuildError>,
    tree: &SchemaTree,
    label: &str,
) {
    match read {
        Err(GuildError::SchemaEscapes(escape)) => assert_eq!(
            (
                escape.path,
                escape.quest.as_str(),
                escape.step.as_str(),
                escape.check.as_ref().map(AgentName::as_str),
                escape.key.as_str(),
                escape.location
            ),
            (
                tree.quest.join("quest.toml"),
                "q",
                "plain",
                Some("review"),
                "steps[0].checks[0].output-schema",
                at(5, 1)
            ),
            "{label}"
        ),
        other => panic!("{label}: the link is refused: {other:?}"),
    }
}

/// A missing schema path of 1,500,000 components is unreadable, found in time that grows with the
/// path: a walk back over every ancestor copied the whole path once per component.
#[test]
fn a_long_missing_schema_path_is_checked_in_time() {
    let long = format!("{}a.json", "x/".repeat(1_500_000));
    let tree = schema_tree(&[("long", &long)]);
    match read_schema(&tree.repo, "long") {
        Err(GuildError::Unreadable { .. }) => {}
        other => panic!("the long path is not read: {other:?}"),
    }
}

#[test]
fn an_overlong_schema_component_is_unreadable() {
    let long = "x".repeat(300);
    let tree = schema_tree(&[("long", &format!("schemas/{long}.json"))]);
    assert!(matches!(
        read_schema(&tree.repo, "long"),
        Err(GuildError::Unreadable { .. })
    ));
}

#[test]
fn an_overlong_schema_path_does_not_hide_an_escaping_or_dangling_link() {
    let long = "x".repeat(300);
    let tree = schema_tree(&[
        ("outside", &format!("outside/{long}.json")),
        ("dangling", &format!("dangling/{long}.json")),
    ]);
    symlink(&tree.outside, tree.quest.join("outside")).expect("an escaping link");
    symlink("missing", tree.quest.join("dangling")).expect("a dangling link");
    for step in ["outside", "dangling"] {
        assert!(
            matches!(
                read_schema(&tree.repo, step),
                Err(GuildError::SchemaEscapes(_))
            ),
            "{step}"
        );
    }
}

/// Whether an error is of the expected kind.
type ErrorIs = fn(&ProjectError) -> bool;

#[test]
fn a_schema_that_is_missing_not_a_file_or_too_large_is_unreadable() {
    let tree = schema_tree(&[
        ("missing", "schemas/missing.json"),
        ("pipe", "schemas/pipe.json"),
        ("large", "schemas/large.json"),
    ]);
    let status = Command::new("mkfifo")
        .arg(tree.quest.join("schemas/pipe.json"))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
    let large = vec![b' '; usize::try_from(MAX_PROJECT_FILE_BYTES + 1).expect("a size")];
    fs::write(tree.quest.join("schemas/large.json"), large).expect("the large schema");
    let rows: [(&str, ErrorIs); 3] = [
        ("missing", |error| matches!(error, ProjectError::Io { .. })),
        ("pipe", |error| {
            matches!(error, ProjectError::NotRegularFile { .. })
        }),
        ("large", |error| {
            matches!(error, ProjectError::TooLarge { .. })
        }),
    ];
    for (step, expected) in rows {
        match read_schema(&tree.repo, step) {
            Err(GuildError::Unreadable { path, error }) => {
                assert_eq!(
                    path,
                    tree.quest.join(format!("schemas/{step}.json")),
                    "{step}"
                );
                assert!(expected(&error), "{step}: {error:?}");
            }
            other => panic!("{step}: unreadable: {other:?}"),
        }
    }
}
