//! `pandra sync`: what is on disk after each form, the refusals that come before any download,
//! and the agent environment a later run computes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::{EnvVars, NetworkMode, remove_tree};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, BuildOutput, BuildRequest, Confirmations, Context, ContextOptions, Interaction,
    LoadRequest, LockRequestMode, LockfileMode, SyncRequest, agent_load, build, run_in, sync,
};
use pandra_project::LockMode;
use pandra_protocol::{
    ErrorCode, ErrorObject, Event, HarnessKind, InstallationSource, IssueCode, LocalName,
    SyncDocument, SyncSources, SyncTool,
};
use pandra_secrets::FNOX_VERSION;
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, FakeTool, HarnessFixture, Scenario, ToolScenario, hermetic_env,
};

use crate::common::runs::request;
use crate::common::{Fixture, Recorder};
use crate::scripted_prompter::ScriptedPrompter;

mod installs;
mod vm;

/// The Claude Code release the fake bucket serves as its newest stable one.
const STABLE: &str = "2.1.311";

/// A project with a Git skill locked in `pandra.lock`, the fake release bucket, and a `PATH` that
/// holds `git` and no harness.
struct SyncFixture {
    sources: Fixture,
    releases: FakeReleaseServer,
}

impl SyncFixture {
    /// The project locked against the Git server, with its source dropped from the source store
    /// again, so the sync has to fetch it.
    async fn locked() -> Self {
        let fixture = Self::plain();
        fixture
            .sources
            .define(&fixture.sources.tdd_skill("tag = \"v1\""));
        fixture
            .sources
            .lock_in(
                &fixture.sources.context(NetworkMode::Online),
                LockRequestMode::Run(LockMode::Sync),
            )
            .await
            .expect("lock the project");
        fs::remove_dir_all(fixture.sources.dirs().data_dir().join("sources"))
            .expect("drop the fetched source");
        fixture
    }

    /// A project without external sources.
    fn plain() -> Self {
        Self::serving(STABLE)
    }

    /// [`Self::plain`], with the bucket serving `stable` as its newest stable release.
    fn serving(stable: &str) -> Self {
        let sources = Fixture::new();
        sources.define("");
        let bin = sources.root.path().join("bin");
        fs::create_dir(&bin).expect("create bin");
        let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
        let git = pandra_fs::find_program("git", &path).expect("git on PATH");
        std::os::unix::fs::symlink(git, bin.join("git")).expect("link git");
        let releases = FakeReleaseServer::start(
            stable,
            vec![FakeRelease::everywhere(
                stable,
                FakeReleaseServer::script_binary(stable),
            )],
        );
        Self { sources, releases }
    }

    fn bin(&self) -> PathBuf {
        self.sources.root.path().join("bin")
    }

    fn data_dir(&self) -> PathBuf {
        self.sources.dirs().data_dir().to_owned()
    }

