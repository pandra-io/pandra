//! What `agent list` reports from the configuration: the selected target's harness, the agent's own
//! unsupported keys, and a clean file that stops nothing.

use pandra_state::testing::run_record;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{make_unreadable, make_writable, stored_package_dir};
use crate::config_common::block_on;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, InitRequest, LoadRequest, LockfileMode,
    agent_load, agent_ls, build, build_project, built_readiness, config_show_agent, init,
    is_configuration_gap,
};
use pandra_protocol::{AgentEntry, IssueCode, LocalName, RunId};
use pandra_state::{RunAncestry, Sessions};
use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env};
use serde_json::json;

mod remove_older;
mod unusable;

fn home(temp: &TempDir) -> PathBuf {
    temp.path().join("home")
}

fn context(
    temp: &TempDir,
    dir: &Path,
    options: ContextOptions,
) -> Result<Context, pandra_ops::OpError> {
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .var("PATH", temp.path().join("bin"))
        .options(options)
        .build()
}

/// A project `reviewer`, built into the store under that name.
fn stored_agent(temp: &TempDir) -> PathBuf {
    stored_as(temp, "reviewer")
}

/// A project `name`, built into the store under that name.
fn stored_as(temp: &TempDir, name: &str) -> PathBuf {
    let dir = temp.path().join(name);
    fs::create_dir(&dir).expect("create the project directory");
    let cx = context(temp, &dir, ContextOptions::default()).expect("a context");
    block_on(init(&cx, InitRequest::default())).expect("init");
    block_on(build(
        &cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new(name).expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build");
    dir
}

/// Writes the configuration at the default location.
fn configure(temp: &TempDir, text: &str) {
    let dir = home(temp).join(".config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("config.toml"), text).expect("write the configuration");
}

/// The one agent `agent list` lists with `config` as the configuration.
fn listed(temp: &TempDir, dir: &Path, config: &str) -> AgentEntry {
    configure(temp, config);
    let cx = context(temp, dir, ContextOptions::default()).expect("a context");
    let mut agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents;
    assert_eq!(agents.len(), 1, "{agents:?}");
    agents.remove(0)
}

fn codes(entry: &AgentEntry) -> Vec<IssueCode> {
    entry.blockers.iter().map(|issue| issue.code).collect()
}

#[test]
fn blockers_follow_the_configuration() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);

    // Pi has no permission checks: an agent that would run it with them is not ready.
    let pi = "[targets.p]\nharness = \"pi\"\n\n[agents.\"reviewer\"]\ntarget = \"p\"\n";
    let checked = listed(&temp, &dir, pi);
    assert!(
        codes(&checked).contains(&IssueCode::PermissionModeUnavailable),
        "{:?}",
        checked.blockers
    );
    let skipped = listed(
        &temp,
        &dir,
        &format!("{pi}\n[harnesses.pi]\npermission-mode = \"bypass\"\n"),
    );
    assert!(
        !codes(&skipped).contains(&IssueCode::PermissionModeUnavailable),
        "{:?}",
        skipped.blockers
    );

    let clean = listed(&temp, &dir, "[defaults]\npermission-mode = \"auto\"\n");
    assert!(clean.ready, "{:?}", clean.blockers);
    assert_eq!(clean.harness.as_deref(), Some("claude-code"));
}

/// With several harnesses installed and nothing that selects one, a run that cannot ask refuses,
/// so the listing names no harness and has the run's error as a blocker; a default target
/// selects one.
#[test]
fn several_harnesses_and_no_choice_block() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
    let dir = stored_agent(&temp);

    let unchosen = listed(&temp, &dir, "[defaults]\npermission-mode = \"auto\"\n");
    let chosen = listed(
        &temp,
        &dir,
        "[defaults]\npermission-mode = \"auto\"\ntarget = \"c\"\n\n[targets.c]\nharness = \"codex\"\n",
    );

    assert_eq!(unchosen.harness, None);
    assert!(!unchosen.ready);
    assert_eq!(codes(&unchosen), [IssueCode::HarnessAmbiguous]);
    assert_eq!(
        unchosen.blockers[0].details,
        Some(json!({ "candidates": ["claude-code", "codex"] }))
    );
    assert_eq!(chosen.harness.as_deref(), Some("codex"));
    assert!(
        !codes(&chosen).contains(&IssueCode::HarnessAmbiguous),
        "{:?}",
        chosen.blockers
    );

    // On the VM, where a pinned version names the Linux build, the choice is as ambiguous.
    let vm = listed(
        &temp,
        &dir,
        "[defaults]\npermission-mode = \"auto\"\nbackend = \"vm\"\n\n\
         [harnesses.claude-code]\nversion = \"2.1.285\"\n\n[harnesses.codex]\nversion = \"0.167.0\"\n",
    );
    assert_eq!(vm.harness, None);
    assert!(
        codes(&vm).contains(&IssueCode::HarnessAmbiguous),
        "{:?}",
        vm.blockers
    );
}

