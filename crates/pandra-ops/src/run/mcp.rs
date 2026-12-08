//! Planning a run's MCP servers: each server's method, or the replacement or method switch the
//! agent's MCP configuration chooses, where each input's value comes from, whether the user
//! allowed the server to receive its configured values, what the harness would do with the
//! values, and the runner that starts a package, all decided in the preflight from local state;
//! and the launch servers built from that plan, with secret values delivered as placeholders the
//! proxy replaces or as variables the harness's environment holds.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_config::{AllowedServer, Change, HeaderTemplate};
use pandra_harness::{Adapter, MCP_PASSTHROUGH};
use pandra_mcp::CommandServer;
use pandra_package::{
    Execution, InputDecl, McpServer, MethodId, RegistryRef, ServerIdentity, ServerName,
};
use pandra_protocol::{CredentialDelivery, Issue, SecretName, ValueOrigin};
use pandra_secrets::{SecretValue, ValueSource};
use pandra_state::McpUse;
use serde_json::{Value, json};

use crate::Remediation;
use crate::agent::CodeCompared;
use crate::server_block::{Destination, Row, ServerRows, server_lines};

mod document;
mod effective;
pub(crate) mod inputs;
pub(crate) mod launch;
mod plan;

pub(crate) use document::{
    inspected_environment, inspected_servers, planned_document, secret_document,
};
pub(crate) use effective::{EffectiveError, effective_server, packaged_inputs};
pub(crate) use inputs::{
    ExpandedServer, Undeliverable, destination_of, display, dollar_brace_places, expand_at,
    expand_in, input_row, planned_inputs, supplied_of,
};
use inputs::{configured_runner, identity_document, method_identity, runner_of, runtime_runner};
pub(crate) use launch::{
    ClientServer, LaunchedServers, launch_refusal, launch_servers, mcp_wait, passthrough_names,
    proxied_servers, whole_header,
};
pub(crate) use plan::grant_of;
pub(crate) use plan::{
    Secrecy, SecretHeaders, missing_inputs_mcp_set_step, plan_servers, record_of, secrecy_problems,
};

/// How long the harness waits for its servers when one is a package, whose first start downloads
/// it, or a `uv` bundled server, whose first start installs its dependencies.
const PACKAGE_WAIT: Duration = Duration::from_secs(120);

/// The directory of a generation that holds each bundled server's files, under its name, where
/// no adapter writes.
pub(crate) const BUNDLES: &str = "mcp";

/// The directory, in the cache directory, of the environments uv installs `uv` servers into, one
/// for each server's code, named by its digest.
pub(crate) const UV_ENVIRONMENTS: &str = "mcp-uv";

/// How long the harness waits for remote servers alone, Claude Code's own default.
const REMOTE_WAIT: Duration = Duration::from_secs(30);

/// Where an input's value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InputValueSource {
    /// The author fixed it in the method.
    Fixed,
    /// The input's default.
    Default,
    /// A literal of the agent's MCP configuration, or typed at the run's prompt.
    Literal {
        /// The value.
        value: String,
        /// Where the configuration sets it; `None` for an answer at the prompt.
        origin: Option<ValueOrigin>,
    },
    /// A logical secret of the agent's MCP configuration, read when the run starts.
    Secret {
        /// The logical secret.
        name: SecretName,
        /// The whole-header template the value is sent with.
        format: Option<HeaderTemplate>,
        /// Where its value comes from.
        source: ValueSource,
        /// Where the configuration assigns it.
        origin: ValueOrigin,
    },
    /// A value given at the run's prompt, held under `name` with the run's secrets.
    Provided {
        /// The name the value is held under.
        name: SecretName,
        /// The whole-header template the value is sent with.
        format: Option<HeaderTemplate>,
    },
    /// Nowhere: an optional input is left out, a required one is a problem.
    Missing,
}

impl InputValueSource {
    /// The logical secret the value is read from, and its template.
    fn secret(&self) -> Option<(&SecretName, Option<&HeaderTemplate>)> {
        match self {
            Self::Secret { name, format, .. } | Self::Provided { name, format } => {
                Some((name, format.as_ref()))
            }
            _ => None,
        }
    }
}

/// What a planned server runs: one of its package's methods, or a command the user's
/// configuration names.
#[derive(Debug, Clone)]
pub(crate) enum PlannedExecution {
    /// A method's typed view.
    Method(Execution),
    /// A command replacement.
    Command(CommandServer),
}