    /// A context in the project with `options`, the fake bucket as every vendor's host, and the
    /// test CA, which the Git server and the bucket share.
    fn context(&self, options: ContextOptions) -> Context {
        let root = self.sources.root.path();
        ContextBuilder::new(self.sources.project())
            .vars(hermetic_env(root))
            .var("PATH", self.bin())
            .var("GIT_CONFIG_NOSYSTEM", "1")
            .var("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .var("GIT_SSL_CAINFO", self.releases.ca_file())
            .var("SSL_CERT_FILE", self.releases.ca_file())
            .options(ContextOptions {
                harness_releases_base: Some(self.releases.base_url()),
                ..options
            })
            .build()
            .expect("a context")
    }

    /// Writes the configuration file at its default location.
    fn configure(&self, text: &str) {
        self.beside_config("config.toml", text);
    }

    /// Writes `text` at `path` beside the default configuration file, where the Pandra-level
    /// `AGENTS.md` and `skills/` are.
    fn beside_config(&self, path: &str, text: &str) {
        let path = self
            .sources
            .root
            .path()
            .join("home/.config/pandra")
            .join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        fs::write(path, text).expect("write the file");
    }

    fn online(&self) -> Context {
        self.context(ContextOptions::default())
    }

    /// The managed Claude Code versions on disk.
    fn installed(&self) -> Vec<String> {
        names(&self.data_dir().join("harnesses/claude-code"))
    }

    /// The agent environments on disk.
    fn environments(&self) -> Vec<String> {
        names(&self.data_dir().join("environments/agents"))
    }

    /// Puts the fake harness at the managed `version`'s entry, answering `Done.`, so a run of
    /// what `sync` installed starts it.
    fn answer_from_managed(&self, version: &str) -> HarnessFixture {
        let dir = self.data_dir().join("harnesses/claude-code").join(version);
        let entry = dir.join("claude");
        let mut permissions = fs::metadata(&dir).expect("the installation").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&dir, permissions).expect("make the installation writable");
        fs::remove_file(&entry).expect("remove the downloaded entry");
        HarnessFixture::install_managed(&dir, &Scenario::answer("Done."))
    }
}

/// The entry names of `dir`, sorted; none when it does not exist.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("a directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    });
    names.sort();
    names
}

fn on_claude_code() -> SyncRequest {
    SyncRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..project()
    }
}

fn project() -> SyncRequest {
    SyncRequest {
        reference: None,
        harness: None,
        lockfile: LockfileMode::Frozen,
        no_install_project: false,
        member_preload: None,
        backend: None,
    }
}

fn failure(result: Result<SyncDocument, pandra_ops::OpError>) -> ErrorObject {
    result.expect_err("the sync fails").to_error_object()
}