/// With several harnesses and nothing that selects one, a blocker is one the run would meet
/// whichever is chosen: a variable that only one harness's table sets blocks the other alone, so
/// it is not listed, whichever harness comes first, while one that nothing sets is.
#[test]
fn an_ambiguous_harness_lists_what_blocks_every_candidate() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
    let dir = stored_agent(&temp);
    rebuild_with(
        &temp,
        &dir,
        "\n[env.TOKEN_ONE]\nrequired = true\n\n[env.TOKEN_TWO]\nrequired = true\n\n[env.NOWHERE]\nrequired = true\n",
    );

    let entry = listed(
        &temp,
        &dir,
        "[defaults]\npermission-mode = \"auto\"\n\n[harnesses.codex.env]\nTOKEN_ONE = \"1\"\n\n[harnesses.claude-code.env]\nTOKEN_TWO = \"1\"\n",
    );

    let blockers: Vec<_> = entry
        .blockers
        .iter()
        .map(|issue| {
            (
                issue.code,
                issue.details.as_ref().map(|d| d["name"].clone()),
            )
        })
        .collect();
    assert_eq!(
        blockers,
        [
            (IssueCode::HarnessAmbiguous, Some(serde_json::Value::Null)),
            (IssueCode::EnvMissing, Some(json!("NOWHERE"))),
        ]
    );
}

#[test]
fn replace_without_instructions_blocks() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    let replace = "[agents.\"reviewer\"]\ninstructions-mode = \"replace\"\n";

    let with_instructions = listed(&temp, &dir, replace);
    assert!(with_instructions.ready, "{:?}", with_instructions.blockers);

    let definition = dir.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("[[instructions]]\npath = \"instructions.md\"\n", ""),
    )
    .expect("write pandra.toml");
    rebuild_with(&temp, &dir, "");
    let without = listed(&temp, &dir, replace);
    assert_eq!(codes(&without), [IssueCode::InstructionsMissing]);
    assert!(!without.ready);

    // The Pandra-level text beside the configuration file, once a source adds it, is
    // instructions too, and a broken one is what every run fails on.
    let agents_md = home(&temp).join(".config/pandra/AGENTS.md");
    fs::write(&agents_md, "Be brief.\n").expect("write AGENTS.md");
    assert!(!listed(&temp, &dir, replace).ready, "no source adds it");
    let added = format!("[defaults]\ninstruction-sources = [\"pandra\"]\n\n{replace}");
    let pandra_level = listed(&temp, &dir, &added);
    assert!(pandra_level.ready, "{:?}", pandra_level.blockers);
    fs::write(&agents_md, b"Be brief.\n\xc3\x28\n").expect("write AGENTS.md");
    let broken = listed(&temp, &dir, &added);
    assert_eq!(codes(&broken), [IssueCode::ConfigurationInvalid]);
    assert!(!broken.ready);

    // A listing knows no workspace and reads no harness's home, so a source it cannot read
    // leaves the check to the launch.
    fs::remove_file(&agents_md).expect("remove AGENTS.md");
    for source in ["home", "repo"] {
        let config = format!("[defaults]\ninstruction-sources = [\"{source}\"]\n\n{replace}");
        let listing = listed(&temp, &dir, &config);
        assert!(listing.ready, "{source}: {:?}", listing.blockers);
    }

    // The skill guide is instructions, except on Codex, which gets no guide.
    let guide = "[defaults]\ninstruction-sources = [\"skill-guide\"]\n";
    let listing = listed(&temp, &dir, &format!("{guide}\n{replace}"));
    assert!(listing.ready, "{:?}", listing.blockers);
    let codex = format!(
        "{guide}\n[targets.c]\nharness = \"codex\"\n\n[agents.\"reviewer\"]\ninstructions-mode = \"replace\"\ntarget = \"c\"\n"
    );
    let listing = listed(&temp, &dir, &codex);
    assert!(
        codes(&listing).contains(&IssueCode::InstructionsMissing),
        "{:?}",
        listing.blockers
    );

    // A skill to preload is instructions, as `home` and `repo` are: the listing does not look
    // the skill up.
    let preload =
        "[agents.\"reviewer\"]\ninstructions-mode = \"replace\"\npreload-skills = [\"review\"]\n";
    let listing = listed(&temp, &dir, preload);
    assert!(listing.ready, "{:?}", listing.blockers);
}