/// Whether a server may receive its configured values (configuration.md, Allowing servers),
/// decided in planning before any secret is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GrantState {
    /// No MCP configuration is assigned, so the server receives only what the package gives.
    NotAssigned,
    /// The record matches the server as the run would use it.
    Allowed,
    /// An MCP configuration is assigned, but no record allows it.
    NotAllowed {
        /// The record allowing the server as it is now.
        current: AllowedServer,
    },
    /// The record differs from the server as the run would use it.
    Changed {
        /// The record allowing the server as it is now.
        current: AllowedServer,
        /// What differs, destination first.
        changes: Vec<Change>,
    },
}

/// One server of a run, planned.
#[derive(Debug, Clone)]
pub(crate) struct PlannedServer {
    /// The agent's name for it.
    pub(crate) name: ServerName,
    /// What every message shows about it.
    pub(crate) display: ServerDisplay,
    /// The selected method, or `command:<program>` for a command replacement.
    pub(crate) method: MethodId,
    /// What it runs.
    pub(crate) execution: PlannedExecution,
    /// Each input, by name.
    pub(crate) inputs: BTreeMap<String, PlannedInput>,
    /// Whether the run fails when it does not connect: the package's, also for a replacement.
    pub(crate) required: bool,
    /// The program's absolute path, for a package's or a bundled server's runner or a command, or
    /// on a VM the guest's runner's name; `None` for a remote, for a `binary` bundled server,
    /// whose program the launch builds as `<generation>/mcp/<name>/<entry>`, and for a program
    /// not found.
    pub(crate) program: Option<String>,
    /// The environment uv installs a `uv` bundled server's dependencies into,
    /// `<cache>/mcp-uv/<digest hex>`, which it gets as `UV_PROJECT_ENVIRONMENT`; `None` for every
    /// other server.
    pub(crate) uv_environment: Option<PathBuf>,
    /// The MCP Registry entry the server was copied from, or `None` when the package defines it.
    pub(crate) registry: Option<RegistryRef>,
    /// What grants compare: its method or URL with defaults and fixed values.
    pub(crate) server_identity: ServerIdentity,
    /// The MCP configuration assigned to it.
    pub(crate) configuration: Option<String>,
    /// Whether that configuration replaces the packaged server.
    pub(crate) replaced: bool,
    /// Whether it may receive its configured values.
    pub(crate) grant: GrantState,
    /// How its secret values reach it, as a run would send them; `None` where no run decided.
    pub(crate) delivery: Option<CredentialDelivery>,
}

impl PlannedServer {
    /// The URL a remote server connects to, expanded as the dry run's `Method:` line shows it;
    /// `None` for a server that is not remote, and for a URL that does not expand before the
    /// secrets are read.
    pub(crate) fn remote_url(&self) -> Option<String> {
        match inputs::expand_in(&self.execution, &self.inputs, "") {
            Ok(inputs::ExpandedServer::Remote { url, .. }) => Some(url),
            _ => None,
        }
    }

    /// How the run record names the server's configuration.
    pub(crate) fn mcp_use(&self) -> McpUse {
        McpUse {
            configuration: self.configuration.clone(),
            method: self.method.to_string(),
            replaced: self.replaced,
        }
    }
}

/// One input of a planned server.
#[derive(Debug, Clone)]
pub(crate) struct PlannedInput {
    pub(crate) decl: InputDecl,
    pub(crate) source: InputValueSource,
}

/// What every message shows for a server: what it is and where it runs or connects, as its
/// rows show them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerDisplay {
    /// The `Server:` value, escaped: the identity, `remote (an MCP configuration replaces the
    /// package's server)` for a remote replacement, or `command PROGRAM` for a command.
    pub(crate) identity: String,
    /// The `Registry:` value of a registry entry, escaped.
    pub(crate) registry: Option<String>,
    /// Where it runs or connects, as messages show it.
    pub(crate) destination: Destination,
}

impl ServerDisplay {
    /// Its rows with `lead` before and `extra` after.
    pub(crate) fn rows(&self, lead: Vec<Row>, extra: Vec<Row>) -> ServerRows {
        ServerRows {
            lead,
            identity: self.identity.clone(),
            registry: self.registry.clone(),
            check: None,
            destination: Some(self.destination.clone()),
            extra,
        }
    }

    /// Its rows alone, as an issue's `details.identity` carries them for the renderer.
    pub(crate) fn lines(&self) -> Value {
        json!(server_lines(&self.rows(Vec::new(), Vec::new()), 0))
    }
}