fn commands(error: &ErrorObject) -> Vec<String> {
    error
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn a_project_sync_prepares_an_offline_run() {
    let fixture = Box::pin(SyncFixture::locked()).await;
    // The run's Pandra-level files, which the configuration turns on, are part of the
    // environment `sync` prepares.
    fixture.configure(
        "[defaults]\ninstruction-sources = [\"pandra\"]\nskill-sources = [\"pandra\"]\n",
    );
    fixture.beside_config("AGENTS.md", "Be brief.\n");
    fixture.beside_config(
        "skills/extra/SKILL.md",
        "---\nname: extra\ndescription: d\n---\n",
    );

    let document = sync(&fixture.online(), on_claude_code())
        .await
        .expect("the sync");

    assert_eq!(
        document.sources,
        SyncSources {
            fetched: 1,
            cached: 0
        }
    );
    let harness = document.harness.clone().expect("a harness");
    assert_eq!(
        (
            harness.harness,
            harness.version.as_deref(),
            harness.source,
            harness.installed
        ),
        (
            HarnessKind::ClaudeCode,
            Some(STABLE),
            InstallationSource::Managed,
            true
        )
    );
    assert_eq!(fixture.installed(), [STABLE]);
    let environment = document.environment.clone().expect("an environment");
    assert_eq!(
        fixture.environments(),
        std::slice::from_ref(&environment.environment_id)
    );
    assert!(document.package_digest.is_some(), "{document:?}");

    // A later run offline, with no --harness, finds the same environment and downloads nothing.
    let requests = fixture.releases.requests().len();
    let harness = fixture.answer_from_managed(STABLE);
    let events = Arc::new(Recorder::default());
    let offline = fixture
        .context(ContextOptions {
            network: NetworkMode::Offline,
            ..ContextOptions::default()
        })
        .with_events(Arc::<Recorder>::clone(&events));
    let outcome = run_in(&offline, request(), fixture.sources.root.path()).await;
    assert_eq!(
        outcome.exit_code(),
        0,
        "the run completes: {:?}; events: {:?}",
        outcome.result,
        events.0.lock().expect("not poisoned")
    );
    assert_eq!(harness.invocations().len(), 1, "the managed harness ran");
    assert_eq!(fixture.environments(), [environment.environment_id]);
    assert_eq!(fixture.releases.requests().len(), requests, "no download");
}

#[tokio::test]
async fn stored_and_missing_references() {
    let fixture = SyncFixture::plain();
    let stored = build(
        &fixture.online(),
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some("r".parse::<LocalName>().expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build into the store");
    let digest = stored.package.package_digest;

    let document = sync(
        &fixture.online(),
        SyncRequest {
            reference: Some("r".to_owned()),
            ..on_claude_code()
        },
    )
    .await
    .expect("the sync of a stored package");
    assert_eq!(
        (
            document.reference.as_deref(),
            document.package_digest,
            document.project.as_deref()
        ),
        (Some(format!("r@{digest}").as_str()), Some(digest), None)
    );
    assert!(document.environment.is_some(), "{document:?}");

    let requests = fixture.releases.requests().len();
    let error = failure(
        sync(
            &fixture.online(),
            SyncRequest {
                reference: Some("ghcr.io/acme/x:1".to_owned()),
                ..on_claude_code()
            },
        )
        .await,
    );
    assert_eq!(
        (error.code, commands(&error)),
        (
            ErrorCode::AgentNotFound,
            vec![
                "pandra pull ghcr.io/acme/x:1".to_owned(),
                "pandra agent trust ghcr.io/acme/x:1".to_owned(),
            ]
        )
    );
    assert_eq!(
        fixture.releases.requests().len(),
        requests,
        "nothing fetched"
    );
}

#[tokio::test]
async fn no_harness_asks_for_harness() {
    let fixture = SyncFixture::plain();

    let error = failure(sync(&fixture.online(), project()).await);

    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>(),
            commands(&error)
        ),
        (
            ErrorCode::PreflightFailed,
            vec![IssueCode::HarnessNotFound],
            vec!["pandra sync --harness HARNESS".to_owned(),]
        )
    );
    assert_eq!(fixture.installed(), Vec::<String>::new());
}

#[tokio::test]
async fn a_terminal_answer_is_installed() {
    let fixture = SyncFixture::plain();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0])],
        Vec::new(),
    ));
    let cx = fixture
        .context(ContextOptions {
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        })
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let document = sync(&cx, project()).await.expect("the sync");

    assert_eq!(prompter.asked().len(), 1, "one question: which harness");
    assert_eq!(
        document
            .harness
            .map(|harness| (harness.harness, harness.installed)),
        Some((HarnessKind::ClaudeCode, true))
    );
    assert_eq!(fixture.installed(), [STABLE]);
    assert!(
        fixture
            .releases
            .requests()
            .iter()
            .any(|path| path.ends_with("/claude")),
        "the binary was downloaded: {:?}",
        fixture.releases.requests()
    );
}

#[tokio::test]
async fn an_ambiguous_harness_fetches_nothing() {
    let fixture = Box::pin(SyncFixture::locked()).await;
    let _claude = HarnessFixture::install(&fixture.bin(), &Scenario::answer("Done."));
    let _codex =
        HarnessFixture::install_as(&fixture.bin(), "codex", &Scenario::codex_headless("ok"));
    let git_requests = fixture.sources.server.requests().len();

    let error = failure(sync(&fixture.online(), project()).await);

    assert_eq!(
        (error.code, commands(&error)),
        (
            ErrorCode::HarnessAmbiguous,
            vec!["pandra sync --harness HARNESS".to_owned()]
        )
    );
    assert_eq!(
        fixture.sources.server.requests().len(),
        git_requests,
        "the source was not fetched"
    );
    assert_eq!(fixture.sources.kept_sources(), 0);
}

/// A configuration whose one secret comes from 1Password.
const ONE_PASSWORD: &str = "[secrets.slack]\n1password = \"op://Work/Slack/token\"\n";