/// Rebuilds the stored agent of `dir` after appending `tables` to its `pandra.toml`.
fn rebuild_with(temp: &TempDir, dir: &Path, tables: &str) {
    let definition = dir.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(tables);
    fs::write(&definition, text).expect("write pandra.toml");
    let cx = context(temp, dir, ContextOptions::default()).expect("a context");
    block_on(build(
        &cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new("reviewer").expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build");
}

#[test]
fn agent_ls_blockers_name_inputs() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    rebuild_with(
        &temp,
        &dir,
        r#"
[mcp-servers.notes]
url = "https://notes.example/mcp"

[mcp-servers.notes.headers]
X-Region = "{region}"

[mcp-servers.notes.inputs.region]
default = "eu"
"#,
    );

    let defaulted = listed(&temp, &dir, "");
    assert!(defaulted.ready, "{:?}", defaulted.blockers);

    rebuild_with(
        &temp,
        &dir,
        r#"
[mcp-servers.search]
url = "https://search.example.com/mcp"

[mcp-servers.search.headers]
Authorization = "Bearer {token}"

[mcp-servers.search.inputs.token]
secret = true
required = true
"#,
    );
    let missing = listed(&temp, &dir, "");
    assert_eq!(codes(&missing), [IssueCode::InputMissing], "the token");
    assert!(!missing.ready, "an agent that cannot start");
}

/// A stored agent's bundled server is listed as a run plans it: ready when its runtime is
/// found, and blocked by the missing runtime otherwise.
#[test]
fn a_stored_bundle_needs_its_runtime() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    rebuild_with(&temp, &dir, &crate::common::bundle::notes(&dir, "node"));
    let node = temp.path().join("tools/node");
    fs::create_dir_all(node.parent().expect("a parent")).expect("create the tools");
    fs::write(&node, "#!/bin/sh\n").expect("write node");
    fs::set_permissions(&node, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make it executable");

    let configured = listed(
        &temp,
        &dir,
        &format!("[runners]\nnode = \"{}\"\n", node.display()),
    );
    let missing = listed(&temp, &dir, "");

    assert!(configured.ready, "{:?}", configured.blockers);
    assert_eq!(codes(&missing), [IssueCode::RunnerMissing]);
}

/// An allowance of the bundled server that holds no digest, as a project's run writes it: a
/// project whose code changed since is still allowed, and a stored package, whose run compares
/// the code, has a server that changed.
#[test]
fn only_a_project_lists_its_bundle_without_comparing_the_code() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    rebuild_with(
        &temp,
        &dir,
        &format!(
            "{}env.NOTES_TOKEN = \"{{token}}\"\n\n[mcp-servers.notes.inputs.token]\nsecret = true\nrequired = true\n",
            crate::common::bundle::notes(&dir, "binary")
        ),
    );
    let allowed = |identity: &str| {
        format!(
            "[secrets.notes-token]\nenv = \"NOTES_TOKEN\"\n\n[mcp.notes-work]\ninputs.token = {{ secret = \"notes-token\" }}\n\n[agents.\"{identity}\"]\nmcp.notes = \"notes-work\"\n\n[allowed-servers.\"{identity}\".notes]\ninputs = {{ token = {{ secret = \"notes-token\" }} }}\nmethod = \"bundle\"\nargs = [\"--root\", \"${{SERVER_ROOT}}\"]\n"
        )
    };

    let stored = listed(&temp, &dir, &allowed("reviewer"));
    fs::write(dir.join("servers/notes/bin/notes"), "changed\n").expect("change the code");
    let project = fs::canonicalize(&dir).expect("the project");
    configure(&temp, &allowed(project.to_str().expect("UTF-8")));
    let cx = context(&temp, &dir, ContextOptions::default()).expect("a context");
    let built = block_on(build_project(&cx, &dir, LockfileMode::Frozen)).expect("build");
    let listed_project = built_readiness(&cx, &built).expect("readiness");

    assert_eq!(codes(&stored), [IssueCode::McpServerChanged]);
    assert!(listed_project.is_ready(), "{:?}", listed_project.blockers);
}

