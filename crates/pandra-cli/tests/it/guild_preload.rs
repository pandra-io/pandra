//! A guild member's `preload-skills` on the command line: `guild run` starts the member's new
//! session with them, and its dry run names the member as where the list came from.

use std::fs;

use pandra_test_support::Scenario;

use crate::common::{json, text};
use crate::runs::RunFixture;

/// The fixture with the Pandra-level skill `review` and the member `notes`, which preloads it.
fn preloading() -> RunFixture {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let root = fixture.sandbox.root.path();
    let dir = root.join("config/pandra");
    fs::create_dir_all(dir.join("skills/review")).expect("create the skill");
    fs::write(
        dir.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: d\n---\nReview.\n",
    )
    .expect("write SKILL.md");
    fs::write(
        dir.join("config.toml"),
        "[defaults]\nskill-sources = [\"pandra\"]\n",
    )
    .expect("write the configuration");
    fs::write(
        root.join("pandra-guild.toml"),
        "[members.notes]\npath = \"reviewer\"\npreload-skills = [\"review\"]\n",
    )
    .expect("write the guild file");
    fixture
}

#[test]
fn guild_run_preloads_the_members_skills() {
    let fixture = preloading();
    let root = fixture.sandbox.root.path();
    let guild = |args: &[&str]| {
        let path = root.join("bin");
        fixture
            .sandbox
            .pandra(root, args, &[("PATH", path.to_str().expect("UTF-8"))])
    };

    let plan = guild(&[
        "guild",
        "run",
        "notes",
        "--dry-run",
        "--json",
        "--prompt",
        "hi",
    ]);
    let run = guild(&["guild", "run", "notes", "--prompt", "hi"]);

    assert_eq!(plan.status.code(), Some(0), "{}", text(&plan.stderr));
    let guild_file = fs::canonicalize(root.join("pandra-guild.toml")).expect("the guild file");
    assert_eq!(
        json(&plan)["plan"]["added"]["preload_skills"],
        serde_json::json!({
            "value": [{"name": "review", "bytes": 44}],
            "origin": {
                "kind": "member",
                "key": "members.notes.preload-skills",
                "file": guild_file,
                "line": 3,
            },
        })
    );
    assert_eq!(run.status.code(), Some(0), "{}", text(&run.stderr));
    let session = fixture.session_id();
    let inspected = fixture.pandra(["session", "inspect", &session, "--json"]);
    assert_eq!(
        json(&inspected)["sessions"][0]["preload"]["skills"],
        serde_json::json!([{"name": "review", "bytes": 44}])
    );
}