#[tokio::test]
async fn fnox_ahead_and_no_secret_read() {
    let fixture = SyncFixture::plain();
    fixture.configure(ONE_PASSWORD);
    let tools = fixture.data_dir().join("tools/fnox").join(FNOX_VERSION);
    fs::create_dir_all(&tools).expect("create the tool's directory");
    let fnox = FakeTool::install(&tools, "fnox", &ToolScenario::default());
    let op = FakeTool::install(&fixture.bin(), "op", &ToolScenario::default());

    let document = sync(&fixture.online(), on_claude_code())
        .await
        .expect("the sync with a pre-seeded tool");

    assert_eq!(
        document.tools,
        [SyncTool {
            name: "secret-store-helper".to_owned(),
            version: Some(FNOX_VERSION.to_owned()),
            installed: false,
        }]
    );
    assert!(fnox.calls().is_empty(), "the tool never started");
    assert!(op.calls().is_empty(), "no secret store was called");

    // Offline without the tool, it is listed, named as the user reads it.
    fs::remove_dir_all(&tools).expect("remove the tool");
    let offline = fixture.context(ContextOptions {
        network: NetworkMode::Offline,
        ..ContextOptions::default()
    });
    let error = failure(sync(&offline, on_claude_code()).await);
    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>()
        ),
        (
            ErrorCode::SyncIncomplete,
            vec![IssueCode::OfflineUnavailable]
        )
    );
    assert_eq!(commands(&error), Vec::<String>::new());
    let text = serde_json::to_string(&error).expect("the error as JSON");
    assert!(
        text.contains("the tool that reads 1Password") && !text.contains("fnox"),
        "{text}"
    );

    // A configuration without such a store needs no tool.
    fixture.configure("");
    let document = sync(&offline, on_claude_code())
        .await
        .expect("the sync without a tool");
    assert!(document.tools.is_empty(), "{:?}", document.tools);
}

#[tokio::test]
async fn offline_lists_what_is_missing() {
    let rows: [(&str, NetworkMode, &str); 2] = [
        ("offline", NetworkMode::Offline, ""),
        (
            "manual downloads",
            NetworkMode::Online,
            "[harnesses]\ndownloads = \"manual\"\n",
        ),
    ];
    for (name, network, config) in rows {
        let fixture = SyncFixture::plain();
        fixture.configure(config);
        let cx = fixture.context(ContextOptions {
            network,
            ..ContextOptions::default()
        });

        let error = failure(sync(&cx, on_claude_code()).await);

        assert_eq!(
            (
                error.code,
                error
                    .issues
                    .iter()
                    .map(|issue| issue.code)
                    .collect::<Vec<_>>(),
                commands(&error)
            ),
            (
                ErrorCode::SyncIncomplete,
                vec![IssueCode::HarnessNotFound],
                vec!["pandra harness install claude-code".to_owned(),]
            ),
            "{name}"
        );
        assert_eq!(fixture.environments().len(), 1, "{name}: the rest prepared");
        assert!(fixture.installed().is_empty(), "{name}");
        assert!(fixture.releases.requests().is_empty(), "{name}");
    }

    // Offline with no harness selected and none installed: listed, and no environment is
    // prepared for a harness nobody chose.
    let fixture = SyncFixture::plain();
    let offline = fixture.context(ContextOptions {
        network: NetworkMode::Offline,
        ..ContextOptions::default()
    });
    let error = failure(sync(&offline, project()).await);
    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>(),
            commands(&error)
        ),
        (
            ErrorCode::SyncIncomplete,
            vec![IssueCode::HarnessNotFound],
            vec!["pandra harness install HARNESS".to_owned(),]
        )
    );
    let descriptions: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.description.as_str())
        .collect();
    assert_eq!(descriptions, ["install one of them"]);
    assert_eq!(fixture.environments(), Vec::<String>::new());

    // Online, but the newest release is one Pandra does not run: listed too, not passed over.
    let fixture = SyncFixture::serving("2.1.100");
    let error = failure(sync(&fixture.online(), on_claude_code()).await);
    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>()
        ),
        (
            ErrorCode::SyncIncomplete,
            vec![IssueCode::HarnessVersionUnsupported]
        )
    );
    assert_eq!(fixture.installed(), Vec::<String>::new());
}

