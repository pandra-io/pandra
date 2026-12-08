use std::fs;
use std::path::PathBuf;

use pandra_harness::HarnessVersion;
use pandra_package::{
    EnvDeclaration, FileMode, Manifest, McpServer, Method, MethodBody, MethodId, Tree,
    write_package_file,
};
use pandra_protocol::ErrorObject;
use pandra_test_support::{GitFixture, HarnessFixture, Scenario, TempDir, hermetic_env, link_git};
use serde_json::Map;

use super::*;
use crate::Context;
use crate::problems::PinnedChange;
use crate::run::RemoveOnExit;
use crate::run::plan::{PinnedOptions, PinnedPrompt, pinned_command};
use crate::run::{OutputSchemaSource, PromptChoice, RunRequest, WorkspaceChoice};
use crate::testing::ContextBuilder;
use crate::{
    BuildOutput, BuildRequest, ContextOptions, InitRequest, LoadRequest, LockfileMode, agent_load,
    build, init,
};
use pandra_config::{Location, SetBy};
use pandra_harness::RootRule;
use pandra_package::Package;
use pandra_protocol::{
    ErrorCode, HarnessKind, InteractionMode, IssueCode, PermissionMode, RunId, SessionId,
};
use serde_json::json;
use std::ffi::OsStr;
use std::path::Path;

/// The directory of the project, where the contexts of these tests start.
fn project_dir(temp: &TempDir) -> PathBuf {
    temp.path().join("reviewer")
}

/// A context in the project directory with its home in `temp`. `path` is the whole `PATH`
/// (none when absent) and `extra` more variables.
fn context(
    temp: &TempDir,
    path: Option<&Path>,
    options: ContextOptions,
    extra: &[(&str, &str)],
) -> Context {
    let dir = project_dir(temp);
    fs::create_dir_all(&dir).expect("create the project directory");
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .vars(path.map(|path| ("PATH", path)))
        .vars(extra.iter().copied())
        .options(options)
        .build()
        .expect("HOME is set")
}

/// Creates the project `reviewer` with `definition` appended to its `pandra.toml`.
async fn project(temp: &TempDir, definition: &str) {
    let cx = context(temp, None, ContextOptions::default(), &[]);
    init(&cx, InitRequest::default()).await.expect("init");
    let file = project_dir(temp).join("pandra.toml");
    let mut text = fs::read_to_string(&file).expect("read the definition");
    text.push_str(definition);
    fs::write(&file, text).expect("write the definition");
}

/// Installs the fake harness, which prints `version`, into `<temp>/bin`.
fn harness(temp: &TempDir, version: &str) -> PathBuf {
    let dir = temp.path().join("bin");
    fs::create_dir_all(&dir).expect("create the harness directory");
    HarnessFixture::install(
        &dir,
        &Scenario {
            version: version.to_owned(),
            steps: Vec::new(),
        },
    );
    dir
}

/// A request to run the project with the prompt `review it`.
fn request(reference: &str) -> RunRequest {
    RunRequest {
        reference: reference.to_owned(),
        prompt: PromptChoice::Text("review it".to_owned()),
        prompt_append: Vec::new(),
        workspace: WorkspaceChoice::Generated,
        name: None,
        remove: RemoveOnExit::Keep,
        provider: None,
        target: None,
        harness: None,
        output_schema: None,
        lockfile: LockfileMode::Frozen,
        interaction: InteractionMode::Headless,
        options: crate::RunOptions::default(),
    }
}

fn run_id() -> RunId {
    format!("{:032x}", 1).parse().expect("32 hex digits")
}

fn session_id() -> SessionId {
    format!("{:032x}", 2).parse().expect("32 hex digits")
}

async fn failure(cx: &Context, request: &RunRequest) -> ErrorObject {
    preflight(cx, request, &run_id(), &session_id())
        .await
        .expect_err("the preflight fails")
        .to_error_object()
}

fn codes(error: &ErrorObject) -> Vec<IssueCode> {
    error.issues.iter().map(|issue| issue.code).collect()
}

