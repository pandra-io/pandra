//! `quest resume` of a quest whose definition changed: its quest file, the schema files it names,
//! or a sibling quest file of its guild, each refused before anything is taken over.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use pandra_protocol::ErrorCode;

use super::request;
use super::resume::{OUT, files, fixture, interrupted_at, quests, refused, resumed};

/// A row of a change to a quest: its name, the change, the error that refuses the resume, none
/// when the quest resumes, what the error's message names, and what it does not.
type Change<'a> = (
    &'a str,
    &'a dyn Fn(),
    Option<ErrorCode>,
    Vec<String>,
    &'a [&'a str],
);

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn a_changed_quest_is_refused() {
    let fixture = fixture().await;
    let dir = fixture.app().join("quests/schemed");
    // The quest file of the quest `name`, under the guild's directory the record names.
    let file_of = |name: &str| {
        Path::new(&fixture.guild_file())
            .parent()
            .expect("the guild's directory")
            .join("quests")
            .join(name)
            .join("quest.toml")
            .display()
            .to_string()
    };
    let changed = format!("its quest file {} changed", file_of("schemed"));
    // Replaces `from` with `to` in `text`, which holds it.
    let replaced = |text: &str, from: &str, to: &str| {
        assert!(text.contains(from), "{from} in {text}");
        text.replacen(from, to, 1)
    };
    // Edits `schemed`'s quest file, replacing `from` with `to`.
    let edit = |from: &str, to: &str| {
        let file = dir.join("quest.toml");
        let text = fs::read_to_string(&file).expect("the quest file");
        fs::write(&file, replaced(&text, from, to)).expect("edit the quest file");
    };
    // A directory long enough that a path shown cut at 200 characters loses its schema's name.
    let long = "d".repeat(205);
    let rows: [Change<'_>; 11] = [
        (
            "the run of a step changed",
            &|| edit("echo '{}'", "echo '{ }'"),
            Some(ErrorCode::QuestChanged),
            vec![changed.clone()],
            &[],
        ),
        (
            "the quest file changed with a schema's path",
            &|| {
                fixture.write_schema("schemed", "new.json", OUT);
                edit("echo '{}'", "echo '{ }'");
                edit("schemas/out.json", "schemas/new.json");
            },
            Some(ErrorCode::QuestChanged),
            vec![
                changed.clone(),
                "in its directory quests/schemed, the schema file schemas/new.json appeared"
                    .to_owned(),
                "the quest no longer names the schema file schemas/out.json".to_owned(),
            ],
            &[],
        ),
        (
            "a schema changed to another valid one",
            &|| {
                fixture.write_schema(
                    "schemed",
                    "out.json",
                    r#"{"type":"object","properties":{}}"#,
                );
            },
            Some(ErrorCode::QuestChanged),
            vec![
                "in its directory quests/schemed, the schema file schemas/out.json changed"
                    .to_owned(),
            ],
            &["quest.toml"],
        ),
        (
            "a schema deleted",
            &|| fs::remove_file(dir.join("schemas/out.json")).expect("remove the schema"),
            Some(ErrorCode::QuestChanged),
            vec![
                "in its directory quests/schemed, the schema file schemas/out.json is gone"
                    .to_owned(),
            ],
            &["quest.toml"],
        ),
        (
            "a schema that is not JSON",
            &|| fixture.write_schema("schemed", "out.json", "not JSON"),
            Some(ErrorCode::QuestChanged),
            vec![
                "in its directory quests/schemed, the schema file schemas/out.json changed"
                    .to_owned(),
            ],
            &["quest.toml"],
        ),
        (
            "the quest removed from the guild file",
            &|| {
                let guild = quests(&fixture);
                fixture.write_guild(&replaced(
                    &guild,
                    "[quests.schemed]\npath = \"quests/schemed\"\n",
                    "",
                ));
            },
            Some(ErrorCode::QuestChanged),
            vec!["no longer declares".to_owned()],
            &[],
        ),
        (
            "the quest moved to another directory without its schema, the old files left in place",
            &|| {
                let text = fs::read_to_string(dir.join("quest.toml")).expect("the quest file");
                // Without its `output-schema`, the quest is one command step, which `write_quest`
                // refuses as raw text; this row is about the edited text as written.
                let moved = fixture.app().join("quests/moved");
                fs::create_dir_all(&moved).expect("the moved quest's directory");
                fs::write(
                    moved.join("quest.toml"),
                    replaced(&text, "output-schema = \"schemas/out.json\"\n", ""),
                )
                .expect("the moved quest file");
                let guild = quests(&fixture);
                fixture.write_guild(&replaced(
                    &guild,
                    "path = \"quests/schemed\"",
                    "path = \"quests/moved\"",
                ));
            },
            Some(ErrorCode::QuestChanged),
            vec![
                format!("its quest file {} changed", file_of("moved")),
                "the quest no longer names the schema file schemas/out.json".to_owned(),
            ],
            &["in its directory"],
        ),
        (
            "the quest moved to a long directory, with a schema of a long name",
            &|| {
                let text = fs::read_to_string(dir.join("quest.toml")).expect("the quest file");
                fixture.write_quest(
                    &long,
                    &replaced(&text, "schemas/out.json", &format!("schemas/{long}.json")),
                );
                fixture.write_schema(&long, &format!("{long}.json"), OUT);
                let guild = quests(&fixture);
                fixture.write_guild(&replaced(
                    &guild,
                    "path = \"quests/schemed\"",
                    &format!("path = \"quests/{long}\""),
                ));
            },
            Some(ErrorCode::QuestChanged),
            vec![format!(
                "in its directory quests/{long}, the schema file schemas/{long}.json appeared"
            )],
            &[],
        ),
        (
            "another quest's file invalid",
            &|| {
                let file = fixture.app().join("quests/quick/quest.toml");
                let text = fs::read_to_string(&file).expect("the quest file");
                fs::write(&file, format!("unknown = true\n{text}")).expect("break the quest file");
            },
            Some(ErrorCode::GuildInvalid),
            vec![file_of("quick")],
            &[],
        ),
        (
            "a step of a remote member added, with an invalid lockfile",
            &|| {
                edit(
                    "output-schema = \"schemas/out.json\"\n",
                    "output-schema = \"schemas/out.json\"\n\n[[steps]]\nname = \"look\"\nmember = \"reviewer\"\n",
                );
                fs::write(fixture.app().join("pandra-guild.lock"), "not a lockfile")
                    .expect("break the lockfile");
            },
            Some(ErrorCode::QuestChanged),
            vec![changed.clone()],
            &[],
        ),
        (
            "a comment added",
            &|| edit("[[steps]]", "# A comment.\n[[steps]]"),
            None,
            Vec::new(),
            &[],
        ),
    ];
    for (row, change, code, named, absent) in rows {
        fixture.write_guild(&quests(&fixture));
        fixture.write_schema("schemed", "out.json", OUT);
        let (id, workspace) = interrupted_at(&fixture, request("schemed"), "wait").await;
        change();
        fs::write(workspace.join("gate"), "").expect("open the gate");
        let before = files(&fixture, id);

        let ran = resumed(&fixture.context(), id).await;

        let Some(code) = code else {
            assert_eq!(ran.outcome.exit_code(), 0, "{row}: {:?}", ran.events);
            continue;
        };
        assert_eq!(refused(&ran, id), code, "{row}");
        let message = &ran.error().expect("the refusal").message;
        for name in named {
            assert!(message.contains(&name), "{row}: {name} in {message}");
        }
        for name in absent {
            assert!(!message.contains(name), "{row}: no {name} in {message}");
        }
        assert_eq!(files(&fixture, id), before, "{row}");
    }
}