#[test]
fn a_server_its_first_run_allows_blocks_nothing() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    rebuild_with(
        &temp,
        &dir,
        r#"
[mcp-servers.search]
url = "https://search.example.com/mcp"

[mcp-servers.search.headers]
X-Region = "{region}"

[mcp-servers.search.inputs.region]
required = true
"#,
    );
    // An assignment written by hand, which no record allows yet: its run records it.
    let not_allowed = listed(
        &temp,
        &dir,
        "[mcp.search-eu]\ninputs.region = \"eu\"\n\n[agents.reviewer]\nmcp.search = \"search-eu\"\n",
    );
    assert_eq!(codes(&not_allowed), []);
    assert!(not_allowed.ready);
}

/// Writes a run record at `depth` under the default limits and returns its ID.
fn parent_run(temp: &TempDir, depth: u32) -> String {
    let id: RunId = format!("{:032x}", 1).parse().expect("32 hex digits");
    let root: RunId = format!("{:032x}", 2).parse().expect("32 hex digits");
    let mut record = run_record(id);
    if depth > 0 {
        record.ancestry = RunAncestry {
            parent_run: Some(root),
            parent_session: None,
            root_run: root,
            depth,
        };
    }
    let cx = context(temp, temp.path(), ContextOptions::default()).expect("a context");
    Sessions::open(cx.dirs())
        .expect("open the sessions")
        .write_run(&record)
        .expect("write the record");
    id.to_string()
}

/// The one agent `agent list` lists in an invocation whose parent run is `parent`.
fn listed_nested(temp: &TempDir, dir: &Path, parent: &str) -> AgentEntry {
    let cx = ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .var("PATH", temp.path().join("bin"))
        .var("PANDRA_RUN_ID", parent)
        .build()
        .expect("a context");
    let mut agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents;
    assert_eq!(agents.len(), 1, "{agents:?}");
    agents.remove(0)
}

#[test]
fn a_nested_listing_reports_the_depth_limit() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    configure(&temp, "");

    // A run at depth 0 may start a child at depth 1, the default maximum.
    let below = listed_nested(&temp, &dir, &parent_run(&temp, 0));
    assert!(below.ready, "{:?}", below.blockers);

    // A run at depth 1 may not.
    let at = listed_nested(&temp, &dir, &parent_run(&temp, 1));
    assert_eq!(codes(&at), [IssueCode::NestingDepthExceeded]);
    assert_eq!(
        at.blockers[0].details,
        Some(json!({"depth": 2, "max_depth": 1}))
    );
    assert!(!at.ready);

    // A parent without a record gives no depth.
    let unknown = listed_nested(&temp, &dir, &format!("{:032x}", 9));
    assert_eq!(codes(&unknown), [IssueCode::ParentRunNotFound]);
    assert_eq!(
        unknown.blockers[0].details,
        Some(json!({"reason": "no_record"}))
    );
    assert!(!unknown.ready);
}

