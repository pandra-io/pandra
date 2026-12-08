//! Quest files: the `[quests.<name>]` tables of `pandra-guild.toml` that name them, and reading
//! each quest from the directory its table names.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use pandra_project::{
    GUILD_FILE, GUILD_LOCKFILE, Guild, GuildEntry, GuildError, GuildFile, ProjectError,
};
use pandra_protocol::IssueCode;
use pandra_test_support::one_step;

use crate::common::{GuildTree, write};

/// The member the guild files below declare, after their quests.
const IMPLEMENTER: &str = "\n[members.implementer]\npath = \"implementer\"\n";

/// The problems a row expects: each one's key, line, and code, and a text of its message.
type Expected<'a> = &'a [(&'a str, u32, IssueCode, &'a str)];

#[test]
fn quest_entry_problems() {
    let rows: [(&str, &str, Expected<'_>); 7] = [
        (
            "steps without path",
            "[quests.q]\nsteps = []\n",
            &[
                ("quests.q.path", 1, IssueCode::KeyMissing, "path"),
                (
                    "quests.q.steps",
                    2,
                    IssueCode::ValueInvalid,
                    "`quests/q/quest.toml`",
                ),
            ],
        ),
        (
            "description beside a path",
            "[quests.q]\npath = \"flows/q\"\ndescription = \"d\"\n",
            &[(
                "quests.q.description",
                3,
                IssueCode::ValueInvalid,
                "`flows/q/quest.toml`",
            )],
        ),
        (
            "a path with an escape character",
            "[quests.q]\npath = \"f\\u001b[2J\"\nsteps = []\n",
            &[(
                "quests.q.steps",
                3,
                IssueCode::ValueInvalid,
                "`f\\u{1b}[2J/quest.toml`",
            )],
        ),
        (
            "an unknown key",
            "[quests.q]\npath = \"q\"\nsummary = \"x\"\n",
            &[("quests.q.summary", 3, IssueCode::KeyUnknown, "summary")],
        ),
        (
            "an empty path",
            "[quests.q]\npath = \"\"\n",
            &[("quests.q.path", 2, IssueCode::ValueInvalid, "without `..`")],
        ),
        (
            "an absolute path",
            "[quests.q]\npath = \"/abs\"\n",
            &[("quests.q.path", 2, IssueCode::ValueInvalid, "without `..`")],
        ),
        (
            "a path with a .. segment",
            "[quests.q]\npath = \"a/../b\"\n",
            &[("quests.q.path", 2, IssueCode::ValueInvalid, "without `..`")],
        ),
    ];
    for (label, text, expected) in rows {
        let errors =
            GuildFile::parse(&format!("{text}{IMPLEMENTER}")).expect_err("an invalid quest table");
        let found: Vec<(&str, u32, IssueCode)> = errors
            .problems()
            .iter()
            .map(|problem| {
                (
                    problem.key.as_str(),
                    problem.location.line,
                    problem.kind.code(),
                )
            })
            .collect();
        let wanted: Vec<(&str, u32, IssueCode)> = expected
            .iter()
            .map(|(key, line, code, _)| (*key, *line, *code))
            .collect();
        assert_eq!(found, wanted, "{label}");
        for (problem, (_, _, _, text)) in errors.problems().iter().zip(expected) {
            let message = problem.to_string();
            assert!(message.contains(text), "{label}: {message}");
            assert!(!message.contains('\u{1b}'), "{label}: {message:?}");
        }
    }
}

/// The move message names `path = "<dir>"` when the table has none, so the author can copy it.
#[test]
fn the_move_message_says_to_name_the_directory() {
    let errors = GuildFile::parse(&format!("[quests.q]\nsteps = []\n{IMPLEMENTER}"))
        .expect_err("steps in the guild file");
    let message = errors
        .problems()
        .iter()
        .find(|problem| problem.key == "quests.q.steps")
        .expect("a problem at steps")
        .to_string();
    assert!(
        message.contains("without the `quests.q.` prefix")
            && message.contains("path = \"quests/q\""),
        "{message}"
    );
}

#[test]
fn an_invalid_quest_name_above_many_keys_is_reported_once() {
    let name = format!("{}!", "x".repeat(64 * 1024));
    let keys = (0..1_000).fold(String::new(), |mut text, index| {
        writeln!(text, "k{index} = 1").expect("writing to a string");
        text
    });
    let text = format!("[quests.\"{name}\"]\n{keys}{IMPLEMENTER}");
    let errors = GuildFile::parse(&text).expect_err("an invalid quest name");
    let [problem] = errors.problems() else {
        panic!("one problem: {} of them", errors.problems().len());
    };
    assert_eq!(
        (problem.location.line, problem.kind.code()),
        (1, IssueCode::ValueInvalid)
    );
}

#[test]
fn quest_entries_read_both_table_forms_in_file_order() {
    let standard = "[quests.b]\npath = \"flows/b\"\n\n[quests.a]\npath = \"flows/a\"\n";
    let inline = "[quests]\nb = { path = \"flows/b\" }\na.path = \"flows/a\"\n";
    let entries = |text: &str| -> Vec<(String, String)> {
        GuildFile::parse(&format!("{text}{IMPLEMENTER}"))
            .expect("a valid guild file")
            .quests
            .iter()
            .map(|entry| (entry.name.to_string(), entry.path.clone()))
            .collect()
    };
    let expected = [
        ("b".to_owned(), "flows/b".to_owned()),
        ("a".to_owned(), "flows/a".to_owned()),
    ];
    assert_eq!(entries(standard), expected, "under headers");
    assert_eq!(entries(inline), expected, "inline");
}

/// A repository with the guild's members, its guild file written by each test, and a directory
/// beside it.
struct Tree(GuildTree);

fn repo() -> Tree {
    Tree(GuildTree::new())
}

impl std::ops::Deref for Tree {
    type Target = GuildTree;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Tree {
    /// Writes the guild file: `quests`, then the member `implementer`.
    fn guild(&self, quests: &str) {
        self.0.write_guild(&format!("{quests}{IMPLEMENTER}"));
    }

    fn find(&self) -> Result<Guild, GuildError> {
        self.0.try_find(&self.0.repo)
    }
}

/// A valid quest file of one step, `name`.
fn quest_of(name: &str) -> String {
    one_step(name, "implementer")
}

/// The names of each quest of `guild` with the names of its steps.
fn read(guild: &Guild) -> Vec<(String, Vec<String>)> {
    guild
        .quests()
        .iter()
        .map(|quest| {
            (
                quest.name.to_string(),
                quest
                    .steps
                    .iter()
                    .map(|step| step.name.to_string())
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn a_quest_is_read_from_the_directory_its_path_names() {
    // Each row: `path`, the quest's directory from the guild's, and the step and schema text of
    // the files there; the guild's own directory holds a decoy quest file and schema.
    let rows = [
        ("flows/change", "flows/change", "named"),
        (".", "", "beside"),
    ];
    for (path, dir, step) in rows {
        let repo = repo();
        let with_schema =
            |name: &str| format!("{}output-schema = \"schemas/s.json\"\n", quest_of(name));
        write(&repo.repo.join("quest.toml"), &with_schema("beside"));
        write(&repo.repo.join("schemas/s.json"), "\"beside\"");
        let quest_dir = repo.repo.join(dir);
        write(&quest_dir.join("quest.toml"), &with_schema(step));
        write(&quest_dir.join("schemas/s.json"), &format!("\"{step}\""));
        repo.guild(&format!("[quests.change]\npath = \"{path}\"\n"));
        let guild = repo.find().expect("the guild is read");
        assert_eq!(
            read(&guild),
            [("change".to_owned(), vec![step.to_owned()])],
            "{path}"
        );
        assert_eq!(guild.file().quests[0].path, path);
        let quest = &guild.quests()[0];
        assert_eq!(
            guild
                .read_schema(quest, &quest.steps[0])
                .expect("the schema is read"),
            Some((quest_dir.join("schemas/s.json"), format!("\"{step}\""))),
            "{path}"
        );
    }
}

#[test]
fn quest_paths_as_written_name_the_quest_file() {
    let repo = repo();
    write(
        &repo.repo.join("flows/q/quest.toml"),
        "[[steps]]\nname = \"a\"\nmember = \"stranger\"\n",
    );
    repo.guild("[quests.q]\npath = \"./flows/q/\"\n");
    match repo.find() {
        Err(GuildError::Invalid { path, errors }) => {
            assert_eq!(path, repo.repo.join("./flows/q/").join("quest.toml"));
            assert!(!path.to_string_lossy().contains("//"), "{}", path.display());
            let keys: Vec<&str> = errors.problems().iter().map(|p| p.key.as_str()).collect();
            assert_eq!(keys, ["steps[0].member"]);
        }
        other => panic!("an invalid quest file: {other:?}"),
    }
}

#[test]
fn two_quests_may_name_one_directory() {
    let repo = repo();
    write(&repo.repo.join("shared/quest.toml"), &quest_of("only"));
    repo.guild("[quests.b]\npath = \"shared\"\n\n[quests.a]\npath = \"shared\"\n");
    let guild = repo.find().expect("the guild is read");
    assert_eq!(
        read(&guild),
        [
            ("b".to_owned(), vec!["only".to_owned()]),
            ("a".to_owned(), vec!["only".to_owned()]),
        ]
    );
}

#[test]
fn the_first_invalid_quest_file_stops_the_read() {
    let repo = repo();
    write(
        &repo.repo.join("quests/z/quest.toml"),
        "[[steps]]\nname = \"a\"\nmember = \"implementer\"\nharness = \"codex\"\n",
    );
    write(
        &repo.repo.join("quests/a/quest.toml"),
        "summary = \"x\"\n\n[[steps]]\nname = \"a\"\nmember = \"implementer\"\n",
    );
    repo.guild("[quests.z]\npath = \"quests/z\"\n\n[quests.a]\npath = \"quests/a\"\n");
    match repo.find() {
        Err(GuildError::Invalid { path, errors }) => {
            assert_eq!(path, repo.repo.join("quests/z/quest.toml"));
            let keys: Vec<&str> = errors.problems().iter().map(|p| p.key.as_str()).collect();
            assert_eq!(keys, ["steps[0].harness"]);
        }
        other => panic!("z's quest file is invalid: {other:?}"),
    }
}

#[test]
fn an_invalid_guild_file_reads_no_quest_file() {
    let repo = repo();
    repo.guild("summary = \"x\"\n\n[quests.q]\npath = \"quests/q\"\n");
    match repo.find() {
        Err(GuildError::Invalid { path, errors }) => {
            assert_eq!(path, repo.repo.join(GUILD_FILE));
            let keys: Vec<&str> = errors.problems().iter().map(|p| p.key.as_str()).collect();
            assert_eq!(keys, ["summary"]);
        }
        other => panic!("the guild file is invalid: {other:?}"),
    }
}

/// A quest file that is missing, also where `path` names a file, not a directory, is
/// unreadable at the path the guild file gives, and not a link leading out.
#[test]
fn a_missing_quest_file_names_it() {
    // Each row: `path`, a quest file the repository holds, and the file the error names.
    let rows = [
        ("quests/q", None, "quests/q/quest.toml"),
        (
            "quests/q/quest.toml",
            Some("quests/q/quest.toml"),
            "quests/q/quest.toml/quest.toml",
        ),
        (
            "quests/q/quest.toml/",
            Some("quests/q/quest.toml"),
            "quests/q/quest.toml/quest.toml",
        ),
        (
            "quests/q/quest.toml/.",
            Some("quests/q/quest.toml"),
            "quests/q/quest.toml/./quest.toml",
        ),
    ];
    for (path, existing, file) in rows {
        let repo = repo();
        if let Some(existing) = existing {
            write(&repo.repo.join(existing), &quest_of("a"));
        }
        repo.guild(&format!("[quests.q]\npath = \"{path}\"\n"));
        match repo.find() {
            Err(GuildError::Unreadable { path: read, error }) => {
                // `Path` equality drops a `/.`, so the spellings are compared as written.
                assert_eq!(read.as_os_str(), repo.repo.join(file).as_os_str(), "{path}");
                assert!(
                    matches!(error, ProjectError::Io { .. }),
                    "{path}: {error:?}"
                );
            }
            other => panic!("{path}: the quest file is missing: {other:?}"),
        }
    }
}

#[test]
fn a_quest_file_that_is_not_a_regular_file_is_refused() {
    let repo = repo();
    fs::create_dir_all(repo.repo.join("quests/q")).expect("the quest's directory");
    let status = Command::new("mkfifo")
        .arg(repo.repo.join("quests/q/quest.toml"))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
    repo.guild("[quests.q]\npath = \"quests/q\"\n");
    match repo.find() {
        Err(GuildError::Unreadable { path, error }) => {
            assert_eq!(path, repo.repo.join("quests/q/quest.toml"));
            assert!(
                matches!(error, ProjectError::NotRegularFile { .. }),
                "{error:?}"
            );
        }
        other => panic!("a FIFO is refused: {other:?}"),
    }
}

#[test]
fn a_linked_quest_file_is_reported_as_the_quest_file() {
    let repo = repo();
    let target = repo.repo.join("other").join(GUILD_LOCKFILE);
    fs::create_dir_all(target.parent().expect("a parent")).expect("the other directory");
    fs::write(&target, b"\xff\xfe not UTF-8").expect("the target");
    fs::create_dir_all(repo.repo.join("quests/q")).expect("the quest's directory");
    symlink(&target, repo.repo.join("quests/q/quest.toml")).expect("the link");
    repo.guild("[quests.q]\npath = \"quests/q\"\n");
    match repo.find() {
        Err(error @ GuildError::Unreadable { .. }) => {
            let message = error.to_string();
            let GuildError::Unreadable { path, error } = error else {
                unreachable!("matched above");
            };
            assert_eq!(path, repo.repo.join("quests/q/quest.toml"));
            assert!(
                message.contains("quests/q/quest.toml") && !message.contains(GUILD_LOCKFILE),
                "{message}"
            );
            assert!(matches!(error, ProjectError::Io { .. }), "{error:?}");
        }
        other => panic!("the target is not UTF-8: {other:?}"),
    }
}

/// Makes a row's links in a tree, given the text of a valid quest file.
type Setup = fn(&Tree, &str);

#[test]
fn a_quest_path_through_a_link_is_refused() {
    let valid = quest_of("a");
    let rows: [(&str, Setup); 4] = [
        ("the directory is a link out to a file", |repo, valid| {
            write(&repo.outside.join("quest.toml"), valid);
            fs::create_dir_all(repo.repo.join("quests")).expect("quests");
            symlink(repo.outside.join("quest.toml"), repo.repo.join("quests/q")).expect("the link");
        }),
        ("the directory is a link out", |repo, valid| {
            write(&repo.outside.join("quest.toml"), valid);
            fs::create_dir_all(repo.repo.join("quests")).expect("quests");
            symlink(&repo.outside, repo.repo.join("quests/q")).expect("the link");
        }),
        ("the quest file is a link out", |repo, valid| {
            write(&repo.outside.join("quest.toml"), valid);
            fs::create_dir_all(repo.repo.join("quests/q")).expect("the quest's directory");
            symlink(
                repo.outside.join("quest.toml"),
                repo.repo.join("quests/q/quest.toml"),
            )
            .expect("the link");
        }),
        (
            "the directory is a link out whose quest file links back inside",
            |repo, valid| {
                write(&repo.repo.join("inside/quest.toml"), valid);
                symlink(
                    repo.repo.join("inside/quest.toml"),
                    repo.outside.join("quest.toml"),
                )
                .expect("the link back");
                fs::create_dir_all(repo.repo.join("quests")).expect("quests");
                symlink(&repo.outside, repo.repo.join("quests/q")).expect("the link");
            },
        ),
    ];
    for (label, setup) in rows {
        let repo = repo();
        setup(&repo, &valid);
        repo.guild("\n[quests.q]\npath = \"quests/q\"\n");
        let error = repo
            .find()
            .expect_err(&format!("{label}: the link is refused"));
        let message = error.to_string();
        assert!(
            message.ends_with(":2:1: the quest `q` leads out of the guild's directory"),
            "{label}: {message}"
        );
        match error {
            GuildError::Escapes {
                path,
                entry,
                location,
            } => assert_eq!(
                (path, entry, location.line),
                (
                    repo.repo.join(GUILD_FILE),
                    GuildEntry::Quest("q".parse().expect("a name")),
                    2
                ),
                "{label}"
            ),
            other => panic!("{label}: the link is refused: {other:?}"),
        }
    }
}

#[test]
fn a_linked_quest_file_keeps_its_directory_as_the_base() {
    let repo = repo();
    let quest =
        "[[steps]]\nname = \"a\"\nmember = \"implementer\"\noutput-schema = \"schemas/s.json\"\n";
    write(&repo.repo.join("other/quest.toml"), quest);
    write(&repo.repo.join("other/schemas/s.json"), "{\"other\":true}");
    write(
        &repo.repo.join("flows/q/schemas/s.json"),
        "{\"named\":true}",
    );
    symlink(
        repo.repo.join("other/quest.toml"),
        repo.repo.join("flows/q/quest.toml"),
    )
    .expect("the link");
    repo.guild("[quests.q]\npath = \"flows/q\"\n");
    let guild = repo.find().expect("the guild is read");
    let quest = guild.quest("q").expect("the quest");
    let (path, text) = guild
        .read_schema(quest, &quest.steps[0])
        .expect("the schema is read")
        .expect("a schema");
    assert_eq!(
        (path, text.as_str()),
        (repo.repo.join("flows/q/schemas/s.json"), "{\"named\":true}")
    );
}

/// A valid quest file of `bytes` bytes, padded with a comment.
fn padded(bytes: usize) -> String {
    let quest = quest_of("a");
    format!("{quest}#{}\n", "x".repeat(bytes - quest.len() - 2))
}

#[test]
fn quest_files_are_read_up_to_4_mib_in_all() {
    let half = 4 * 1024 * 1024 / 2;
    // Each row: the sizes of the files `one` and `two`, and whether `b` names `one` as `a` does.
    let rows: [(&str, usize, usize, bool, Option<&str>); 5] = [
        ("one file named twice, at the bound", half, 0, true, None),
        (
            "one file named twice, past it",
            half + 1,
            0,
            true,
            Some("b"),
        ),
        ("two files, at the bound", half, half, false, None),
        ("two files, past it", half, half + 1, false, Some("b")),
        (
            "one file past the bound alone",
            4 * 1024 * 1024 + 1,
            0,
            true,
            Some("a"),
        ),
    ];
    for (label, one, two, shared, refused) in rows {
        let repo = repo();
        write(&repo.repo.join("one/quest.toml"), &padded(one));
        if !shared {
            write(&repo.repo.join("two/quest.toml"), &padded(two));
        }
        let second = if shared { "one" } else { "two" };
        repo.guild(&format!(
            "[quests.a]\npath = \"one\"\n\n[quests.b]\npath = \"{second}\"\n"
        ));
        match (repo.find(), refused) {
            (Ok(guild), None) => assert_eq!(guild.quests().len(), 2, "{label}"),
            (Err(GuildError::QuestFilesTooLarge { quest, file, .. }), Some("b")) => assert_eq!(
                (quest.as_str(), file),
                ("b", repo.repo.join(second).join("quest.toml")),
                "{label}"
            ),
            (Err(GuildError::Unreadable { path, error }), Some("a")) => {
                assert_eq!(path, repo.repo.join("one/quest.toml"), "{label}");
                assert!(
                    matches!(error, ProjectError::TooLarge { .. }),
                    "{label}: {error:?}"
                );
            }
            (other, _) => panic!("{label}: {other:?}"),
        }
    }
}

/// A quest file whose one `when` has a field path of `bytes` bytes after `output.`.
fn with_when(bytes: usize) -> String {
    with_when_path(&"k".repeat(bytes))
}

/// A quest file whose one `when` compares the field `output.<path>`.
fn with_when_path(path: &str) -> String {
    format!(
        "[[steps]]\nname = \"a\"\nmember = \"implementer\"\noutput-schema = \"a.json\"\n\
         next = [{{ when = {{ output.{path} = 1 }}, to = \"end\" }}]\n"
    )
}

/// Each field path of a `when` counts its bytes and the dot after it, `output` included: in
/// `output.K`, `output.` takes 7 bytes and `output.K.` the key's length and 8, so a key of 65,521
/// bytes takes the 65,536 allowed; in `output.a.K`, `output.a.` takes 9 more and `output.a.K.`
/// the key's length and 10, so 65,510 bytes take them.
#[test]
fn a_when_at_the_bound_is_read_and_one_byte_past_is_refused() {
    let rows = [
        ("a field, at the bound", "k".repeat(65_521), true),
        ("a field, one byte past", "k".repeat(65_522), false),
        (
            "a nested field, at the bound",
            format!("a.{}", "k".repeat(65_510)),
            true,
        ),
        (
            "a nested field, one byte past",
            format!("a.{}", "k".repeat(65_511)),
            false,
        ),
    ];
    for (row, path, read) in rows {
        let repo = repo();
        write(
            &repo.repo.join("quests/a/quest.toml"),
            &with_when_path(&path),
        );
        repo.guild("[quests.a]\npath = \"quests/a\"\n");

        match (repo.find(), read) {
            (Ok(_), true) => {}
            (Err(GuildError::Invalid { errors, .. }), false) => {
                let found: Vec<(&str, u32)> = errors
                    .problems()
                    .iter()
                    .map(|problem| (problem.key.as_str(), problem.location.line))
                    .collect();
                assert_eq!(found, [("steps[0].next[0].when", 5)], "{row}");
            }
            (other, _) => panic!("{row}: {:?}", other.map(|_| "the guild, read")),
        }
    }
}

#[test]
fn when_paths_are_bounded_across_quest_files() {
    let repo = repo();
    write(&repo.repo.join("quests/a/quest.toml"), &with_when(40_000));
    write(&repo.repo.join("quests/b/quest.toml"), &with_when(40_000));
    repo.guild("[quests.a]\npath = \"quests/a\"\n\n[quests.b]\npath = \"quests/b\"\n");
    match repo.find() {
        Err(GuildError::Invalid { path, errors }) => {
            assert_eq!(path, repo.repo.join("quests/b/quest.toml"));
            let found: Vec<(&str, u32)> = errors
                .problems()
                .iter()
                .map(|problem| (problem.key.as_str(), problem.location.line))
                .collect();
            assert_eq!(found, [("steps[0].next[0].when", 5)]);
        }
        other => panic!("b's when goes past the bound: {other:?}"),
    }
    repo.guild("[quests.b]\npath = \"quests/b\"\n");
    repo.find().expect("b alone is read");
}

/// The paths of `ask-user` take from the same bound as those of `next`: here `next` fits alone,
/// and `ask-user` takes the total past it.
#[test]
fn ask_user_paths_share_the_when_budget() {
    let repo = repo();
    let text = format!(
        "[[steps]]\nname = \"a\"\nmember = \"implementer\"\noutput-schema = \"a.json\"\n\
         next = [{{ when = {{ output.{} = 1 }}, to = \"end\" }}]\n\
         ask-user = [{{ when = {{ output.{} = 1 }} }}]\n",
        "k".repeat(40_000),
        "q".repeat(30_000)
    );
    write(&repo.repo.join("quests/a/quest.toml"), &text);
    repo.guild("[quests.a]\npath = \"quests/a\"\n");
    match repo.find() {
        Err(GuildError::Invalid { errors, .. }) => {
            let found: Vec<(&str, u32)> = errors
                .problems()
                .iter()
                .map(|problem| (problem.key.as_str(), problem.location.line))
                .collect();
            assert_eq!(found, [("steps[0].ask-user[0].when", 6)]);
        }
        other => panic!("the ask-user goes past the bound: {other:?}"),
    }
}

#[test]
fn an_error_shows_a_quest_file_s_path_escaped() {
    let repo = repo();
    write(
        &repo.repo.join("quests/\u{1b}[2J/quest.toml"),
        "[[steps]]\nname = \"a\"\nmember = \"stranger\"\n",
    );
    repo.guild("[quests.q]\npath = \"quests/\\u001b[2J\"\n");
    let message = repo.find().expect_err("an invalid quest file").to_string();
    assert!(
        message.contains("\\u{1b}[2J/quest.toml") && !message.contains('\u{1b}'),
        "{message:?}"
    );
}