fn commands(error: &ErrorObject) -> Vec<&str> {
    error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn invalid_configuration_is_one_error_with_every_problem() {
    let temp = TempDir::new();
    let file = temp.path().join("config.toml");
    fs::write(
        &file,
        "[defaults]\npermision = \"auto\"\ntarget = \"nope\"\n[nested]\nmax-depth = 5000\n",
    )
    .expect("write the configuration");
    let options = ContextOptions {
        config_file: Some(file),
        ..ContextOptions::default()
    };
    // No project, no harness: nothing else is looked at.
    let cx = context(&temp, None, options, &[]);

    let error = failure(&cx, &request("reviewer")).await;

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [
            IssueCode::KeyUnknown,
            IssueCode::ValueInvalid,
            IssueCode::ValueInvalid
        ]
    );
}

#[tokio::test]
async fn missing_named_configuration() {
    let temp = TempDir::new();
    let options = ContextOptions {
        config_file: Some(temp.path().join("absent.toml")),
        ..ContextOptions::default()
    };
    let cx = context(&temp, None, options, &[]);

    let error = failure(&cx, &request("reviewer")).await;

    assert_eq!(error.code, ErrorCode::ConfigurationNotFound);
    assert!(error.message.contains("absent.toml"), "{}", error.message);
    assert!(error.message.contains("--config-file"), "{}", error.message);
}

/// Loads a package file named `reviewer` that has an MCP server with a required input that
/// nothing supplies, and a required variable.
async fn load_package_with_mcp_and_env(temp: &TempDir, cx: &Context) {
    let built = crate::build_project(cx, &project_dir(temp), LockfileMode::Frozen)
        .await
        .expect("build");
    let mut manifest = built.package.manifest().clone();
    let body = Map::from_iter([
        ("type".to_owned(), json!("streamable-http")),
        ("url".to_owned(), json!("https://mcp.example.com/mcp")),
        (
            "headers".to_owned(),
            json!([{"name": "X-Key", "isRequired": true, "isSecret": true}]),
        ),
    ]);
    let id = MethodId::for_body(&MethodBody::Remote(body.clone())).expect("an ID");
    manifest.mcp_servers.insert(
        "docs".parse().expect("a server name"),
        McpServer {
            bundle: None,
            methods: vec![Method {
                id: id.clone(),
                body: MethodBody::Remote(body),
            }],
            default: id,
            registry: None,
            required: false,
        },
    );
    manifest.env.insert(
        "API_TOKEN".parse().expect("a variable name"),
        EnvDeclaration {
            description: None,
            is_required: true,
            is_secret: true,
        },
    );
    load_manifest(temp, cx, &manifest).await;
}

/// Loads a package file named `reviewer` that requires the variables `names`, as a package
/// built by another tool might declare them.
async fn load_package_requiring(temp: &TempDir, cx: &Context, names: &[&str]) {
    let built = crate::build_project(cx, &project_dir(temp), LockfileMode::Frozen)
        .await
        .expect("build");
    let mut manifest = built.package.manifest().clone();
    for name in names {
        manifest.env.insert(
            name.parse().expect("a variable name"),
            EnvDeclaration {
                description: None,
                is_required: true,
                is_secret: false,
            },
        );
    }
    load_manifest(temp, cx, &manifest).await;
}

/// Writes a package of `manifest` with no files and loads it.
async fn load_manifest(temp: &TempDir, cx: &Context, manifest: &Manifest) {
    load_tree(temp, cx, manifest, Tree::new()).await;
}

/// Writes a package of `manifest` with the files of `tree` and loads it.
async fn load_tree(temp: &TempDir, cx: &Context, manifest: &Manifest, tree: Tree) {
    let package = Package::assemble(manifest, tree).expect("a package");
    let bytes = write_package_file(&package.to_oci(), None).expect("a package file");
    let file = temp.path().join("reviewer.agent.tar");
    fs::write(&file, bytes).expect("write the package file");
    agent_load(cx, LoadRequest { file, name: None })
        .await
        .expect("load");
}