#[tokio::test]
async fn a_changed_schema_is_named_before_a_bad_lockfile() {
    let fixture = fixture().await;
    fixture.approved().await;
    let (id, workspace) = interrupted_at(&fixture, request("remote"), "wait").await;
    fixture.write_schema("remote", "out.json", r#"{"type":"object","properties":{}}"#);
    fs::write(fixture.app().join("pandra-guild.lock"), "not a lockfile")
        .expect("break the lockfile");
    fs::write(workspace.join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::QuestChanged);
    let message = &ran.error().expect("the refusal").message;
    assert!(
        message
            .contains("in its directory quests/remote, the schema file schemas/out.json changed"),
        "{message}"
    );
}

/// A quest moved under a long `path` with many schemas names that path once, so the message grows
/// with the guild file and the quest file, not with their product.
#[tokio::test]
async fn a_changed_quest_names_its_directory_once() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("schemed"), "wait").await;
    // A path that resolves to `quests/big`, long but within macOS's 1,024-byte paths with the
    // temporary directory in front of it, and a quest file naming 16 schemas.
    let path = format!("quests{}big", "/".repeat(512));
    let mut steps = String::new();
    for n in 0..16 {
        write!(
            steps,
            "[[steps]]\nname = \"s{n}\"\nrun = \"true\"\noutput-schema = \"schemas/s{n}.json\"\n\n"
        )
        .expect("write to a string");
    }
    fixture.write_quest("big", &steps);
    let guild = quests(&fixture);
    fixture.write_guild(&guild.replacen(
        "path = \"quests/schemed\"",
        &format!("path = \"{path}\""),
        1,
    ));
    fs::write(workspace.join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::QuestChanged);
    let message = &ran.error().expect("the refusal").message;
    for n in 0..16 {
        let name = format!("the schema file schemas/s{n}.json appeared");
        assert!(message.contains(&name), "{name}");
    }
    // The path twice, in the quest file's line and the schemas' directory, and a little more,
    // where a message naming it for each schema would take 16 times its length.
    assert!(
        message.len() < 8 * path.len(),
        "{} bytes: {message}",
        message.len()
    );
}