/// How the step to another harness names the agent.
#[derive(Debug, Clone)]
pub(crate) enum StepReference {
    /// A reference that runs exactly this package.
    Pinned(String),
    /// A resumed package that only its digest pinned, named once the step is built.
    Held(Arc<HeldPackage>),
}

impl Default for StepReference {
    fn default() -> Self {
        Self::Pinned(String::new())
    }
}

/// A resumed session's package, the store the step to another harness reads its holders from,
/// and the reference the step names when no identity holds it.
#[derive(Debug)]
pub(crate) struct HeldPackage {
    pub(crate) store: pandra_state::Store,
    pub(crate) digest: pandra_package::Digest,
    pub(crate) identity: pandra_protocol::Identity,
    /// The reference that starts a new session of the agent, which `Agent::run_reference` gives.
    pub(crate) fallback: String,
}

/// A run's servers and the problems planning them found.
#[derive(Debug, Clone, Default)]
pub(crate) struct McpPlan {
    /// How messages name the agent.
    pub(crate) agent: String,
    /// The reference the step to another harness runs the agent by ([`Self::step_reference`]).
    pub(crate) reference: StepReference,
    /// What the steps that change the agent's settings name it by with `--agent`
    /// ([`AgentFacts::config_reference`](crate::agent::AgentFacts)).
    pub(crate) config_reference: String,
    /// The first words of the steps ([`crate::remedy::pandra_words`]).
    pub(crate) pandra: Vec<String>,
    /// Whether a bundled server's allowance compares its code.
    pub(crate) code: CodeCompared,
    /// What a step that runs the agent in place of the run repeats of it: the preflight sets it
    /// once its checks chose the steps' permission mode.
    pub(crate) repeated: crate::run::plan::Repeated,
    /// The servers whose method can run, in name order.
    pub(crate) servers: Vec<PlannedServer>,
    /// The problems, each with the steps that fix it.
    pub(crate) problems: Vec<(Issue, Vec<Remediation>)>,
    /// The name of the harness when it expands `${NAME}` in what it receives, so the launch
    /// refuses any `${` the workspace path brings in, as the preflight refused the package's;
    /// `None` when it does not.
    pub(crate) expanded_by: Option<&'static str>,
    /// What the harness cannot take from a server as planned.
    pub(crate) undeliverable: Undeliverable,
    /// The harness's name in the configuration, for the steps that change its settings.
    pub(crate) harness: String,
    /// How the harness delivers servers' values, which decides what the launch refuses.
    pub(crate) delivery: Delivery,
    /// The secret values given at the run's prompt, which the run takes once without reading
    /// them again.
    pub(crate) provided: Provided,
    /// What a dry run notes about servers that the run allows at their first use.
    pub(crate) allowed_at_start: Vec<String>,
    /// The records of servers allowed by a first use or an answer, which the run writes once it
    /// goes on.
    pub(crate) allowances: Vec<super::grants::Allowance>,
}

/// What a harness does with a server's values that the launch has to refuse before it starts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Delivery {
    /// A local server receives each variable only under its own name, which the harness's
    /// environment then holds: none of these names (the harness's own variables, and the proxy
    /// and certificate variables every server receives) may carry one.
    /// `None` when the harness can give a server a variable under another name.
    pub(crate) env_by_name: Option<Vec<&'static str>>,
    /// The variables the run sets or the harness reads for its own settings: those of the
    /// run's configuration and of the host's settings for the harness (such as a model
    /// provider's key), which a server's variable passed by name must not take either.
    pub(crate) run_names: Vec<String>,
    /// The harness drops a remote server's header whose value is empty or only whitespace.
    pub(crate) blank_headers_dropped: bool,
}

impl Delivery {
    /// How `adapter`'s harness delivers values: with the variables it sets, credentials, and
    /// removals, which a server's variable must not overwrite.
    fn of(adapter: &dyn Adapter) -> Self {
        let rules = adapter.rules();
        let env_by_name = rules.server_env_by_name.then(|| {
            rules
                .reserved_env
                .iter()
                .chain(
                    rules
                        .credential_methods
                        .iter()
                        .flat_map(|method| {
                            [Some(&method.variable), method.base_url_variable.as_ref()]
                        })
                        .flatten(),
                )
                .chain(rules.credential_removals)
                .chain(rules.server_env_baseline)
                .chain(MCP_PASSTHROUGH)
                .copied()
                .collect()
        });
        Self {
            env_by_name,
            run_names: Vec::new(),
            blank_headers_dropped: rules.blank_headers_dropped,
        }
    }
}

