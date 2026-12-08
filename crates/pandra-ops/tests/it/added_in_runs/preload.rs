//! Preloaded skills in runs: their blocks after the agent's instructions, the files they hold, and
//! when they alone meet `instructions-mode = "replace"`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_config::{Located, Location, MemberPreload};
use pandra_ops::SKILL_MD;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_protocol::{InteractionMode, IssueCode, Outcome};

use super::{arguments_after, define, pandra_dir, passed, record_of, skill_md};
use crate::common::runs::{RunFixture, request};
use crate::common::{PRELOAD_NOTE, write};

/// A package skill `review` and a local plugin `superpowers` with the skill `brainstorming`.
fn with_review_and_plugin(f: &RunFixture) {
    define(
        f,
        "name = \"reviewer\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n\
         [skills.review]\npath = \"skills/review\"\n\n\
         [plugins.superpowers]\npath = \"superpowers\"\n",
    );
    write(
        &f.project(),
        &[
            ("instructions.md", b"Package.\n"),
            (
                "skills/review/SKILL.md",
                b"---\nname: review\ndescription: d\n---\nReview it.\n",
            ),
            (
                "superpowers/skills/brainstorming/SKILL.md",
                b"---\nname: brainstorming\ndescription: d\n---\nThink first.\n",
            ),
        ],
    );
}

/// The blocks follow the package's instructions in the order of the skills' names, whatever order
/// the list writes them in, each named as Claude Code shows it, with the path of its `SKILL.md` in
/// the session's home through `$CLAUDE_CONFIG_DIR`, which the launch sets to the home.
#[tokio::test]
async fn preloaded_skills_follow_the_agents_instructions() {
    let f = RunFixture::new().await;
    with_review_and_plugin(&f);
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = [\"superpowers:brainstorming\", \"review\"]\n",
        f.identity()
    ));

    let outcome = f.run_in(&f.context(&[]), request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let text = passed(&f, "--append-system-prompt-file");
    assert_eq!(
        text,
        format!(
            "Package.\n\n{PRELOAD_NOTE}\n\n\
         <skill>\n<name>review</name>\n<path>$CLAUDE_CONFIG_DIR/skills/review/SKILL.md</path>\n\
         ---\nname: review\ndescription: d\n---\nReview it.\n\n</skill>\n\n\
         <skill>\n<name>superpowers:brainstorming</name>\n\
         <path>$CLAUDE_CONFIG_DIR/skills/plugin_superpowers/skills/brainstorming/SKILL.md</path>\n\
         ---\nname: brainstorming\ndescription: d\n---\nThink first.\n\n</skill>\n"
        )
    );
    // Each path, read in the home the launch set `CLAUDE_CONFIG_DIR` to, is the skill's file.
    let home = launched_home(&f);
    let files: Vec<String> = text
        .lines()
        .filter_map(|line| line.strip_prefix("<path>$CLAUDE_CONFIG_DIR/"))
        .map(|path| path.strip_suffix("</path>").expect("a closed path"))
        .map(|path| fs::read_to_string(home.join(path)).expect("the path names a file"))
        .collect();
    assert_eq!(
        files,
        [
            "---\nname: review\ndescription: d\n---\nReview it.\n",
            "---\nname: brainstorming\ndescription: d\n---\nThink first.\n"
        ]
    );
    // Claude Code's Read tool does not expand the variable, so the launch gives its value.
    assert_eq!(
        arguments_after(&f, "--append-system-prompt"),
        [format!(
            "In this session, $CLAUDE_CONFIG_DIR is {}",
            home.display()
        )]
    );
}

/// The directory the last launch set `CLAUDE_CONFIG_DIR` to.
fn launched_home(f: &RunFixture) -> PathBuf {
    let invocation = f.harness().invocations().pop().expect("a launch");
    PathBuf::from(&invocation.env["CLAUDE_CONFIG_DIR"])
}

/// A resume passes the value of `$CLAUDE_CONFIG_DIR` again from the session's kept blocks, after
/// the configuration dropped its preloads.
#[tokio::test]
async fn a_claude_code_resume_gives_the_value_again() {
    let f = RunFixture::new().await;
    with_review_and_plugin(&f);
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = [\"review\"]\n",
        f.identity()
    ));
    let cx = f.context(&[]);
    let first = f.run_in(&cx, request()).await;
    assert_eq!(first.result.outcome, Outcome::Completed, "{}", f.events());
    let home = launched_home(&f);
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = []\n",
        f.identity()
    ));

    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(
                    first.result.session_id.expect("a session").to_string(),
                ),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;

    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(launched_home(&f), home);
    assert_eq!(
        arguments_after(&f, "--append-system-prompt"),
        [format!(
            "In this session, $CLAUDE_CONFIG_DIR is {}",
            home.display()
        )]
    );
}

