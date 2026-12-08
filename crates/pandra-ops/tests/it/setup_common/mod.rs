//! An agent stored as `notifier` whose server `slack` is the spec's Slack MCP Registry entry,
//! served by a fake registry, for the tests of `config setup`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::common::config::{ConfigFixture, start_single_server_registry};

use pandra_ops::{Confirmations, Context, ContextOptions, Interaction, Prompter};
use pandra_test_support::{PlainServer, TempDir, slack_server};
use serde_json::Value;

/// The stored agent `notifier` and its configuration file.
pub(crate) struct Fixture {
    base: ConfigFixture,
    registry: PlainServer,
}

impl Fixture {
    /// `notifier` with the spec's Slack entry as `slack`, and `extra` appended to its
    /// `pandra.toml`.
    pub(crate) async fn new(extra: &str) -> Self {
        Self::serving(slack_server("1.0.0"), extra).await
    }

    /// `notifier` with `server` served under its name and used as `slack`.
    pub(crate) async fn serving(server: Value, extra: &str) -> Self {
        let (name, registry) = start_single_server_registry(server);
        let base = ConfigFixture::new("notifier");
        let fixture = Self { base, registry };
        let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
        let tables = format!(
            "\n[mcp-servers.slack]\nregistry = {}\nregistry-url = \"{}\"\n{extra}",
            toml_edit::Value::from(name.as_str()),
            fixture.registry.url("")
        );
        fixture.base.init_project(&cx, &tables).await;
        fixture.base.build_store(&cx, "notifier").await;
        fixture
    }

    /// Appends `tables` to the project's `pandra.toml` and builds it into the store again.
    pub(crate) async fn rebuild(&self, tables: &str) {
        self.base.append_definition(tables);
        let cx = self.cx(Interaction::NonInteractive, Confirmations::Ask, None);
        self.base.build_store(&cx, "notifier").await;
    }

    pub(crate) fn temp(&self) -> &TempDir {
        &self.base.temp
    }

    /// The fake MCP Registry's host and port, as a `Registry:` row shows them.
    pub(crate) fn registry_host(&self) -> String {
        self.registry.url("").replace("http://", "")
    }

    pub(crate) fn project(&self) -> PathBuf {
        self.base.project()
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.base.file()
    }

    pub(crate) fn configure(&self, text: &str) {
        self.base.write_config(text);
    }

    pub(crate) fn text(&self) -> String {
        self.base.text()
    }

    /// A context in the project directory, with `vars` besides `HOME`.
    pub(crate) fn cx_with(
        &self,
        interaction: Interaction,
        confirmations: Confirmations,
        prompter: Option<Arc<dyn Prompter>>,
        vars: &[(&str, &str)],
    ) -> Context {
        self.base.cx(
            ContextOptions {
                interaction,
                confirmations,
                ..ContextOptions::default()
            },
            vars,
            prompter,
        )
    }

    pub(crate) fn cx(
        &self,
        interaction: Interaction,
        confirmations: Confirmations,
        prompter: Option<Arc<dyn Prompter>>,
    ) -> Context {
        self.cx_with(interaction, confirmations, prompter, &[])
    }

    /// A terminal context asking `prompter` with `Confirmations::Ask` and `vars`.
    pub(crate) fn terminal(
        &self,
        prompter: &Arc<impl Prompter + 'static>,
        vars: &[(&str, &str)],
    ) -> Context {
        let cloned = Arc::clone(prompter);
        let prompter: Arc<dyn Prompter> = cloned;
        self.cx_with(
            Interaction::Terminal,
            Confirmations::Ask,
            Some(prompter),
            vars,
        )
    }

    /// A context on a terminal asking `prompter`, with the fake `security` at `keychain` as the
    /// keychain.
    pub(crate) fn cx_keychain(&self, prompter: Arc<dyn Prompter>, keychain: &Path) -> Context {
        self.base.cx(
            ContextOptions {
                interaction: Interaction::Terminal,
                keychain_program: Some(keychain.to_path_buf()),
                ..ContextOptions::default()
            },
            &[],
            Some(prompter),
        )
    }
}
