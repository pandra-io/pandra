//! A guild's quest files as `pandra guild` commands report them: an invalid quest file stops a
//! command that reads the guild, and each issue names the file it is in.

use std::fs;
use std::os::unix::fs::symlink;

use pandra_ops::{GuildOptions, OpError, guild_list, member_run};
use pandra_protocol::{ErrorCode, ErrorObject};
use pandra_test_support::{one_command_step, write_quest};

use super::guild_fixture;
use super::run::run_of;

/// Each issue of `error`: its message's prefix up to the first `:`, and its key.
fn issues(error: &ErrorObject) -> Vec<(String, String)> {
    error
        .issues
        .iter()
        .map(|issue| {
            let prefix = issue
                .message
                .split(':')
                .next()
                .unwrap_or_default()
                .to_owned();
            let key = issue
                .details
                .as_ref()
                .and_then(|details| details["key"].as_str())
                .unwrap_or_default()
                .to_owned();
            (prefix, key)
        })
        .collect()
}

fn guild_invalid(result: Result<impl std::fmt::Debug, OpError>) -> ErrorObject {
    let error = result.expect_err("the guild is invalid");
    assert_eq!(error.code(), ErrorCode::GuildInvalid, "{error:?}");
    error.to_error_object()
}

#[tokio::test]
async fn an_invalid_quest_file_stops_guild_run() {
    let fixture = guild_fixture().await;
    let dir = "d".repeat(200);
    let quest = "[[steps]]\nname = \"a\"\nmember = \"release-notes\"\nharness = \"codex\"\n\n\
                 [[steps]]\nname = \"b\"\nmember = \"release-notes\"\nharness = \"codex\"\n";
    let file = fixture.app().join(&dir).join("quest.toml");
    fs::create_dir_all(file.parent().expect("a parent")).expect("the quest's directory");
    fs::write(&file, quest).expect("the quest file");
    fixture.write_guild_file(&format!(
        "{}\n[quests.change]\npath = \"{dir}\"\n",
        fixture.members("1.2.0")
    ));

    let cx = fixture.context();
    let error = guild_invalid(member_run(&cx, &run_of("release-notes")).await);

    assert_eq!(error.message.matches(&dir).count(), 1, "{}", error.message);
    assert!(
        error.message.contains(&file.display().to_string()),
        "{}",
        error.message
    );
    assert_eq!(
        issues(&error),
        [
            ("quest.toml".to_owned(), "steps[0].harness".to_owned()),
            ("quest.toml".to_owned(), "steps[1].harness".to_owned()),
        ]
    );
    assert!(!cx.dirs().data_dir().exists(), "nothing is written");
}

#[tokio::test]
async fn issues_name_a_quest_s_leading_out_and_size_at_its_table() {
    let fixture = guild_fixture().await;
    let entry = "\n[quests.change]\npath = \"quests/change\"\n";
    fixture.write_guild_file(&format!("{}{entry}", fixture.members("1.2.0")));
    let outside = fixture.root.path().join("outside");
    fs::create_dir_all(&outside).expect("a directory outside");
    fs::write(outside.join("quest.toml"), one_command_step("a", "true"))
        .expect("a quest file outside");
    fs::create_dir_all(fixture.app().join("quests")).expect("quests");
    symlink(&outside, fixture.app().join("quests/change")).expect("the link");
    let leads_out = guild_invalid(guild_list(&fixture.context(), &GuildOptions::default()).await);

    fs::remove_file(fixture.app().join("quests/change")).expect("remove the link");
    // A file 32 bytes under the 4 MiB one quest file may hold, so only two quests that name it go
    // past the total.
    let quest = one_command_step("a", "true");
    let padding = "x".repeat(4 * 1024 * 1024 - 32 - quest.len() - "#\n".len());
    write_quest(&fixture.app(), "change", &format!("{quest}#{padding}\n"));
    fixture.write_guild_file(&format!(
        "{}{entry}\n[quests.again]\npath = \"quests/change\"\n",
        fixture.members("1.2.0")
    ));
    let too_large = guild_invalid(guild_list(&fixture.context(), &GuildOptions::default()).await);

    let at_the_table = |key: &str| vec![("pandra-guild.toml".to_owned(), key.to_owned())];
    assert_eq!(issues(&leads_out), at_the_table("quests.change.path"));
    assert_eq!(issues(&too_large), at_the_table("quests.again.path"));
}

#[tokio::test]
async fn a_linked_unreadable_quest_file_is_guild_invalid() {
    let fixture = guild_fixture().await;
    let target = fixture.app().join("other/pandra-guild.lock");
    fs::create_dir_all(target.parent().expect("a parent")).expect("the other directory");
    fs::write(&target, b"\xff\xfe not UTF-8").expect("the target");
    fs::create_dir_all(fixture.app().join("quests/q")).expect("the quest's directory");
    symlink(&target, fixture.app().join("quests/q/quest.toml")).expect("the link");
    fixture.write_guild_file(&format!(
        "{}\n[quests.q]\npath = \"quests/q\"\n",
        fixture.members("1.2.0")
    ));

    let error = guild_invalid(guild_list(&fixture.context(), &GuildOptions::default()).await);

    assert!(
        error.message.contains("quests/q/quest.toml")
            && !error.message.contains("pandra-guild.lock"),
        "{}",
        error.message
    );
}