/// Secret values given at a run's prompt, by the name the inputs refer to: kept until the run
/// takes them, and never printed.
#[derive(Clone, Default)]
pub(crate) struct Provided(Arc<Mutex<BTreeMap<SecretName, SecretValue>>>);

impl Provided {
    /// Keeps `values` for the run.
    pub(crate) fn keep(&self, values: BTreeMap<SecretName, SecretValue>) {
        self.0.lock().expect("no holder panicked").extend(values);
    }

    /// The values kept, which are no longer held here.
    pub(crate) fn take(&self) -> BTreeMap<SecretName, SecretValue> {
        std::mem::take(&mut *self.0.lock().expect("no holder panicked"))
    }
}

impl std::fmt::Debug for Provided {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Provided([redacted])")
    }
}

impl McpPlan {
    /// The reference the step to another harness names: a pinned one as it is, and a held
    /// package under an identity that holds it now, or its fallback when no identity holds it or
    /// the store cannot be read, since the step goes with another error. The held reference is
    /// looked up only here, so the step adds no reference lookup until it is built.
    pub(crate) fn step_reference(&self) -> String {
        match &self.reference {
            StepReference::Pinned(reference) => reference.clone(),
            StepReference::Held(held) => {
                super::approval::held_reference(&held.store, &held.digest, &held.identity)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| held.fallback.clone())
            }
        }
    }

    /// The logical secrets the servers' configured values are read from: a run reads them only
    /// once every assigned server is allowed.
    pub(crate) fn secret_names(&self) -> Vec<SecretName> {
        self.servers
            .iter()
            .filter(|server| server.grant == GrantState::Allowed)
            .flat_map(|server| server.inputs.values())
            .filter_map(|input| match &input.source {
                InputValueSource::Secret { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }
}

/// A server as an MCP configuration makes it: the method it switches to, or its replacement,
/// with the inputs that method declares.
#[derive(Debug, Clone)]
pub(crate) struct EffectiveServer {
    /// What it runs.
    pub(crate) execution: PlannedExecution,
    /// Its method id, or `command:<program>`.
    pub(crate) method: MethodId,
    /// The inputs it declares, by name.
    pub(crate) inputs: BTreeMap<String, InputDecl>,
    /// What grants compare.
    pub(crate) server_identity: ServerIdentity,
    /// Whether it replaces the packaged server.
    pub(crate) replaced: bool,
    /// The server messages name: the package's, or the compiled replacement; `None` for a
    /// command.
    shown: Option<McpServer>,
}

impl EffectiveServer {
    /// The server `name` of the package as `config mcp` shows it with `inputs` and the
    /// configuration `configuration`, and the record that allows it so, comparing a bundled
    /// server's code as `code` says.
    ///
    /// # Errors
    ///
    /// The [`ExpandError`](pandra_package::ExpandError) of a value the server does not take.
    pub(crate) fn planned(
        self,
        name: &ServerName,
        package_server: &McpServer,
        inputs: BTreeMap<String, PlannedInput>,
        configuration: &str,
        code: CodeCompared,
    ) -> Result<(PlannedServer, AllowedServer), pandra_package::ExpandError> {
        let expanded = expand_in(&self.execution, &inputs, "")?;
        let record = record_of(
            &self.server_identity,
            &self.execution,
            &inputs,
            Some(&expanded),
            code,
        );
        let planned = self.unanswered(name, package_server, inputs, configuration);
        Ok((planned, record))
    }

    /// The server `name` of the package with `inputs`, some of which may have no value yet, under
    /// the configuration `configuration`.
    pub(crate) fn unanswered(
        self,
        name: &ServerName,
        package_server: &McpServer,
        inputs: BTreeMap<String, PlannedInput>,
        configuration: &str,
    ) -> PlannedServer {
        let expanded = expand_in(&self.execution, &inputs, "").ok();
        let display = display(&self, expanded.as_ref(), &inputs);
        PlannedServer {
            name: name.clone(),
            display,
            method: self.method,
            program: match &self.execution {
                PlannedExecution::Command(command) => Some(command.program.clone()),
                PlannedExecution::Method(_) => None,
            },
            uv_environment: None,
            execution: self.execution,
            inputs,
            required: package_server.required,
            registry: if self.replaced {
                None
            } else {
                package_server.registry.clone()
            },
            server_identity: self.server_identity,
            configuration: Some(configuration.to_owned()),
            replaced: self.replaced,
            grant: GrantState::Allowed,
            delivery: None,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