/// A reserved name that a package built elsewhere declares has no row in the plan, so the value
/// the shell holds for it, which the run never passes on, is not shown either.
#[tokio::test]
async fn a_reserved_declared_variable_has_no_row() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(
        &temp,
        Some(&bin),
        ContextOptions::default(),
        &[("PANDRA_SECRET_X", "res-93c1")],
    );
    load_package_requiring(&temp, &cx, &["PANDRA_SECRET_X"]).await;

    let document = crate::dry_run(&cx, request("reviewer"))
        .await
        .expect("a plan");

    assert!(
        document
            .problems
            .iter()
            .any(|problem| problem.issue.code == IssueCode::EnvReserved),
        "{:?}",
        document.problems
    );
    let json = serde_json::to_string(&document).expect("serializes");
    assert!(
        !json.contains("res-93c1"),
        "the reserved name's value: {json}"
    );
}

#[tokio::test]
async fn every_problem_is_listed_together() {
    let temp = TempDir::new();
    project(&temp, "").await;
    // No `claude` on PATH.
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    load_package_with_mcp_and_env(&temp, &cx).await;

    let error = failure(&cx, &request("reviewer")).await;

    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(
        codes(&error),
        [
            IssueCode::PackageNotApproved,
            IssueCode::HarnessNotFound,
            IssueCode::EnvMissing,
            IssueCode::InputMissing,
        ]
    );
    // Every problem a person can act on has its step: one install command whose harness the
    // person picks, and, for the secret variable, a logical secret given to the agent, so that nobody pastes
    // the value into a shell history.
    let steps: Vec<(&str, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref().unwrap_or_default(), step.needs_user))
        .collect();
    // The approval's two steps, inspect and trust, come first. The secret is stored under a
    // logical secret first, then given to the agent, so the second step works as printed.
    let pinned = &steps[0].0["pandra agent inspect ".len()..];
    let assign = format!("pandra config set --agent {pinned} env.API_TOKEN --secret api-token");
    assert_eq!(
        &steps[2..6],
        [
            ("pandra harness install HARNESS", false),
            ("pandra config secret set api-token --keychain", true),
            (assign.as_str(), true),
            ("export API_TOKEN=...", true),
        ],
        "{steps:?}"
    );
    assert!(
        error.issues[2].message.contains("a secret"),
        "{}",
        error.issues[2].message
    );
    assert!(
        error.remediation[5].description.contains("secret manager"),
        "{}",
        error.remediation[5].description
    );
    assert!(
        error
            .remediation
            .iter()
            .all(|step| !step.description.contains("later release")),
        "{:?}",
        error.remediation
    );
}

#[tokio::test]
async fn versions_are_checked() {
    let rows = [
        (
            "2.1.284 (Claude Code)",
            Some(IssueCode::HarnessVersionUnsupported),
        ),
        ("garbage", Some(IssueCode::HarnessVersionUnknown)),
        ("2.1.285 (Claude Code)", None),
    ];
    for (printed, want) in rows {
        let temp = TempDir::new();
        project(&temp, "").await;
        let bin = harness(&temp, printed);
        let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);

        let got = preflight(&cx, &request("./"), &run_id(), &session_id()).await;

        match (got, want) {
            (Ok(plan), None) => {
                assert_eq!(plan.harness.version, HarnessVersion::new(2, 1, 285));
                assert_eq!(plan.harness.path, bin.join("claude"));
            }
            (Err(error), Some(code)) => {
                assert_eq!(codes(&error.to_error_object()), [code], "{printed:?}");
            }
            (got, want) => panic!("{printed:?}: wanted {want:?}, got {got:?}"),
        }
    }
}

