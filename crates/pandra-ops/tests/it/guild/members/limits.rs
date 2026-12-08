//! The size Pandra reads of the guild file and its lockfile, which `guild add` measures both
//! files against before it fetches or writes anything.

use std::fmt::Write as _;
use std::fs;

use pandra_ops::MemberEdit;
use pandra_project::MAX_PROJECT_FILE_BYTES;
use pandra_protocol::ErrorCode;

use super::{add, files, fixture, guild_text, notes};

#[tokio::test]
async fn an_edit_past_the_file_limit_writes_nothing() {
    let fixture = fixture().await;
    let reviewer = format!("{}:1.2.0", fixture.reviewer_repository());
    // A guild file 20 bytes short of the limit, which a `path` member's table passes.
    let limit = usize::try_from(MAX_PROJECT_FILE_BYTES).expect("the limit fits");
    let comment = format!("# {}\n", "x".repeat(limit - 23 - notes().len()));
    let full_guild = format!("{comment}{}", notes());
    assert_eq!(full_guild.len(), limit - 20);

    fixture.write_guild_file(&full_guild);
    let before = files(&fixture);
    let error = add(&fixture.context(), "more", "./agents/notes")
        .await
        .expect_err("the guild file would pass the limit");
    assert_eq!(error.code(), ErrorCode::GuildInvalid);
    assert!(error.to_string().contains("pandra-guild.toml"), "{error}");
    assert_eq!(files(&fixture), before, "guild file");

    // Kept members whose lockfile is short of the limit by less than one entry at its longest.
    let entry = format!(
        "\n[[member]]\nname = \"m00000\"\noci = \"{reviewer}\"\ndigest = \"{}\"\n",
        fixture.reviewer.digest()
    );
    let count = (limit - "version = 1\n".len()) / entry.len();
    let mut guild = String::new();
    for index in 0..count {
        writeln!(guild, "[members.m{index:05}]\noci = \"{reviewer}\"")
            .expect("a string takes text");
    }
    let lock: String = (0..count)
        .map(|index| entry.replace("m00000", &format!("m{index:05}")))
        .collect();
    fixture.write_guild_file(&guild);
    fs::write(
        fixture.app().join("pandra-guild.lock"),
        format!("version = 1\n{lock}"),
    )
    .expect("the lockfile");
    let other = crate::remote::simple("Other.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/other", Some("1.0.0"), &other);
    let before = files(&fixture);
    let error = add(
        &fixture.context(),
        "other",
        &format!("{}/acme/other:1.0.0", fixture.registry.host()),
    )
    .await
    .expect_err("the lockfile would pass the limit");
    assert_eq!(error.code(), ErrorCode::GuildInvalid);
    assert!(error.to_string().contains("pandra-guild.lock"), "{error}");
    assert_eq!(files(&fixture), before, "lockfile");
    assert!(!fixture.stored(&other));

    // Kept Git pins, which the lockfile records with the URL as the guild file writes it: that
    // URL names the lockfile's repository, 9 bytes longer, so the pins fit only as written now.
    let revision = "0123456789abcdef0123456789abcdef01234567";
    let entry = format!(
        "\n[[member]]\nname = \"m00000\"\ngit = \"https://github.com/acme/agents\"\npath = \"docs-writer\"\ntag = \"v1\"\nrevision = \"{revision}\"\ndigest = \"{}\"\n",
        fixture.reviewer.digest()
    );
    let other_entry = format!(
        "\n[[member]]\nname = \"other\"\noci = \"{}/acme/other:1.0.0\"\ndigest = \"sha256:{}\"\n",
        fixture.registry.host(),
        "f".repeat(64)
    );
    let count = (limit - "version = 1\n".len() - other_entry.len()) / entry.len();
    let mut guild = String::new();
    for index in 0..count {
        writeln!(
            guild,
            "[members.m{index:05}]\ngit = \"https://github.com:443/acme/agents.git/\"\npath = \"docs-writer\"\ntag = \"v1\""
        )
        .expect("a string takes text");
    }
    let lock: String = (0..count)
        .map(|index| entry.replace("m00000", &format!("m{index:05}")))
        .collect();
    let lock = format!("version = 1\n{lock}");
    assert!(lock.len() + other_entry.len() <= limit);
    assert!(lock.len() + other_entry.len() + 9 * count > limit);
    fixture.write_guild_file(&guild);
    fs::write(fixture.app().join("pandra-guild.lock"), lock).expect("the lockfile");
    let before = files(&fixture);
    let error = add(
        &fixture.context(),
        "other",
        &format!("{}/acme/other:1.0.0", fixture.registry.host()),
    )
    .await
    .expect_err("the lockfile would pass the limit with the URLs the guild file writes");
    assert_eq!(error.code(), ErrorCode::GuildInvalid);
    assert!(error.to_string().contains("pandra-guild.lock"), "{error}");
    assert_eq!(
        files(&fixture),
        before,
        "lockfile with the guild file's URLs"
    );
    assert!(!fixture.stored(&other));
}

#[tokio::test]
async fn an_edit_that_takes_the_guild_file_to_the_limit_is_written() {
    let fixture = fixture().await;
    let limit = usize::try_from(MAX_PROJECT_FILE_BYTES).expect("the limit fits");
    let table = "\n[members.more]\npath = \"agents/notes\"\n";
    let comment = format!(
        "# {}\n",
        "x".repeat(limit - 3 - notes().len() - table.len())
    );
    let full_guild = format!("{comment}{}", notes());
    fixture.write_guild_file(&full_guild);

    let edited = add(&fixture.context(), "more", "./agents/notes")
        .await
        .expect("the guild file reaches the limit");

    assert_eq!(edited.edit, MemberEdit::Added);
    let text = guild_text(&fixture);
    assert_eq!(text.len(), limit);
    assert!(
        text == format!("{full_guild}{table}"),
        "the member's table is added"
    );
}