#[tokio::test]
async fn input_gaps_are_warnings() {
    let fixture = SyncFixture::plain();
    fixture
        .sources
        .define("\n[env.API_TOKEN]\nrequired = true\n");

    let document = sync(&fixture.online(), on_claude_code())
        .await
        .expect("a missing input does not fail the sync");

    assert_eq!(
        document
            .warnings
            .iter()
            .map(|issue| issue.code)
            .collect::<Vec<_>>(),
        [IssueCode::EnvMissing]
    );
    assert!(document.environment.is_some(), "{document:?}");
}

#[tokio::test]
async fn a_left_out_pandra_level_skill_is_a_warning() {
    let fixture = SyncFixture::plain();
    fixture.configure("[defaults]\nskill-sources = [\"pandra\"]\n");
    fixture.beside_config(
        "skills/pandra/SKILL.md",
        "---\nname: pandra\ndescription: d\n---\n",
    );

    let document = sync(&fixture.online(), on_claude_code())
        .await
        .expect("a left-out skill does not fail the sync");

    let codes: Vec<IssueCode> = document.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PandraSkillInvalid]);
}

#[tokio::test]
async fn a_failing_sync_keeps_its_warnings() {
    let fixture = SyncFixture::plain();
    fixture
        .sources
        .define("\n[env.API_TOKEN]\nrequired = true\n");
    let events = Arc::new(Recorder::default());
    let offline = fixture
        .context(ContextOptions {
            network: NetworkMode::Offline,
            ..ContextOptions::default()
        })
        .with_events(Arc::<Recorder>::clone(&events));

    let error = failure(sync(&offline, on_claude_code()).await);

    assert_eq!(error.code, ErrorCode::SyncIncomplete);
    let warnings: Vec<IssueCode> = events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.code),
            _ => None,
        })
        .collect();
    assert_eq!(warnings, [IssueCode::EnvMissing]);
}

#[tokio::test]
async fn an_unapproved_package_fails_first() {
    // `--yes` answers Pandra's confirmations, and still approves nothing in a sync.
    let fixture = SyncFixture::plain();
    let yes = fixture.context(ContextOptions {
        confirmations: Confirmations::AssumeYes,
        ..ContextOptions::default()
    });
    let file = fixture.sources.root.path().join("agent.pandra");
    fixture
        .sources
        .build_in(&fixture.online(), LockfileMode::Frozen)
        .await
        .expect("build the package file");
    agent_load(
        &fixture.online(),
        LoadRequest {
            file,
            name: Some("r".parse::<LocalName>().expect("a name")),
        },
    )
    .await
    .expect("load the package");

    let error = failure(
        sync(
            &yes,
            SyncRequest {
                reference: Some("r".to_owned()),
                ..on_claude_code()
            },
        )
        .await,
    );

    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>()
        ),
        (
            ErrorCode::PreflightFailed,
            vec![IssueCode::PackageNotApproved]
        )
    );
    let steps = commands(&error);
    assert!(
        steps
            .iter()
            .any(|step| step.starts_with("pandra agent trust r@sha256:"))
            && !steps.iter().any(|step| step.starts_with("pandra sync")),
        "{steps:?}"
    );
    assert!(fixture.releases.requests().is_empty(), "nothing downloaded");
    assert!(fixture.installed().is_empty(), "nothing installed");
    assert!(fixture.environments().is_empty(), "nothing prepared");
}