#[test]
fn blockers_are_gaps_or_not() {
    struct Row {
        code: IssueCode,
        gap: bool,
        harness: bool,
        tables: &'static str,
        loaded: bool,
    }
    let search = "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\n\n[mcp-servers.search.headers]\nAuthorization = \"Bearer {token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n";
    let rows = [
        Row {
            code: IssueCode::InputMissing,
            gap: true,
            harness: true,
            tables: search,
            loaded: false,
        },
        Row {
            code: IssueCode::EnvMissing,
            gap: true,
            harness: true,
            tables: "\n[env.NOWHERE]\nrequired = true\n",
            loaded: false,
        },
        Row {
            code: IssueCode::PackageNotApproved,
            gap: false,
            harness: true,
            tables: "",
            loaded: true,
        },
        Row {
            code: IssueCode::HarnessNotFound,
            gap: false,
            harness: false,
            tables: "",
            loaded: false,
        },
    ];
    for row in rows {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        if row.harness {
            HarnessFixture::install(&bin, &Scenario::answer("ok"));
        }
        let dir = stored_agent(&temp);
        rebuild_with(&temp, &dir, row.tables);
        configure(&temp, "");
        let cx = context(&temp, &dir, ContextOptions::default()).expect("a context");
        let agent = if row.loaded {
            // Another package than the built one, which a load of the same digest would rename.
            fs::write(dir.join("instructions.md"), "Loaded.\n").expect("edit the instructions");
            block_on(build(
                &cx,
                BuildRequest {
                    project: None,
                    output: BuildOutput::File("reviewer.agent.tar".into()),
                    lockfile: LockfileMode::Frozen,
                },
            ))
            .expect("build the file");
            block_on(agent_load(
                &cx,
                LoadRequest {
                    file: "reviewer.agent.tar".into(),
                    name: Some(LocalName::try_new("copy").expect("a name")),
                },
            ))
            .expect("load");
            "copy"
        } else {
            "reviewer"
        };
        let listed = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
            .expect("list")
            .agents
            .into_iter()
            .find(|entry| entry.agent == agent)
            .expect("listed");

        assert!(
            codes(&listed).contains(&row.code),
            "{:?}: {:?}",
            row.code,
            listed.blockers
        );
        assert_eq!(is_configuration_gap(row.code), row.gap, "{:?}", row.code);
        let shown = block_on(config_show_agent(&cx, agent.to_owned())).expect("shown");
        assert_eq!(shown.complete, !row.gap, "{:?}: {:?}", row.code, shown.gaps);
    }
}

/// An agent the configuration runs in a VM is not ready on a machine that cannot run one, as its
/// run refuses; on the host it is.
#[cfg(target_os = "linux")]
#[test]
fn a_vm_agent_needs_a_machine_that_runs_one() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);

    let on_vm = listed(&temp, &dir, "[defaults]\nbackend = \"vm\"\n");
    let on_host = listed(&temp, &dir, "[defaults]\nbackend = \"host\"\n");

    assert_eq!(
        (codes(&on_vm), on_vm.ready, on_host.ready),
        (vec![IssueCode::BackendUnsupported], false, true)
    );
}

