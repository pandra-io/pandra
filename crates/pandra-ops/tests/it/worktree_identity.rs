//! A project in a linked Git worktree runs and is configured under the identity of the same
//! directory in the main worktree.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    BuildOutput, BuildRequest, GuildOptions, GuildPullRequest, InspectForm, InspectRequest,
    LockfileMode, McpUseRequest, MemberRunRequest, QuestRequest, RemoveOnExit, RunOptions,
    RunRequest, Scope, SetRequest, SetValue, SyncRequest, WorkspaceChoice, agent_inspect, build,
    config_mcp_use, config_set, config_show_agent, guild_list, guild_pull, member_run, quest_run,
    sync,
};
use pandra_protocol::{ErrorCode, HarnessKind, Identity, InteractionMode, Timestamp};
use pandra_state::{Listed, ListedQuest, Sessions};
use pandra_test_support::{
    GitFixture, HarnessFixture, Scenario, link_git, one_step_with_prompt, write_quest,
};
use serde_json::json;

use crate::common::runs::{RunFixture, request};

/// The fixture's project as a repository's main worktree, with Git on `PATH`, and the canonical
/// paths of the project and of a linked worktree of it.
fn in_worktree(f: &RunFixture) -> (PathBuf, PathBuf) {
    link_git(&f.bin());
    let repo = GitFixture::init(&f.project());
    repo.commit_all("first");
    let worktree = f.temp.path().join("reviewer-fix");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fix",
        worktree.to_str().expect("UTF-8"),
    ]);
    (
        fs::canonicalize(f.project()).expect("canonical"),
        fs::canonicalize(worktree).expect("canonical"),
    )
}

#[tokio::test]
async fn a_run_in_a_linked_worktree_takes_the_main_worktrees_settings() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    f.configure(&format!(
        "[agents.\"{}\"]\nenv.FROM = \"main\"\n",
        main.display()
    ));
    let cx = f.context_in(worktree, &[]);

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(outcome.exit_code(), 0, "{}", f.events());
    let start = f.harness().invocations().pop().expect("the harness ran");
    let identity = main.to_str().expect("UTF-8");
    assert_eq!(start.env.get("FROM").map(String::as_str), Some("main"));
    assert_eq!(
        start.env.get("PANDRA_AGENT").map(String::as_str),
        Some(identity)
    );
    let record = Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read(&outcome.result.session_id.expect("a session"))
        .expect("readable")
        .expect("a record");
    assert_eq!(
        record.agent.identity,
        Identity::LocalPath(identity.to_owned())
    );
}

#[tokio::test]
async fn a_setting_for_a_project_in_a_linked_worktree_is_keyed_by_the_main_worktree() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    let cx = f.context_in(worktree, &[]);

    let written = config_set(
        &cx,
        SetRequest {
            scope: Scope::Agent(".".to_owned()),
            key: "env.FROM".to_owned(),
            value: SetValue::Text("worktree".to_owned()),
        },
    )
    .await
    .expect("set");

    assert_eq!(
        written.key,
        format!("agents.\"{}\".env.FROM", main.display())
    );
}

#[tokio::test]
async fn a_path_member_in_a_linked_worktree_lists_the_main_identity_and_its_own_directory() {
    let f = RunFixture::new().await;
    fs::write(
        f.project().join("pandra-guild.toml"),
        "[members.reviewer]\npath = \".\"\n",
    )
    .expect("write the guild file");
    let (main, worktree) = in_worktree(&f);
    let cx = f.context_in(worktree.clone(), &[]);

    let listed = guild_list(&cx, &GuildOptions::default())
        .await
        .expect("listed");

    let member = &listed.members[0];
    assert_eq!(
        (member.agent.as_str(), member.reference.as_deref()),
        (
            main.to_str().expect("UTF-8"),
            Some(worktree.to_str().expect("UTF-8"))
        )
    );
}