#[test]
fn root_rule_asks_for_a_sandbox_marker() {
    let rule = RootRule::RefusedUnless {
        variable: "IS_SANDBOX",
        value: "1",
    };
    let rows = [
        (User::Root, PermissionMode::Bypass, None, true),
        (User::Root, PermissionMode::Bypass, Some("1"), false),
        (User::Root, PermissionMode::Bypass, Some("true"), true),
        (User::Other, PermissionMode::Bypass, None, false),
        (User::Root, PermissionMode::Auto, None, false),
    ];
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    let pinned = pinned_command(
        &cx,
        "run",
        ".",
        PinnedOptions {
            workspace: None,
            output_schema: None,
            provider: None,
            target: None,
            harness: None,
            interaction: InteractionMode::Headless,
            prompt: Some(PinnedPrompt::Placeholder),
            prompt_append: &[],
            mode: PreflightMode::Run,
            name: None,
            remove: RemoveOnExit::Keep,
            harness_args: &[],
            options: &crate::RunOptions {
                permission: Some(PermissionMode::Bypass),
                ..crate::RunOptions::default()
            },
        },
    );
    for (user, permission, marker, refused) in rows {
        let got = root_rule(user, permission, marker.map(OsStr::new), &rule);
        assert_eq!(got.is_some(), refused, "{user:?} {permission:?} {marker:?}");
        if let Some((issue, steps)) = got {
            assert_eq!(issue.code, IssueCode::BypassRequiresNonRoot);
            // The other ways, another user and the sandbox marker, are the user's and the
            // message names them, so the one step is the run without skipping permissions.
            assert!(
                issue.message.contains("set IS_SANDBOX=1"),
                "{}",
                issue.message
            );
            let changes: Vec<_> = steps.iter().map(|step| step.change).collect();
            assert_eq!(
                changes,
                [PinnedChange::Permission(Some(PermissionMode::Auto))]
            );
            let resolved: Vec<_> = steps
                .iter()
                .map(|step| {
                    let step = step.resolve(&pinned);
                    (step.command.render(), step.needs_user)
                })
                .collect();
            assert_eq!(
                resolved,
                [(
                    "pandra run . --permission-mode auto --headless --prompt ...".to_owned(),
                    false
                )]
            );
        }
    }
    assert!(
        root_rule(User::Root, PermissionMode::Bypass, None, &RootRule::Allowed).is_none(),
        "a harness without the rule never refuses"
    );
}

/// A configured `bypass` gets the step that sets
/// `permission-mode` to `auto` in the table it came from, for the user; a nested run's step names the
/// file the run read and runs outside the agent. A flag's bypass gets no such step.
#[test]
fn a_configured_bypass_gets_the_step_that_turns_it_off() {
    let at = || Location {
        file: Path::new("/c/config.toml").into(),
        line: 2,
    };
    let rows = [
        (
            SetBy::Defaults(at()),
            Some("pandra config set defaults.permission-mode auto"),
        ),
        (
            SetBy::Agent {
                identity: "ghcr.io/acme/reviewer".to_owned(),
                at: at(),
            },
            Some("pandra config set --agent ghcr.io/acme/reviewer permission-mode auto"),
        ),
        (
            SetBy::Harness {
                kind: pandra_protocol::HarnessKind::ClaudeCode,
                at: at(),
            },
            Some("pandra config set harnesses.claude-code.permission-mode auto"),
        ),
        (SetBy::Flag("--permission-mode"), None),
    ];
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    for (origin, expected) in rows {
        let step = checks::configured_auto_step(&cx, &origin, "ghcr.io/acme/reviewer");
        assert_eq!(
            step.as_ref().map(|step| step.command.render()).as_deref(),
            expected,
            "{origin:?}"
        );
        assert!(step.is_none_or(|step| step.needs_user
            && step.description == "stop skipping permissions in the configuration"));
    }

    let parent = format!("{:032x}", 9);
    let cx = context(
        &temp,
        None,
        ContextOptions::default(),
        &[
            ("PANDRA_RUN_ID", &parent),
            ("PANDRA_CONFIG_FILE", "/c/config.toml"),
        ],
    );
    let step = checks::configured_auto_step(&cx, &SetBy::Defaults(at()), "ghcr.io/acme/reviewer")
        .expect("a step");
    assert_eq!(
        step.command.render(),
        "pandra --config-file /c/config.toml config set defaults.permission-mode auto"
    );
    assert!(step.needs_user);
    assert!(
        step.description
            .ends_with("; this command runs outside the agent"),
        "{}",
        step.description
    );
}

#[tokio::test]
async fn nesting_reaches_the_preflight() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let parent = format!("{:032x}", 9);
    let cx = context(
        &temp,
        Some(&bin),
        ContextOptions::default(),
        &[("PANDRA_RUN_ID", &parent)],
    );

    let error = failure(&cx, &request("./")).await;

    assert_eq!(codes(&error), [IssueCode::ParentRunNotFound]);
    assert_eq!(commands(&error), ["unset PANDRA_RUN_ID"]);
}

