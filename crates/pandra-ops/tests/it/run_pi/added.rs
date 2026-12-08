//! What the instruction and skill sources add to a Pi run.

use super::*;
use crate::common::PRELOAD_NOTE;

/// The text of `AGENTS.md` in these tests.
const AGENTS_MD: &str = "Be brief.\n";

/// A configuration that adds the Pandra-level instructions to every run.
const INSTRUCTIONS_ON: &str = "[defaults]\ninstruction-sources = [\"pandra\"]\n";

/// The text of the file the conversation `invocation` passes after `flag`.
fn passed(invocation: &Invocation, flag: &str) -> String {
    let path = after(&invocation.argv, flag).unwrap_or_else(|| panic!("no {flag}"));
    fs::read_to_string(path).expect("the instructions")
}

/// The home's and the repository's instructions reach Pi in that order, and `skill-sources =
/// ["home"]` leaves the user's skills on.
#[tokio::test]
async fn home_and_repo_reach_pi() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    f.configure(
        "[defaults]\ninstruction-sources = [\"home\", \"repo\"]\nskill-sources = [\"home\"]\n",
    );
    let agent_dir = f.temp.path().join("pi-agent");
    fs::create_dir_all(&agent_dir).expect("create Pi's directory");
    fs::write(agent_dir.join("AGENTS.md"), "Home.\n").expect("write the home's AGENTS.md");
    let repo = f.temp.path().join("R");
    // A run in a repository reads it with Git.
    link_git(&f.temp.path().join("bin"));
    GitFixture::init(&repo);
    fs::write(repo.join("CLAUDE.md"), "Repo.\n").expect("write CLAUDE.md");
    let request = RunRequest {
        workspace: WorkspaceChoice::Directory(repo),
        ..request("Review it.")
    };

    let agent_dir = agent_dir.to_str().expect("a UTF-8 path").to_owned();
    let cx = f.context(&[("PI_CODING_AGENT_DIR", agent_dir)]);

    let outcome = f.run_in(&cx, request).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [conversation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        passed(&conversation, "--append-system-prompt"),
        "Home.\n\nRepo.\n\nDescribe what the agent does and how.\n"
    );
    assert!(
        !conversation.argv.iter().any(|arg| arg == "-ns"),
        "{:?}",
        conversation.argv
    );
}

#[tokio::test]
async fn a_resume_without_the_replacing_agents_md_fails() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    fs::write(
        f.temp.path().join("reviewer/pandra.toml"),
        "name = \"reviewer\"\n",
    )
    .expect("write a definition without instructions");
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("canonical");
    f.configure(&format!(
        "{INSTRUCTIONS_ON}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        identity.display()
    ));
    fs::write(f.temp.path().join("AGENTS.md"), AGENTS_MD).expect("write AGENTS.md");
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [conversation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(passed(&conversation, "--system-prompt"), AGENTS_MD);
    fs::write(f.temp.path().join("AGENTS.md"), "\n").expect("empty AGENTS.md");

    let resumed = resume_again(&f, &created, Some(PermissionMode::Bypass)).await;

    assert_eq!(resumed.result.outcome, Outcome::Failed);
    let error = f.errors().pop().expect("an error");
    let issues: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(issues, [IssueCode::InstructionsMissing]);
    assert!(
        error.issues[0]
            .message
            .ends_with("but the run gets no instructions"),
        "{}",
        error.issues[0].message
    );
    assert_eq!(f.conversations().len(), 1, "Pi started again");
}

/// Pi shows a plugin's skill without its namespace, so the preloaded skill's block names it so.
#[tokio::test]
async fn pi_names_a_preloaded_plugin_skill_without_its_namespace() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    fs::write(
        f.project().join("pandra.toml"),
        "name = \"reviewer\"\n\n[plugins.superpowers]\npath = \"superpowers\"\n",
    )
    .expect("write pandra.toml");
    let skill = f.project().join("superpowers/skills/brainstorming");
    fs::create_dir_all(&skill).expect("create the skill");
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: brainstorming\ndescription: d\n---\nThink first.\n",
    )
    .expect("write SKILL.md");
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = [\"superpowers:brainstorming\"]\n",
        f.identity()
    ));

    let outcome = f.run_in(&f.context(&[]), request("Review it.")).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [conversation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        passed(&conversation, "--append-system-prompt"),
        format!(
            "{PRELOAD_NOTE}\n\n<skill>\n<name>brainstorming</name>\n---\nname: brainstorming\ndescription: d\n---\nThink first.\n\n</skill>\n"
        )
    );
}

/// The `review` skill's `SKILL.md` in the preload tests, at its first and its changed text.
const REVIEW_MD: &str = "---\nname: review\ndescription: d\n---\nReview it.\n";
const REVIEW_CHANGED: &str = "---\nname: review\ndescription: d\n---\nReview it again.\n";

/// The `SKILL.md` of the Pandra-level skill `review` of `f`, beside its configuration file, which
/// a resume reads anew, unlike the package's skills, which it reads from the stored package.
fn review_md(f: &RunFixture) -> PathBuf {
    f.temp.path().join("skills/review/SKILL.md")
}