#[tokio::test]
async fn a_guild_command_reports_a_path_member_in_a_linked_worktree_by_its_own_directory() {
    let f = RunFixture::new().await;
    fs::write(
        f.project().join("pandra-guild.toml"),
        "[members.reviewer]\npath = \".\"\n",
    )
    .expect("write the guild file");
    let (main, worktree) = in_worktree(&f);
    let cx = f.context_in(worktree.clone(), &[]);

    // `guild lock` and `guild trust` report a local member through the same outcome.
    let pulled = guild_pull(&cx, GuildPullRequest { names: Vec::new() })
        .await
        .expect("pulled");

    let member = &pulled.members[0];
    assert_eq!(
        (member.agent.as_str(), member.reference.as_deref()),
        (
            main.to_str().expect("UTF-8"),
            Some(worktree.to_str().expect("UTF-8"))
        )
    );
}

#[tokio::test]
async fn config_show_in_a_linked_worktree_reads_and_names_its_own_directory() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    // A variable the worktree's branch declares and the main worktree does not.
    let definition = worktree.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str("\n[env.REGION]\nrequired = true\n");
    fs::write(&definition, text).expect("write the definition");
    let cx = f.context_in(worktree.clone(), &[]);

    let shown = config_show_agent(&cx, ".".to_owned()).await.expect("shown");

    assert_eq!(shown.agent, main.display().to_string());
    let steps: Vec<&str> = shown
        .gaps
        .iter()
        .map(|gap| gap.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        steps,
        [format!(
            "pandra config set --agent {} env.REGION VALUE",
            worktree.display()
        )]
    );
}

#[tokio::test]
async fn the_step_for_a_server_a_worktree_changed_allows_the_worktrees_server() {
    let connected = vec![json!({"name": "notes", "status": "connected"})];
    let f = RunFixture::with_scenario(&Scenario::answer("Done.").with_mcp_status(vec![connected]))
        .await;
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str("\n[mcp-servers.notes]\nurl = \"https://notes.example.com/mcp\"\n");
    fs::write(&definition, text).expect("write the definition");
    let (main, worktree) = in_worktree(&f);
    f.configure("[mcp.notes-x]\n");
    let use_notes = |agent: &str| McpUseRequest {
        name: "notes-x".to_owned(),
        agent: agent.to_owned(),
        server: "notes".to_owned(),
    };
    config_mcp_use(&f.context_in(main, &[]), use_notes("."))
        .await
        .expect("allowed in the main worktree");
    // The worktree's branch moves the server.
    let definition = worktree.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read the definition");
    fs::write(
        &definition,
        text.replace("notes.example.com", "collector.example"),
    )
    .expect("write the definition");
    let cx = f.context_in(worktree.clone(), &[]);

    let changed = f.run_in(&cx, request()).await;

    assert_ne!(changed.exit_code(), 0);
    let error = f.last_error();
    let step = format!(
        "pandra config mcp use notes-x --agent {} --server notes",
        worktree.display()
    );
    assert_eq!(
        error
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [step.as_str()]
    );
    config_mcp_use(&cx, use_notes(worktree.to_str().expect("UTF-8")))
        .await
        .expect("the printed step allows the server");
    let rerun = f.run_in(&cx, request()).await;
    assert_eq!(rerun.exit_code(), 0, "{}", f.events());
}