#[tokio::test]
async fn no_install_project_fetches_only() {
    let fixture = Box::pin(SyncFixture::locked()).await;

    let document = sync(
        &fixture.online(),
        SyncRequest {
            no_install_project: true,
            ..on_claude_code()
        },
    )
    .await
    .expect("the sync of the dependencies");

    assert_eq!(
        (
            document.sources,
            document.package_digest,
            document.environment.is_none(),
            document.harness.map(|harness| harness.installed)
        ),
        (
            SyncSources {
                fetched: 1,
                cached: 0
            },
            None,
            true,
            Some(true)
        )
    );
    assert_eq!(fixture.sources.kept_sources(), 1, "the source was kept");
    assert!(
        fixture.environments().is_empty(),
        "nothing built or prepared"
    );
}

/// A dependency-only sync builds nothing, so a reserved server name does not stop its lock update.
#[tokio::test]
async fn no_install_project_updates_the_lock_of_a_reserved_server_name() {
    let fixture = SyncFixture::plain();
    fixture.sources.define(&format!(
        "{}\n[mcp-servers.pandra_answer]\nurl = \"https://mcp.example.com/mcp\"\n",
        fixture.sources.tdd_skill("tag = \"v1\"")
    ));
    sync(
        &fixture.online(),
        SyncRequest {
            no_install_project: true,
            lockfile: LockfileMode::Update,
            ..on_claude_code()
        },
    )
    .await
    .expect("the sync of the dependencies");
    assert!(fixture.sources.project().join("pandra.lock").exists());
    assert_eq!(fixture.sources.kept_sources(), 1, "the source was kept");
}

#[tokio::test]
async fn a_terminal_pick_changes_no_configuration() {
    let fixture = SyncFixture::plain();
    fixture.configure("");
    let _claude = HarnessFixture::install(&fixture.bin(), &Scenario::answer("Done."));
    let _codex =
        HarnessFixture::install_as(&fixture.bin(), "codex", &Scenario::codex_headless("ok"));
    // One answer: a second question, such as keeping the pick as the default, panics.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0])],
        Vec::new(),
    ));
    let cx = fixture
        .context(ContextOptions {
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        })
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let document = sync(&cx, project()).await.expect("the sync");

    assert_eq!(
        document.harness.map(|harness| harness.harness),
        Some(HarnessKind::ClaudeCode)
    );
    assert_eq!(prompter.asked().len(), 1, "only which harness");
    let config = fixture
        .sources
        .root
        .path()
        .join("home/.config/pandra/config.toml");
    assert_eq!(fs::read_to_string(config).expect("the configuration"), "");
}

#[tokio::test]
async fn a_configuration_the_run_refuses_fails_first() {
    let fixture = Box::pin(SyncFixture::locked()).await;
    // Pi needs a model with a provider: a run of this target refuses to start.
    fixture.configure(
        "[targets.p]\nharness = \"pi\"\nprovider = \"openai\"\n\n[defaults]\ntarget = \"p\"\n",
    );
    let git_requests = fixture.sources.server.requests().len();

    for request in [
        project(),
        SyncRequest {
            no_install_project: true,
            ..project()
        },
    ] {
        let error = failure(sync(&fixture.online(), request.clone()).await);
        assert_eq!(
            error.code,
            ErrorCode::ConfigurationInvalid,
            "{request:?}: {error:?}"
        );
    }
    assert_eq!(
        fixture.sources.server.requests().len(),
        git_requests,
        "nothing fetched"
    );
    assert_eq!(fixture.sources.kept_sources(), 0);
    assert!(fixture.releases.requests().is_empty(), "nothing downloaded");
}

#[tokio::test]
async fn no_install_project_leaves_a_path_base() {
    let fixture = SyncFixture::plain();
    // A base whose directory is not there, as in an image layer that holds only `pandra.toml` and
    // `pandra.lock`.
    fixture.sources.define("\n[base]\npath = \"../missing\"\n");

    sync(
        &fixture.online(),
        SyncRequest {
            no_install_project: true,
            ..on_claude_code()
        },
    )
    .await
    .expect("a path base is left as the project's own files are");
    let error = sync(&fixture.online(), on_claude_code())
        .await
        .expect_err("the project's build needs its base");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert!(
        error.to_error_object().message.contains("[base]"),
        "{}",
        error.to_error_object().message
    );
}