#[tokio::test]
async fn branch_exists_fails_preflight() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let repo = GitFixture::init(&project_dir(&temp));
    repo.commit_all("the agent");
    repo.git(&["branch", &format!("pandra/{}", session_id().short())]);
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    link_git(&bin);
    let cx = context(
        &temp,
        Some(&bin),
        ContextOptions::default(),
        &[("GIT_CONFIG_NOSYSTEM", "1")],
    );
    let mut request = request("./");
    request.workspace = WorkspaceChoice::Worktree;

    let error = failure(&cx, &request).await;

    assert_eq!(codes(&error), [IssueCode::WorktreeBranchExists]);
    assert!(
        !commands(&error)
            .iter()
            .any(|command| command.starts_with("pandra run")),
        "the run unchanged is no step: {:?}",
        commands(&error)
    );
}

/// A package's prompt that is not UTF-8 is refused before the run starts, naming its file.
#[tokio::test]
async fn a_package_prompt_that_is_not_utf8_is_refused() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let built = crate::build_project(&cx, &project_dir(&temp), LockfileMode::Frozen)
        .await
        .expect("build");
    let mut tree = Tree::new();
    tree.insert_file(
        "prompt.md".parse().expect("a package path"),
        vec![0xFF],
        FileMode::Regular,
    )
    .expect("a file");
    load_tree(&temp, &cx, built.package.manifest(), tree).await;

    let mut run = request("reviewer");
    run.prompt = PromptChoice::Package;
    let error = failure(&cx, &run).await;

    // A loaded package is not approved yet, which the preflight reports beside the prompt.
    assert_eq!(
        codes(&error),
        [IssueCode::PackageNotApproved, IssueCode::PromptInvalid]
    );
    assert_eq!(
        error.issues[1].details,
        Some(json!({ "file": "prompt.md" }))
    );
}

#[tokio::test]
async fn workspace_and_prompt() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let missing = temp.path().join("missing");
    let inside = cx.dirs().data_dir().join("inside");
    fs::create_dir_all(&inside).expect("create a directory in the data directory");

    let mut missing_workspace = request("./");
    missing_workspace.workspace = WorkspaceChoice::Directory(missing.clone());
    let error = failure(&cx, &missing_workspace).await;
    assert_eq!(codes(&error), [IssueCode::WorkspaceNotFound]);
    assert_eq!(
        commands(&error)[0],
        format!("mkdir -p {}", missing.display())
    );

    let mut data_workspace = request("./");
    data_workspace.workspace = WorkspaceChoice::Directory(inside);
    let error = failure(&cx, &data_workspace).await;
    assert_eq!(codes(&error), [IssueCode::WorkspaceInsideDataDir]);
    assert!(commands(&error)[0].contains(" --workspace new --headless --prompt 'review it'"));
    assert!(
        commands(&error)
            .last()
            .expect("retry")
            .contains(" --workspace new --headless --prompt 'review it'")
    );
    data_workspace.interaction = InteractionMode::Tui;
    let error = failure(&cx, &data_workspace).await;
    let retry = *commands(&error).last().expect("retry");
    assert!(
        retry.contains(" --tui") && !retry.contains("--headless"),
        "{retry}"
    );

    for prompt in [PromptChoice::Package, PromptChoice::Text(String::new())] {
        let mut no_prompt = request("./");
        no_prompt.prompt = prompt;
        let error = failure(&cx, &no_prompt).await;
        assert_eq!(codes(&error), [IssueCode::PromptMissing]);
        let message = &error.issues[0].message;
        assert!(
            message.contains("--prompt TEXT") && !message.contains("--tui"),
            "{message}"
        );
    }
}

