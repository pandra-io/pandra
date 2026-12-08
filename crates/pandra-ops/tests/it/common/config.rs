//! Shared fixture for tests of `config` commands, interactive setup, input prompts, and MCP
//! grants.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, InitRequest, LockfileMode, Prompter, build,
    init,
};
use pandra_protocol::LocalName;
use pandra_test_support::{
    FakeRegistry, FakeTool, PlainServer, RegistryScenario, ScenarioEntry, TempDir, ToolScenario,
    hermetic_env,
};
use serde_json::Value;

/// Path of the default configuration file relative to the fixture's temporary directory.
pub(crate) const CONFIG_REL: &str = "home/.config/pandra/config.toml";

/// A scratch home, project directory, configuration file, and optional fake keychain.
pub(crate) struct ConfigFixture {
    pub(crate) temp: TempDir,
    project_name: &'static str,
    keychain: Option<FakeTool>,
}

impl ConfigFixture {
    /// A new fixture with an empty project directory named `project_name`.
    pub(crate) fn new(project_name: &'static str) -> Self {
        let temp = TempDir::new();
        fs::create_dir_all(temp.path().join(project_name)).expect("create the project");
        Self {
            temp,
            project_name,
            keychain: None,
        }
    }

    /// A new fixture with a fake `security` keychain installed from `scenario`, which receives the
    /// fixture's root path so it can configure observation paths such as `CONFIG_REL`.
    pub(crate) fn with_keychain(
        project_name: &'static str,
        build_scenario: impl FnOnce(&Path) -> ToolScenario,
    ) -> Self {
        let temp = TempDir::new();
        let scenario = build_scenario(temp.path());
        let security = FakeTool::install(temp.path(), "security", &scenario);
        fs::create_dir_all(temp.path().join(project_name)).expect("create the project");
        Self {
            temp,
            project_name,
            keychain: Some(security),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.temp.path()
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.temp.path().join("home")
    }

    pub(crate) fn project(&self) -> PathBuf {
        self.temp.path().join(self.project_name)
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.temp.path().join(CONFIG_REL)
    }

    pub(crate) fn keychain(&self) -> &FakeTool {
        self.keychain
            .as_ref()
            .expect("ConfigFixture created without a fake keychain")
    }

    /// Writes `text` to the default configuration file, creating its parent directory.
    pub(crate) fn write_config(&self, text: &str) {
        fs::create_dir_all(self.file().parent().expect("a directory")).expect("mkdir");
        fs::write(self.file(), text).expect("write the configuration");
    }

    /// Reads the default configuration file, panicking if absent.
    pub(crate) fn text(&self) -> String {
        fs::read_to_string(self.file()).expect("read the configuration")
    }

    /// Reads the default configuration file if it exists.
    pub(crate) fn read_config(&self) -> Option<String> {
        fs::read_to_string(self.file()).ok()
    }

    /// Canonical path of the project directory, used as a local project's configuration identity.
    pub(crate) fn project_identity(&self) -> String {
        fs::canonicalize(self.project())
            .expect("the project exists")
            .to_str()
            .expect("UTF-8")
            .to_owned()
    }

    /// A [`ContextBuilder`] in `dir` with this fixture's hermetic environment.
    pub(crate) fn cx_builder(&self, dir: impl Into<PathBuf>) -> ContextBuilder {
        ContextBuilder::new(dir).vars(hermetic_env(self.temp.path()))
    }

    /// A [`Context`] in `dir` with `options`, `vars`, and optional `prompter`.
    pub(crate) fn cx_in(
        &self,
        dir: &Path,
        options: ContextOptions,
        vars: &[(&str, &str)],
        prompter: Option<Arc<dyn Prompter>>,
    ) -> Context {
        let cx = self
            .cx_builder(dir)
            .vars(vars.iter().copied())
            .options(options)
            .build()
            .expect("a context");
        match prompter {
            Some(prompter) => cx.with_prompter(prompter),
            None => cx,
        }
    }

    /// A [`Context`] in the project directory with `options`, `vars`, and optional `prompter`.
    pub(crate) fn cx(
        &self,
        options: ContextOptions,
        vars: &[(&str, &str)],
        prompter: Option<Arc<dyn Prompter>>,
    ) -> Context {
        self.cx_in(&self.project(), options, vars, prompter)
    }

    /// Runs `pandra init` in the project directory using `cx` and appends `extra_toml` to
    /// `pandra.toml`.
    pub(crate) async fn init_project(&self, cx: &Context, extra_toml: &str) {
        init(cx, InitRequest::default()).await.expect("init");
        if !extra_toml.is_empty() {
            self.append_definition(extra_toml);
        }
    }

    /// Appends `extra_toml` to the project's `pandra.toml`.
    pub(crate) fn append_definition(&self, extra_toml: &str) {
        let definition = self.project().join("pandra.toml");
        let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
        text.push_str(extra_toml);
        fs::write(&definition, text).expect("write pandra.toml");
    }

    /// Builds the project at `cx`'s working directory into the store under `name`.
    pub(crate) async fn build_store(&self, cx: &Context, name: &str) {
        build(
            cx,
            BuildRequest {
                project: None,
                output: BuildOutput::Store {
                    name: Some(LocalName::try_new(name).expect("a name")),
                },
                lockfile: LockfileMode::Update,
            },
        )
        .await
        .expect("build");
    }
}

/// Starts a fake MCP Registry serving a single active latest `server` entry.
pub(crate) fn start_single_server_registry(server: Value) -> (String, PlainServer) {
    let name = server["name"].as_str().expect("a name").to_owned();
    let version = server["version"].as_str().expect("a version").to_owned();
    let scenario = RegistryScenario {
        entries: vec![ScenarioEntry {
            name: name.clone(),
            version,
            status: "active",
            is_latest: true,
            server,
        }],
        page_size: 0,
    };
    let registry =
        PlainServer::start(move |request| FakeRegistry::new(scenario.clone()).handler()(request));
    (name, registry)
}