/// A preloaded skill holds the `SKILL.md` the run installs: a Pandra-level skill over the
/// package's skill of its name, Pandra's own skill, and a package skill as preparation leaves it,
/// without its `hooks`.
#[tokio::test]
async fn preloaded_skills_are_the_installed_files() {
    let f = RunFixture::new().await;
    define(
        &f,
        "name = \"reviewer\"\n\n[skills.review]\npath = \"skills/review\"\n\n\
         [skills.hooked]\npath = \"skills/hooked\"\n",
    );
    write(
        &f.project(),
        &[
            (
                "skills/review/SKILL.md",
                b"---\nname: review\ndescription: d\n---\nThe package's.\n",
            ),
            (
                "skills/hooked/SKILL.md",
                b"---\nname: hooked\ndescription: d\nhooks:\n  PreToolUse: []\n---\nHooked.\n",
            ),
        ],
    );
    let mine = "---\nname: review\ndescription: d\n---\nMine.\n";
    write(
        &pandra_dir(&f),
        &[("skills/review/SKILL.md", mine.as_bytes())],
    );
    f.configure(&format!(
        "[defaults]\nskill-sources = [\"pandra\"]\n\n[agents.\"{}\"]\n\
         preload-skills = [\"review\", \"pandra\", \"hooked\"]\n",
        f.identity()
    ));

    let outcome = f.run_in(&f.context(&[]), request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        passed(&f, "--append-system-prompt-file"),
        format!(
            "{PRELOAD_NOTE}\n\n\
             <skill>\n<name>hooked</name>\n<path>$CLAUDE_CONFIG_DIR/skills/hooked/SKILL.md</path>\n\
             ---\nname: hooked\ndescription: d\n---\nHooked.\n\n</skill>\n\n\
             <skill>\n<name>pandra</name>\n<path>$CLAUDE_CONFIG_DIR/skills/pandra/SKILL.md</path>\n\
             {SKILL_MD}\n</skill>\n\n\
             <skill>\n<name>review</name>\n<path>$CLAUDE_CONFIG_DIR/skills/review/SKILL.md</path>\n\
             {mine}\n</skill>\n"
        )
    );
}

/// An agent with no instructions of its own runs in `replace` mode with a preloaded skill alone.
#[tokio::test]
async fn preloads_alone_meet_replace() {
    let f = RunFixture::new().await;
    define(
        &f,
        "name = \"reviewer\"\n\n[skills.review]\npath = \"skills/review\"\n",
    );
    write(
        &f.project(),
        &[("skills/review/SKILL.md", &skill_md("review"))],
    );
    f.configure(&format!(
        "[agents.\"{}\"]\ninstructions-mode = \"replace\"\npreload-skills = [\"review\"]\n",
        f.identity()
    ));

    let outcome = f.run_in(&f.context(&[]), request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        passed(&f, "--system-prompt-file"),
        format!(
            "{PRELOAD_NOTE}\n\n\
             <skill>\n<name>review</name>\n<path>$CLAUDE_CONFIG_DIR/skills/review/SKILL.md</path>\n\
             ---\nname: review\ndescription: d\n---\nBody.\n\n</skill>\n"
        )
    );
}

/// Each entry the run does not install is skipped, with a warning for each when the agent's
/// table or the guild member's names them and without one when `[defaults]` does; the run starts
/// either way.
#[tokio::test]
async fn a_missing_preload_warns_only_from_the_agent_or_the_member() {
    let agents_table: fn(&RunFixture) -> String = |f| {
        format!(
            "[agents.\"{}\"]\npreload-skills = [\"typo\", \"tpyo\"]\n",
            f.identity()
        )
    };
    let defaults: fn(&RunFixture) -> String =
        |_| "[defaults]\npreload-skills = [\"typo\", \"tpyo\"]\n".to_owned();
    let nothing: fn(&RunFixture) -> String = |_| String::new();
    let member = MemberPreload {
        member: "notes".parse().expect("a member name"),
        skills: Located {
            value: vec![
                "typo".parse().expect("a skill name"),
                "tpyo".parse().expect("a skill name"),
            ],
            at: Location {
                file: Arc::from(Path::new("/repo/pandra-guild.toml")),
                line: 3,
            },
        },
    };
    let rows = [
        (
            "the agent's table",
            agents_table,
            None,
            vec!["typo", "tpyo"],
        ),
        ("defaults", defaults, None, vec![]),
        (
            "the guild member's",
            nothing,
            Some(member),
            vec!["typo", "tpyo"],
        ),
    ];
    for (row, config, member_preload, warned) in rows {
        let f = RunFixture::new().await;
        f.configure(&config(&f));
        // The launch passes instructions, which a line for the preloads would follow.
        write(&f.project(), &[("instructions.md", b"Package.\n")]);
        let mut request = request();
        request.options.member_preload = member_preload;

        let outcome = f.run_in(&f.context(&[]), request).await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{row}: {}",
            f.events()
        );
        let named: Vec<String> = f
            .warnings()
            .iter()
            .filter(|issue| issue.code == IssueCode::PreloadSkillNotFound)
            .map(|issue| issue.details.as_ref().expect("details")["skill"].to_string())
            .collect();
        let warned: Vec<String> = warned.iter().map(|name| format!("\"{name}\"")).collect();
        assert_eq!(named, warned, "{row}");
        assert_eq!(
            arguments_after(&f, "--append-system-prompt"),
            Vec::<String>::new(),
            "{row}"
        );
    }
}

/// Two runs that install the same skills and preload different ones of them launch from
/// different agent environments.
#[tokio::test]
async fn the_preloads_choose_the_environment() {
    let f = RunFixture::new().await;
    define(
        &f,
        "name = \"reviewer\"\n\n[skills.review]\npath = \"skills/review\"\n",
    );
    write(
        &f.project(),
        &[("skills/review/SKILL.md", &skill_md("review"))],
    );
    let cx = f.context(&[]);
    let mut environments = Vec::new();
    for list in ["[\"pandra\"]", "[\"review\"]"] {
        f.configure(&format!("[defaults]\npreload-skills = {list}\n"));
        let outcome = f.run_in(&cx, request()).await;
        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{list}: {}",
            f.events()
        );
        environments.push(
            record_of(&cx, &outcome)
                .environment
                .expect("an environment"),
        );
    }

    assert_ne!(environments[0], environments[1]);
}