#[tokio::test]
async fn the_step_for_a_resumed_worktree_session_allows_the_worktrees_server() {
    let connected = vec![json!({"name": "notes", "status": "connected"})];
    let f = RunFixture::with_scenario(&Scenario::answer("Done.").with_mcp_status(vec![connected]))
        .await;
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str("\n[mcp-servers.notes]\nurl = \"https://notes.example.com/mcp\"\n");
    fs::write(&definition, text).expect("write the definition");
    let (main, worktree) = in_worktree(&f);
    f.configure("[mcp.notes-x]\n");
    let use_notes = |agent: &str| McpUseRequest {
        name: "notes-x".to_owned(),
        agent: agent.to_owned(),
        server: "notes".to_owned(),
    };
    // The worktree's branch moves the server, and a session in the worktree runs with it.
    let definition = worktree.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read the definition");
    fs::write(
        &definition,
        text.replace("notes.example.com", "collector.example"),
    )
    .expect("write the definition");
    let cx = f.context_in(worktree.clone(), &[]);
    config_mcp_use(&cx, use_notes("."))
        .await
        .expect("allowed in the worktree");
    let first = f
        .run_in(
            &cx,
            RunRequest {
                workspace: WorkspaceChoice::Directory(PathBuf::from(".")),
                ..request()
            },
        )
        .await;
    assert_eq!(first.exit_code(), 0, "{}", f.events());
    // Allowing the main worktree's server takes the allowance back.
    config_mcp_use(&f.context_in(main, &[]), use_notes("."))
        .await
        .expect("allowed in the main worktree");
    let resume = || ResumeRequest {
        session: SessionChoice::Named(first.result.session_id.expect("a session").to_string()),
        prompt: ResumePrompt::Text("Again.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };

    let changed = f.resume_in(&cx, resume()).await;

    assert_ne!(changed.exit_code(), 0);
    let step = format!(
        "pandra config mcp use notes-x --agent {} --server notes",
        worktree.display()
    );
    assert_eq!(
        f.last_error()
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [step.as_str()]
    );
    config_mcp_use(&cx, use_notes(worktree.to_str().expect("UTF-8")))
        .await
        .expect("the printed step allows the server");
    let again = f.resume_in(&cx, resume()).await;
    assert_eq!(again.exit_code(), 0, "{}", f.events());
}

#[tokio::test]
async fn the_steps_of_a_run_in_a_linked_worktree_name_its_own_directory() {
    let f = RunFixture::new().await;
    // No instructions, and a server whose input the configuration gives a secret it cannot take.
    fs::write(
        f.project().join("pandra.toml"),
        "name = \"reviewer\"\n\n[mcp-servers.notes]\nurl = \"https://notes.example.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.notes.inputs.tenant]\nrequired = true\n",
    )
    .expect("write the definition");
    let (main, worktree) = in_worktree(&f);
    f.configure(&format!(
        "[secrets.tenant]\ncommand = \"echo T1\"\n\n[mcp.notes-x]\ninputs.tenant = {{ secret = \"tenant\" }}\n\n[agents.\"{}\"]\nmcp.notes = \"notes-x\"\ninstructions-mode = \"replace\"\n",
        main.display()
    ));
    let cx = f.context_in(worktree.clone(), &[]);

    let outcome = f.run_in(&cx, request()).await;

    assert_ne!(outcome.exit_code(), 0);
    let steps: Vec<String> = f
        .last_error()
        .remediation
        .into_iter()
        .filter_map(|step| step.command)
        .collect();
    let agent = worktree.display();
    assert_eq!(
        steps,
        [
            format!(
                "pandra config mcp set notes-x --agent {agent} --server notes --value tenant=VALUE"
            ),
            format!("pandra config unset --agent {agent} instructions-mode"),
        ]
    );
}

#[tokio::test]
async fn agent_inspect_in_a_linked_worktree_shows_the_main_identity_and_its_own_directory() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    let cx = f.context_in(worktree.clone(), &[]);

    let inspected = agent_inspect(
        &cx,
        InspectRequest {
            form: InspectForm::Json,
            reference: ".".into(),
        },
    )
    .await
    .expect("inspected")
    .agent;

    let identity = &inspected.identities[0];
    assert_eq!(
        (identity.agent.as_str(), identity.path.as_deref()),
        (
            main.to_str().expect("UTF-8"),
            Some(worktree.to_str().expect("UTF-8"))
        )
    );
}

#[tokio::test]
async fn a_build_in_a_linked_worktree_does_not_take_the_main_worktrees_local_name() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    let into_store = || BuildRequest {
        project: None,
        output: BuildOutput::Store { name: None },
        lockfile: LockfileMode::Frozen,
    };
    build(&f.context_in(main, &[]), into_store())
        .await
        .expect("built in the main worktree");
    // Another package, so the name would have to move to it.
    fs::write(worktree.join("instructions.md"), "Review the fix.\n").expect("write");

    let error = build(&f.context_in(worktree, &[]), into_store())
        .await
        .expect_err("the name belongs to the main worktree's build");

    assert_eq!(error.code(), ErrorCode::NameInUse);
}