#[tokio::test]
async fn sources_count_the_base_and_plugins() {
    let fixture = SyncFixture::plain();
    let repo = &fixture.sources.repo;
    repo.write(
        "plugins/demo/.claude-plugin/plugin.json",
        br#"{"name":"demo","version":"1.0.0"}"#,
    );
    repo.write(
        "plugins/demo/skills/a/SKILL.md",
        b"---\nname: a\ndescription: A.\n---\nA\n",
    );
    repo.write(
        "agents/core/pandra.toml",
        b"name = \"core\"\n\n[[instructions]]\ntext = \"Core rules.\"\n",
    );
    repo.commit_all("a base and a plugin");
    repo.git(&["tag", "v2"]);
    let url = fixture.sources.git_url();
    fixture.sources.define(&format!(
        "\n[base]\ngit = \"{url}\"\npath = \"agents/core\"\ntag = \"v2\"\n\n[plugins.demo]\ngit = \"{url}\"\npath = \"plugins/demo\"\ntag = \"v2\"\n"
    ));
    fixture
        .sources
        .lock_in(
            &fixture.sources.context(NetworkMode::Online),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect("lock the project");
    // An empty cache: neither the plugin's skills nor the base's package is kept. The store's
    // packages are read-only, so a plain removal fails for a user other than root.
    for dir in ["sources", "store"] {
        remove_tree(&fixture.data_dir().join(dir)).expect("empty the cache");
    }

    let first = sync(&fixture.online(), on_claude_code())
        .await
        .expect("the first sync");
    let second = sync(&fixture.online(), on_claude_code())
        .await
        .expect("the second sync");

    assert_eq!(
        first.sources,
        SyncSources {
            fetched: 2,
            cached: 0
        }
    );
    assert_eq!(
        second.sources,
        SyncSources {
            fetched: 0,
            cached: 2
        }
    );
}

/// A plugin from a declared download is kept by its SHA-256, as a skill from one is.
#[tokio::test]
async fn a_kept_declared_plugin_download_counts_cached() {
    let fixture = SyncFixture::plain();
    let archive = crate::plugin::tools_archive();
    fixture.sources.serve("tools.tar", &archive);
    fixture
        .sources
        .define(&crate::plugin::tools_table(&fixture.sources, &archive));
    fixture
        .sources
        .lock_in(
            &fixture.sources.context(NetworkMode::Online),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect("lock the project");

    let document = sync(&fixture.online(), on_claude_code())
        .await
        .expect("the sync");

    assert_eq!(
        document.sources,
        SyncSources {
            fetched: 0,
            cached: 1
        }
    );
}

#[tokio::test]
async fn a_pinned_version_that_fails_to_download_offers_to_unpin() {
    let fixture = SyncFixture::plain();
    fixture.configure("[harnesses.claude-code]\nversion = \"2.1.399\"\n");

    let error = failure(sync(&fixture.online(), on_claude_code()).await);

    assert_eq!(error.code, ErrorCode::HarnessDownloadFailed);
    // Installing the pin again would fail the same way.
    assert_eq!(
        commands(&error),
        [
            "pandra harness unuse claude-code",
            "pandra harness install claude-code"
        ]
    );
}

#[tokio::test]
async fn sync_of_another_directory_without_a_definition_has_no_step() {
    let temp = pandra_test_support::TempDir::new();
    fs::create_dir(temp.path().join("empty")).expect("create the directory");
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");

    let error = failure(
        sync(
            &cx,
            SyncRequest {
                reference: Some("./empty".to_owned()),
                ..on_claude_code()
            },
        )
        .await,
    );
    assert_eq!(
        (error.code, commands(&error)),
        (ErrorCode::ProjectNotFound, Vec::<String>::new())
    );
}