/// A stored package may declare what `pandra build` refuses: a name the adapter sets and one
/// under a removed prefix are reported even though the user has them set; an ordinary name
/// with an empty value passes, because an empty value is a value.
#[tokio::test]
async fn reserved_names_in_a_stored_package() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(
        &temp,
        Some(&bin),
        ContextOptions::default(),
        &[
            ("DISABLE_UPDATES", "1"),
            ("CODEX_HOME", "/x"),
            ("GITHUB_TOKEN", ""),
        ],
    );
    load_package_requiring(
        &temp,
        &cx,
        &["DISABLE_UPDATES", "CODEX_HOME", "GITHUB_TOKEN"],
    )
    .await;

    let error = failure(&cx, &request("reviewer")).await;

    assert_eq!(
        codes(&error),
        [
            IssueCode::PackageNotApproved,
            IssueCode::EnvReserved,
            IssueCode::EnvReserved,
        ]
    );
    let names: Vec<_> = error.issues[1..]
        .iter()
        .map(|issue| issue.details.clone())
        .collect();
    assert_eq!(
        names,
        [
            Some(json!({"name": "CODEX_HOME"})),
            Some(json!({"name": "DISABLE_UPDATES"})),
        ]
    );
    // After the approval's inspect and trust steps.
    assert_eq!(
        &commands(&error)[2..4],
        ["pandra build", "pandra build"],
        "a step to rename each reserved name"
    );
}

/// The options of one invocation are checked with everything else: a provider the adapter
/// does not offer, a harness argument the adapter owns, and a schema keyword the harness
/// ignores are three problems of one error, each with what was found.
#[tokio::test]
async fn options_are_checked_together() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let schema = temp.path().join("answer.schema.json");
    fs::write(
        &schema,
        r#"{"type": "object", "properties": {"when": {"type": "string", "format": "date"}}}"#,
    )
    .expect("write the schema");
    let mut options = request("./");
    options.provider = Some("openai".to_owned());
    options.options.harness_args = vec!["--model=x".into(), "--add-dir".into(), "/x".into()];
    options.output_schema = Some(OutputSchemaSource::File(schema));

    let error = failure(&cx, &options).await;

    assert_eq!(
        codes(&error),
        [
            IssueCode::ProviderUnsupported,
            IssueCode::HarnessArgsOverlap,
            IssueCode::OutputSchemaUnsupported,
        ]
    );
    let details: Vec<_> = error
        .issues
        .iter()
        .map(|issue| issue.details.clone())
        .collect();
    assert_eq!(
        details,
        [
            Some(json!({"provider": "openai", "providers": ["anthropic"]})),
            Some(json!({"overlaps": ["--model"]})),
            Some(json!({"keywords": ["format"]})),
        ]
    );
}

/// Each owned flag that skips the harness's permission checks steps to `--permission-mode
/// bypass`, which only the user takes.
#[tokio::test]
async fn an_owned_flag_that_skips_permissions_steps_to_the_option() {
    let rows = [
        (
            "claude",
            "2.1.285 (Claude Code)",
            None,
            "--dangerously-skip-permissions",
        ),
        (
            "codex",
            "codex-cli 0.167.2",
            Some(HarnessKind::Codex),
            "--yolo",
        ),
        (
            "codex",
            "codex-cli 0.167.2",
            Some(HarnessKind::Codex),
            "--dangerously-bypass-approvals-and-sandbox",
        ),
    ];
    for (program, version, kind, flag) in rows {
        let temp = TempDir::new();
        project(&temp, "").await;
        let bin = temp.path().join("bin");
        fs::create_dir_all(&bin).expect("create the harness directory");
        HarnessFixture::install_as(
            &bin,
            program,
            &Scenario {
                version: version.to_owned(),
                steps: Vec::new(),
            },
        );
        let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
        let mut options = request("./");
        options.harness = kind;
        options.options.harness_args = vec![flag.into()];

        let error = failure(&cx, &options).await;

        assert_eq!(codes(&error), [IssueCode::HarnessArgsOverlap], "{flag}");
        // The problem's own step, before the rerun without the refused arguments.
        let step = error.remediation.first().expect("a step");
        let command = step.command.as_deref().unwrap_or_default();
        assert!(
            command.ends_with("--permission-mode bypass --headless --prompt 'review it'"),
            "{flag}: {command}"
        );
        assert!(step.needs_user, "{flag}");
        assert!(
            step.description
                .ends_with("skip the harness's permission checks with Pandra's own option"),
            "{flag}: {}",
            step.description
        );
    }
}