/// A Pi run with the Pandra-level skills `review` and `simplify`, preloading `review` from the
/// agent's table.
async fn preloading_review() -> RunFixture {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    for (name, text) in [
        ("review", REVIEW_MD),
        (
            "simplify",
            "---\nname: simplify\ndescription: d\n---\nSimplify.\n",
        ),
    ] {
        let dir = f.temp.path().join("skills").join(name);
        fs::create_dir_all(&dir).expect("create the skill");
        fs::write(dir.join("SKILL.md"), text).expect("write SKILL.md");
    }
    f.configure(&format!(
        "[defaults]\nskill-sources = [\"pandra\"]\n\n[agents.\"{}\"]\npreload-skills = [\"review\"]\n",
        f.identity()
    ));
    f
}

/// A resume passes the session's first preload text, byte for byte, after the list names other
/// skills and the preloaded skill changed, and warns of nothing.
#[tokio::test]
async fn a_resume_passes_the_sessions_first_preloads() {
    let f = preloading_review().await;
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    f.configure(&format!(
        "[defaults]\nskill-sources = [\"pandra\"]\n\n[agents.\"{}\"]\n\
         preload-skills = [\"simplify\", \"typo\"]\n",
        f.identity()
    ));
    fs::write(review_md(&f), REVIEW_CHANGED).expect("change the skill");
    f.play(&Scenario::pi_resumed("Again."));

    let resumed = resume_again(&f, &created, Some(PermissionMode::Bypass)).await;

    assert_eq!(
        resumed.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [first, second] = f.conversations().try_into().expect("two conversations");
    let block = format!(
        "Describe what the agent does and how.\n\n{PRELOAD_NOTE}\n\n<skill>\n<name>review</name>\n{REVIEW_MD}\n</skill>\n"
    );
    assert_eq!(passed(&first, "--append-system-prompt"), block);
    assert_eq!(passed(&second, "--append-system-prompt"), block);
    let warned: Vec<IssueCode> = f
        .warnings()
        .iter()
        .map(|issue| issue.code)
        .filter(|code| *code == IssueCode::PreloadSkillNotFound)
        .collect();
    assert_eq!(warned, []);
}

/// A resume whose kept preload text is gone, or is longer or shorter than the record says, fails
/// with `record_invalid` before Pi starts.
#[tokio::test]
async fn a_resume_whose_kept_preload_is_gone_is_record_invalid() {
    let removed: fn(&Path) = |path| fs::remove_file(path).expect("remove the kept text");
    let grown: fn(&Path) = |path| {
        let mut text = fs::read(path).expect("read the kept text");
        text.push(b'x');
        fs::write(path, text).expect("grow the kept text");
    };
    let cut: fn(&Path) = |path| {
        let mut text = fs::read(path).expect("read the kept text");
        text.pop();
        fs::write(path, text).expect("cut the kept text");
    };
    let rows = [
        ("removed", removed),
        ("grown by one byte", grown),
        ("cut by one byte", cut),
    ];
    for (row, change) in rows {
        let f = preloading_review().await;
        let created = f.run(request("Review it.")).await;
        assert_eq!(
            created.result.outcome,
            Outcome::Completed,
            "{row}: {:?}",
            f.errors()
        );
        let session = created.result.session_id.expect("a session");
        change(
            &f.data_dir()
                .join("sessions")
                .join(session.to_string())
                .join("preload.md"),
        );

        let resumed = resume_again(&f, &created, Some(PermissionMode::Bypass)).await;

        assert_eq!(resumed.result.outcome, Outcome::Failed, "{row}");
        assert_eq!(f.last_error().code, ErrorCode::RecordInvalid, "{row}");
        assert_eq!(f.conversations().len(), 1, "{row}: Pi started");
    }
}

/// Pi takes its system prompt anew at each launch, so a resume records only its own instructions
/// and none of the first launch's.
#[tokio::test]
async fn a_pi_resume_records_only_its_own_instructions() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    f.configure(INSTRUCTIONS_ON);
    fs::write(f.temp.path().join("AGENTS.md"), AGENTS_MD).expect("write AGENTS.md");
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    fs::write(f.temp.path().join("AGENTS.md"), "Be terse.\n").expect("change AGENTS.md");
    f.play(&Scenario::pi_resumed("Again."));

    let resumed = resume_again(&f, &created, Some(PermissionMode::Bypass)).await;

    assert_eq!(
        resumed.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let sessions = f.sessions();
    let session = created.result.session_id.expect("a session");
    let run = f.record(&session).runs.last().expect("the resume").run_id;
    let added = sessions
        .read_run(&run)
        .expect("readable")
        .expect("the resume's record")
        .added;
    let digests: Vec<String> = added
        .instructions
        .into_iter()
        .map(|instructions| instructions.sha256)
        .collect();
    assert_eq!(
        digests,
        [pandra_package::Digest::sha256(b"Be terse.\n").hex()]
    );
    assert_eq!(added.first_launch_instructions, []);
}