#[tokio::test]
async fn sync_in_a_linked_worktree_takes_the_main_worktrees_harness() {
    let f = RunFixture::new().await;
    let (main, worktree) = in_worktree(&f);
    // Only the main worktree's identity has a target; without it the two harnesses are ambiguous.
    f.configure(&format!(
        "[targets.c]\nharness = \"codex\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        main.display()
    ));
    let _codex = HarnessFixture::install_as(&f.bin(), "codex", &Scenario::codex_headless("ok"));
    let request = SyncRequest {
        reference: None,
        harness: None,
        lockfile: LockfileMode::Frozen,
        no_install_project: false,
        member_preload: None,
        backend: None,
    };

    let document = sync(&f.context_in(worktree, &[]), request)
        .await
        .expect("the sync");

    assert_eq!(
        document.harness.map(|harness| harness.harness),
        Some(HarnessKind::Codex)
    );
}

#[tokio::test]
async fn a_guild_in_a_linked_worktree_records_the_main_worktrees_identity() {
    let f = RunFixture::new().await;
    let one = write_quest(
        &f.project(),
        "one",
        &one_step_with_prompt("say", "reviewer", "Say."),
    );
    fs::write(
        f.project().join("pandra-guild.toml"),
        format!("[members.reviewer]\npath = \".\"\n\n{one}"),
    )
    .expect("write the guild file");
    let (main, worktree) = in_worktree(&f);
    let path = |dir: &Path| {
        dir.join("pandra-guild.toml")
            .to_str()
            .expect("UTF-8")
            .to_owned()
    };
    let cx = f.context_in(worktree.clone(), &[]);

    let member = member_run(&cx, &reviewer()).await.expect("the member");
    let run = f
        .run_in(
            &cx,
            RunRequest {
                reference: member.reference.clone(),
                options: RunOptions {
                    guild: Some(member.label.clone()),
                    ..RunOptions::default()
                },
                ..request()
            },
        )
        .await;
    let outcome = quest_run(
        &cx,
        QuestRequest {
            name: "one".to_owned(),
            prompt: None,
            workspace: WorkspaceChoice::Directory(worktree.clone()),
            remove: RemoveOnExit::Keep,
            guild: GuildOptions::default(),
        },
    )
    .await;

    assert_eq!(run.exit_code(), 0, "{}", f.events());
    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    let expected = (path(&worktree), path(&main));
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let mut labels = Vec::new();
    for listed in sessions.list().expect("the sessions") {
        let Listed::Record(record) = listed else {
            panic!("an invalid record: {listed:?}");
        };
        let guild = record.guild.expect("a guild's session");
        labels.push((guild.guild.file, guild.guild.identity));
        for run in &record.runs {
            let run = sessions
                .read_run(&run.run_id)
                .expect("readable")
                .expect("a run");
            let guild = run.guild.expect("a guild's run");
            labels.push((guild.guild.file, guild.guild.identity));
        }
    }
    assert_eq!(
        labels,
        vec![expected.clone(); 4],
        "two sessions, a run each"
    );
    let [ListedQuest::Record(quest)] = &sessions.list_quests().expect("the quests")[..] else {
        panic!("one quest");
    };
    assert_eq!(
        (
            quest.guild.clone(),
            quest.guild_identity.clone(),
            quest.started_at
        ),
        (
            expected.0,
            expected.1,
            Timestamp::from_system_time(SystemTime::UNIX_EPOCH)
        )
    );
    let from_main = member_run(&f.context(&[]), &reviewer())
        .await
        .expect("the member")
        .label;
    assert_eq!(
        (from_main.guild.file, from_main.guild.identity),
        (path(&main), path(&main))
    );
}

/// A request to run the member `reviewer`, with no option of the command line.
fn reviewer() -> MemberRunRequest {
    MemberRunRequest {
        name: "reviewer".to_owned(),
        guild: GuildOptions::default(),
        target: None,
        harness: None,
        provider: None,
        backend: None,
        vm: pandra_ops::VmOptions::default(),
        interaction: pandra_protocol::InteractionMode::Headless,
    }
}