/// A first prompt the TUI would run as a command is refused before anything else happens.
#[tokio::test]
async fn a_tui_prompt_that_is_a_command_is_refused() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let mut tui = request("./");
    tui.interaction = InteractionMode::Tui;
    tui.prompt = PromptChoice::Text("  /review the diff".to_owned());

    let error = failure(&cx, &tui).await;

    assert_eq!(error.code, ErrorCode::PromptIsCommand);
    assert_eq!(error.details, Some(json!({"command": "/review"})));
    // The terminal may have chosen the TUI; headless sends the same prompt as text.
    assert!(
        error
            .message
            .ends_with("; reword the prompt, or pass --headless to send it as text"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn remediation_ends_with_the_run_without_refused_options() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    fs::write(
        project_dir(&temp).join("answer.json"),
        r#"{"type":"object"}"#,
    )
    .expect("valid schema");
    fs::write(
        project_dir(&temp).join("unsupported.json"),
        r#"{"type":"object","format":"date"}"#,
    )
    .expect("unsupported schema");
    build(
        &cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build into the store");

    // Every option the checks accepted stays, so running it unchanged is no step.
    for (workspace, schema, provider, suffix) in [
        (
            WorkspaceChoice::Generated,
            "./answer.json",
            "anthropic",
            None,
        ),
        (
            WorkspaceChoice::Directory(".".into()),
            "./answer.json",
            "anthropic",
            None,
        ),
        (
            WorkspaceChoice::Generated,
            "./missing.json",
            "openai",
            Some(" --workspace new --headless --prompt ..."),
        ),
        (
            WorkspaceChoice::Generated,
            "./unsupported.json",
            "anthropic",
            Some(" --workspace new --provider anthropic --headless --prompt ..."),
        ),
    ] {
        let mut request = request("reviewer");
        request.workspace = workspace;
        request.prompt = PromptChoice::Package;
        request.output_schema = Some(OutputSchemaSource::File(schema.into()));
        request.provider = Some(provider.into());
        let error = failure(&cx, &request).await;

        let Some(suffix) = suffix else {
            assert!(
                !commands(&error)
                    .iter()
                    .any(|command| command.starts_with("pandra run")),
                "{:?}",
                commands(&error)
            );
            continue;
        };
        let last = commands(&error).pop().expect("a step");
        let digest = last
            .strip_prefix("pandra run reviewer@sha256:")
            .and_then(|rest| rest.strip_suffix(suffix))
            .unwrap_or_else(|| panic!("a pinned run: {last}"));
        assert!(
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{digest}"
        );
    }
}

#[tokio::test]
async fn a_literal_for_a_secret_variable_is_refused() {
    let temp = TempDir::new();
    project(
        &temp,
        "\n[env.API_TOKEN]\nrequired = true\nsecret = true\n\n[env.NOTE]\nrequired = true\n",
    )
    .await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let file = temp.path().join("config.toml");
    let identity = project_dir(&temp).display().to_string();
    fs::write(
        &file,
        format!(
            "[agents.\"{identity}\"]\nenv.API_TOKEN = \"typed-in\"\nenv.NOTE = \"plain text\"\n"
        ),
    )
    .expect("write the configuration");
    let options = ContextOptions {
        config_file: Some(file.clone()),
        ..ContextOptions::default()
    };
    let cx = context(&temp, Some(&bin), options, &[]);

    let error = failure(&cx, &request("./")).await;

    // Only the variable the agent declares secret is refused; NOTE takes text.
    assert_eq!(codes(&error), [IssueCode::ValueInvalid], "{error:?}");
    let message = &error.issues[0].message;
    assert!(message.contains("API_TOKEN"), "{message}");
    assert!(
        message.contains(&format!("{}:2", file.display())),
        "{message}"
    );
    assert!(!message.contains("typed-in"), "{message}");
    // The value goes under a logical secret, which is then given to the agent in its place.
    let config = file.display();
    assert_eq!(
        commands(&error)[..2],
        [
            format!("pandra --config-file {config} config secret set api-token --keychain"),
            format!(
                "pandra --config-file {config} config set --agent ./ env.API_TOKEN --secret api-token"
            ),
        ]
    );
}

mod answer_tool;
mod data_dir;
mod vm;