/// On a machine that runs a VM, an agent the configuration runs in one is listed by the VM's own
/// checks: offline, each part the run cannot download blocks it; with every part present, the
/// Linux build of the pinned version stands for a host harness the machine lacks.
#[test]
fn a_vm_agent_is_listed_by_the_vms_checks() {
    let temp = TempDir::new();
    let guest = TempDir::new();
    fs::create_dir(temp.path().join("bin")).expect("create an empty PATH");
    let dir = stored_agent(&temp);
    let options = |network| ContextOptions {
        network,
        test_guest: Some(pandra_ops::testing::test_guest(guest.path())),
        ..ContextOptions::default()
    };
    let list = |network| {
        let cx = context(&temp, &dir, options(network)).expect("a context");
        let mut agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
            .expect("list")
            .agents;
        agents.remove(0)
    };
    let pinned = "[defaults]\nbackend = \"vm\"\n[harnesses.claude-code]\nversion = \"2.1.311\"\n";

    configure(&temp, pinned);
    let offline = list(pandra_fs::NetworkMode::Offline);

    let cx = context(&temp, &dir, options(pandra_fs::NetworkMode::Offline)).expect("a context");
    let staged = pandra_ops::testing::stage_vm(
        &cx,
        (pandra_protocol::HarnessKind::ClaudeCode, "2.1.311"),
        &temp.path().join("vm-parts"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage the VM's parts");
    configure(&temp, &format!("{staged}\n[defaults]\nbackend = \"vm\"\n"));
    let ready = list(pandra_fs::NetworkMode::Offline);

    assert_eq!(
        (
            codes(&offline).contains(&IssueCode::VmAssetMissing),
            offline.ready,
            offline.harness.as_deref()
        ),
        (true, false, Some("claude-code")),
        "{:?}",
        offline.blockers
    );
    assert_eq!(
        (ready.ready, ready.harness.as_deref()),
        (true, Some("claude-code")),
        "{:?}",
        ready.blockers
    );

    // A model on the host's loopback stops a VM run in its network plan, which the listing runs.
    configure(
        &temp,
        &format!(
            "{staged}\n[defaults]\nbackend = \"vm\"\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\nenv.ANTHROPIC_BASE_URL = \"http://localhost:11434\"\n\n[secrets.k]\ncommand = \"printf v\"\n"
        ),
    );
    let loopback = list(pandra_fs::NetworkMode::Offline);
    assert!(!loopback.ready, "{:?}", loopback.blockers);
    assert!(
        loopback
            .blockers
            .iter()
            .any(|issue| issue.code == IssueCode::NotSupportedYet
                && issue.message.contains("this computer's loopback")),
        "{:?}",
        loopback.blockers
    );

    // Without a pin, the host's managed installation names the version, whose Linux build the
    // run lacks offline.
    let managed = cx.dirs().data_dir().join("harnesses/claude-code/2.1.290");
    fs::create_dir_all(&managed).expect("the managed installation");
    HarnessFixture::install_managed(&managed, &Scenario::answer("ok"));
    configure(
        &temp,
        &format!("{}[defaults]\nbackend = \"vm\"\n", unpinned(&staged)),
    );
    let from_host = list(pandra_fs::NetworkMode::Offline);
    let parts: Vec<&str> = from_host
        .blockers
        .iter()
        .filter(|issue| issue.code == IssueCode::VmAssetMissing)
        .filter_map(|issue| issue.details.as_ref()?["part"].as_str())
        .collect();
    assert_eq!(
        (parts, from_host.ready),
        (vec!["harness"], false),
        "{:?}",
        from_host.blockers
    );

    // A package's server on the host's loopback stops the run in its network plan too, from the
    // servers the listing plans.
    configure(&temp, &format!("{staged}\n[defaults]\nbackend = \"vm\"\n"));
    rebuild_with(
        &temp,
        &dir,
        "\n[mcp-servers.near]\nurl = \"http://localhost:8080/mcp\"\n",
    );
    let server = list(pandra_fs::NetworkMode::Offline);
    assert!(
        server
            .blockers
            .iter()
            .any(|issue| issue.code == IssueCode::NotSupportedYet
                && issue
                    .message
                    .contains("MCP server near is served on this computer's loopback")),
        "{:?}",
        server.blockers
    );
}

/// `staged`, the configuration's lines that name the staged parts, without the harness's pin.
fn unpinned(staged: &str) -> String {
    let mut kept = String::new();
    let mut in_harness = false;
    for line in staged.lines() {
        if line.starts_with('[') {
            in_harness = line.starts_with("[harnesses.");
        }
        if !in_harness {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// A VM agent is not ready while the host's interface addresses cannot be read, as its run's
/// plan refuses it.
#[test]
fn unreadable_host_addresses_block_a_vm_agent() {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(&temp);
    configure(
        &temp,
        "[defaults]\npermission-mode = \"auto\"\nbackend = \"vm\"\n\n[harnesses.claude-code]\nversion = \"2.1.285\"\n",
    );
    let options = ContextOptions {
        test_guest: Some(pandra_ops::testing::test_guest(&temp.path().join("guest"))),
        failpoints: std::collections::HashSet::from([
            pandra_ops::Failpoint::HostAddressesUnreadable,
        ]),
        ..ContextOptions::default()
    };
    let cx = context(&temp, &dir, options).expect("a context");

    let entry = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents
        .remove(0);

    let unreadable: Vec<&str> = entry
        .blockers
        .iter()
        .filter(|issue| issue.code == IssueCode::IoError)
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        unreadable,
        ["the host's addresses cannot be read: EIO: I/O error"]
    );
}

/// `reviewer` and `writer` built into the store, with a harness and a configuration that stop
/// neither, and a context in `reviewer`'s project: the context and `reviewer`'s digest.
fn two_agents(temp: &TempDir) -> (Context, pandra_package::Digest) {
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create the harness directory");
    HarnessFixture::install(&bin, &Scenario::answer("ok"));
    let dir = stored_agent(temp);
    stored_as(temp, "writer");
    configure(temp, "[defaults]\npermission-mode = \"auto\"\n");
    let cx = context(temp, &dir, ContextOptions::default()).expect("a context");
    let digest = pandra_state::Store::read_only(cx.dirs())
        .names()
        .expect("the names")
        .get(&LocalName::try_new("reviewer").expect("a name"))
        .expect("reviewer is stored")
        .digest;
    (cx, digest)
}

/// The entry of `agents` for `agent`.
fn entry<'a>(agents: &'a [AgentEntry], agent: &str) -> &'a AgentEntry {
    agents
        .iter()
        .find(|entry| entry.agent == agent)
        .unwrap_or_else(|| panic!("{agent} in {agents:?}"))
}

#[test]
fn an_unreadable_package_is_not_ready() {
    let temp = TempDir::new();
    let (cx, digest) = two_agents(&temp);
    make_unreadable(&cx, &digest);

    let agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("the listing succeeds")
        .agents;

    let reviewer = entry(&agents, "reviewer");
    assert!(!reviewer.ready);
    assert_eq!(codes(reviewer), [IssueCode::StoreCorrupt]);
    let start = format!("the local store's copy of reviewer ({digest}) cannot be read: ");
    assert!(
        reviewer.blockers[0].message.starts_with(&start),
        "{}",
        reviewer.blockers[0].message
    );
    let writer = entry(&agents, "writer");
    assert!(writer.ready, "{:?}", writer.blockers);
}

#[test]
fn a_missing_manifest_keeps_the_row() {
    let temp = TempDir::new();
    let (cx, digest) = two_agents(&temp);
    let dir = stored_package_dir(&cx, &digest);
    make_writable(&dir);
    fs::remove_file(dir.join("agent.json")).expect("remove the manifest");

    let agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("the listing succeeds")
        .agents;

    let reviewer = entry(&agents, "reviewer");
    assert_eq!(reviewer.description, None);
    assert_eq!(codes(reviewer).first(), Some(&IssueCode::StoreCorrupt));
}

#[test]
fn a_listing_writes_nothing() {
    let temp = TempDir::new();
    let cx = context(&temp, temp.path(), ContextOptions::default()).expect("a context");

    let agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("listed")
        .agents;

    assert_eq!(agents, []);
    let data = cx.dirs().data_dir();
    assert_eq!(
        fs::read_dir(data).map_or(0, Iterator::count),
        0,
        "{}",
        data.display()
    );
}
