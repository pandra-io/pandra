//! Planning each server: where each input's value comes from, whether the user allowed the server its values, and the runner that
//! starts a package.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pandra_config::{
    AllowedInput, AllowedServer, ConfigIssue, ConfigProblem, ConfigRead, Configuration, Located,
    McpConfiguration, ProblemKind, Rule, RunSettings, ServerAssignment, ValueSpec,
};
use pandra_fs::{Dirs, EnvVars, find_program, is_executable_file};
use pandra_harness::Adapter;
use pandra_package::bundle::Runtime;
use pandra_package::{
    Execution, InputDecl, Manifest, McpServer, ServerIdentity, ServerName, Untrusted,
    bundle_fixed_arguments, fixed_arguments,
};
use pandra_protocol::{
    Backend, CommandLine, CredentialDelivery, Identity, Issue, IssueCode, SecretName,
};
use serde_json::{Value, json};

use super::launch::{UV_PROJECT_ENVIRONMENT, path_problem};
use super::{
    Delivery, EffectiveError, ExpandedServer, GrantState, InputValueSource, McpPlan,
    PlannedExecution, PlannedInput, PlannedServer, ServerDisplay, StepReference, UV_ENVIRONMENTS,
    Undeliverable, configured_runner, display, dollar_brace_places, effective_server, expand_at,
    input_row, method_identity, planned_inputs, runner_of, runtime_runner, supplied_of,
};
use crate::agent::{AgentFacts, CodeCompared};
use crate::config::load::configuration_blocker;
use crate::config::names::Proposed;
use crate::remedy::option_args;
use crate::run::prepare::read_host_files;
use crate::run::vm::env::GUEST_HOME;
use crate::server_block::{ServerRows, server_lines};
use crate::{Interaction, Remediation};

/// Whether `record` allows the server whose record would be `current`.
pub(crate) fn grant_of(record: Option<&AllowedServer>, current: AllowedServer) -> GrantState {
    let Some(record) = record else {
        return GrantState::NotAllowed { current };
    };
    let changes = record.changes_to(&current);
    if changes.is_empty() {
        GrantState::Allowed
    } else {
        GrantState::Changed { current, changes }
    }
}

/// A configured value given to an input that cannot take it (mcp.md, Secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Secrecy {
    /// A logical secret for an input the server does not declare secret.
    NotSecret { input: String, secret: SecretName },
    /// A literal for an input the server declares secret.
    Literal { input: String },
}

/// The configured values of `configured` that `inputs` cannot take, by input name; inputs the
/// server does not declare, or whose value its author fixes, are not checked here.
pub(crate) fn secrecy_problems<'a>(
    inputs: &BTreeMap<String, InputDecl>,
    configured: impl IntoIterator<Item = (&'a String, &'a ValueSpec)>,
) -> Vec<Secrecy> {
    configured
        .into_iter()
        .filter_map(|(input, spec)| {
            let decl = inputs.get(input).filter(|decl| decl.fixed.is_none())?;
            match spec {
                ValueSpec::Secret { name, .. } if !decl.is_secret => Some(Secrecy::NotSecret {
                    input: input.clone(),
                    secret: name.clone(),
                }),
                ValueSpec::Literal(_) if decl.is_secret => Some(Secrecy::Literal {
                    input: input.clone(),
                }),
                _ => None,
            }
        })
        .collect()
}

/// The assignment a record compares: the user-supplied source of each input, the URL as the run
/// would expand it, the fixed arguments of `execution` with the supplied inputs kept as
/// placeholders, and a bundled server's digest when `code` compares it.
fn assignment_of(
    execution: &PlannedExecution,
    inputs: &BTreeMap<String, PlannedInput>,
    expanded_url: Option<String>,
    code: CodeCompared,
) -> ServerAssignment {
    let supplied = supplied_of(inputs);
    let inputs: BTreeMap<String, AllowedInput> = inputs
        .iter()
        .filter_map(|(name, input)| {
            let source = match &input.source {
                InputValueSource::Literal { value, .. } => AllowedInput::Value(value.clone()),
                InputValueSource::Secret { name, format, .. }
                | InputValueSource::Provided { name, format } => AllowedInput::Secret {
                    name: name.clone(),
                    format: format.clone(),
                },
                _ => return None,
            };
            Some((name.clone(), source))
        })
        .collect();
    let mut digest = None;
    let arguments = match execution {
        PlannedExecution::Method(Execution::Package(package)) => {
            fixed_arguments(package, &supplied)
                .expect("planning checked the fixed arguments against the bound")
        }
        PlannedExecution::Method(Execution::Bundle(bundle)) => {
            digest = (code == CodeCompared::Yes).then(|| *bundle.digest());
            bundle_fixed_arguments(bundle, &supplied)
                .expect("planning checked the fixed arguments against the bound")
        }
        PlannedExecution::Method(Execution::Remote(_)) => Vec::new(),
        // A command's inputs are all supplied, so each stays its placeholder.
        PlannedExecution::Command(command) => command
            .fixed_arguments()
            .expect("planning checked the fixed arguments against the bound"),
    };
    ServerAssignment {
        inputs,
        expanded_url,
        arguments,
        digest,
    }
}

/// The record that allows the server `identity` running `execution` with `inputs`, at the URL
/// `expanded` connects to, if any, comparing a bundled server's code as `code` says.
pub(crate) fn record_of(
    identity: &ServerIdentity,
    execution: &PlannedExecution,
    inputs: &BTreeMap<String, PlannedInput>,
    expanded: Option<&ExpandedServer>,
    code: CodeCompared,
) -> AllowedServer {
    let expanded_url = match expanded {
        Some(ExpandedServer::Remote { url, .. }) => Some(url.clone()),
        _ => None,
    };
    AllowedServer::of(
        identity,
        &assignment_of(execution, inputs, expanded_url, code),
    )
}

/// How a secret reaches a header: through the proxy, which keeps it from the harness, or in the
/// harness's environment, from which the harness expands the header's value once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretHeaders {
    Proxied,
    InEnvironment,
}

/// What a planning step reads beside the package.
struct PlanInputs<'a> {
    config: Option<&'a Configuration>,
    env: &'a EnvVars,
    dirs: &'a Dirs,
    adapter: &'a dyn Adapter,
    secret_headers: SecretHeaders,
    delivery: &'a Delivery,
    backend: Backend,
}

/// Plans the MCP servers of `manifest`, of the agent that messages name and steps refer to as
/// `agent` says: applies the agent's MCP configurations (a method switch, a replacement, values),
/// compares each assigned server with its allowed-server record, takes each other input's value
/// from the package, checks the values against the harness's limits, finds each program from
/// `[runners]` or `PATH`, or for a VM run names the guest's runner, and names a `uv` server's
/// environment in the cache directory of `dirs`. Reads no secret, starts nothing, and writes
/// nothing.
pub(crate) fn plan_servers(
    manifest: &Manifest,
    settings: &RunSettings,
    config: Option<&Configuration>,
    env: &EnvVars,
    dirs: &Dirs,
    adapter: &dyn Adapter,
    agent: &AgentFacts<'_>,
) -> McpPlan {
    let mut plan = McpPlan {
        // The identity, never the reference as written, which can be `.`.
        agent: agent.identity.to_string(),
        reference: StepReference::Pinned(agent.reference.to_owned()),
        config_reference: agent.config_reference.to_owned(),
        pandra: agent.pandra.clone(),
        code: agent.code,
        expanded_by: adapter
            .expands_dollar_brace()
            .then(|| adapter.display_name()),
        undeliverable: Undeliverable::of(adapter),
        harness: adapter.kind().as_str().to_owned(),
        ..McpPlan::default()
    };
    let mut delivery = Delivery::of(adapter);
    if delivery.env_by_name.is_some() {
        // A host file that cannot be read gives no names; the launch reads it again and fails.
        let host_files = read_host_files(&adapter.host_files(env, dirs.home())).unwrap_or_default();
        delivery.run_names = settings
            .environment
            .iter()
            .chain(&settings.target_environment)
            .map(|var| var.name.clone())
            .chain(adapter.host_env_names(&host_files))
            .collect();
    }
    let inputs = PlanInputs {
        config,
        env,
        dirs,
        adapter,
        secret_headers: if settings.secret_proxy.value {
            SecretHeaders::Proxied
        } else {
            SecretHeaders::InEnvironment
        },
        delivery: &delivery,
        backend: settings.backend.value,
    };
    let mut proposed = Proposed::new(config);
    for (name, server) in &manifest.mcp_servers {
        // Pandra's answer tool takes these names; a package's server under one could be taken
        // for it.
        if name.is_reserved() {
            plan.problems.push((reserved_name(name), Vec::new()));
            continue;
        }
        let mut planner = Planner {
            name,
            facts: agent,
            problems: &mut plan.problems,
            proposed: &mut proposed,
        };
        if let Some(planned) = planner.server(server, &inputs) {
            plan.servers.push(planned);
        }
    }
    plan.delivery = delivery;
    plan
}

/// The `mcp_server_name_reserved` problem of the package's server `name`.
fn reserved_name(name: &ServerName) -> Issue {
    Issue {
        code: IssueCode::McpServerNameReserved,
        message: format!(
            "the MCP server name `{}` is reserved for Pandra's answer tool: a name may not start with `pandra-answer` or `pandra_answer`",
            Untrusted(name.as_str())
        ),
        details: Some(json!({ "server": name.as_str() })),
    }
}

/// The environment uv installs a `uv` bundled server's dependencies into, outside its read-only
/// files, one for each code: `<cache>/mcp-uv/<digest hex>`, with the host's cache directory of
/// `dirs` or, on a VM, the guest's on its disk, since the host's cache is not shared with it;
/// `None` for every other server.
fn uv_environment(execution: &PlannedExecution, dirs: &Dirs, backend: Backend) -> Option<PathBuf> {
    let PlannedExecution::Method(Execution::Bundle(bundle)) = execution else {
        return None;
    };
    let cache = match backend {
        Backend::Host => dirs.cache_dir().to_path_buf(),
        Backend::Vm => Path::new(GUEST_HOME).join(".cache/pandra"),
    };
    (bundle.manifest().runtime() == Runtime::Uv)
        .then(|| cache.join(UV_ENVIRONMENTS).join(bundle.digest().hex()))
}

/// The configuration's problem of the value at `key`, on `line` of the file `path`, which is not
/// `expected`, as an issue of the run.
fn invalid_value(path: PathBuf, key: String, line: u32, expected: &'static str) -> Issue {
    let problem = ConfigProblem {
        path,
        kind: ProblemKind::Invalid(vec![ConfigIssue {
            key,
            line,
            rule: Rule::InvalidValue { expected },
        }]),
    };
    configuration_blocker(&ConfigRead::Unreadable(problem))
        .expect("an unreadable configuration is a blocker")
}

/// Plans one server, adding what it finds to `problems`.
struct Planner<'a, 'p> {
    name: &'a ServerName,
    /// The agent the server belongs to, as the steps and messages name it.
    facts: &'a AgentFacts<'a>,
    problems: &'p mut Vec<(Issue, Vec<Remediation>)>,
    /// Shared across every server of the plan so two servers never propose the same name.
    proposed: &'p mut Proposed<'a>,
}

impl Planner<'_, '_> {
    fn server(&mut self, server: &McpServer, given: &PlanInputs<'_>) -> Option<PlannedServer> {
        let identity = self.facts.identity.to_string();
        // (1) The agent's MCP configuration for the server.
        let assigned = given.config.and_then(|config| {
            let mcp_name = config.agent(&identity)?.value.mcp.get(self.name.as_str())?;
            let configuration = config
                .mcp
                .get(&mcp_name.value)
                .expect("the reader refuses undefined MCP configurations");
            Some((&mcp_name.value, configuration))
        });
        // (2) The server it makes: a replacement, a method switch, or the default method.
        let effective = match effective_server(server, assigned.map(|(_, c)| &c.value)) {
            Ok(effective) => effective,
            Err(error) => {
                self.effective_problem(server, error, assigned);
                return None;
            }
        };
        // (3) Where each input's value comes from.
        let configured = assigned.map(|(_, configuration)| &configuration.value.inputs);
        let inputs = planned_inputs(
            &effective.inputs,
            assigned.map(|(name, configuration)| (name.as_str(), &configuration.value)),
            given.config,
        );
        let secrecy = configured.map_or_else(Vec::new, |configured| {
            secrecy_problems(
                &effective.inputs,
                configured.iter().map(|(name, spec)| (name, &spec.value)),
            )
        });
        // (4) Expanded as the launch will, with an empty workspace and server directory since
        // the preflight has neither, for the display and the harness's limits; the launch checks
        // them again once they are in.
        let expanded = expand_at(&effective.execution, &inputs, "", "");
        let display = display(&effective, expanded.as_ref().ok(), &inputs);
        // (5) The program: a package's or a bundled server's runner, or a command's.
        let program = self.program(&effective.execution, given, &display);
        let uv_environment = uv_environment(&effective.execution, given.dirs, given.backend);
        self.check_bundle_paths(
            &effective.execution,
            uv_environment.as_deref(),
            given,
            &display,
        );
        let mcp_name = assigned.map(|(name, _)| name.clone());
        for problem in &secrecy {
            self.secrecy_problem(problem, mcp_name.as_deref().unwrap_or_default(), &display);
        }
        // The transport is known before any value, so a missing value is not asked for first.
        let transport = Undeliverable::of(given.adapter).transport_places(&effective.execution);
        self.undeliverable(transport, &display);
        if !self.any_missing(&inputs, mcp_name.as_deref(), &display) && secrecy.is_empty() {
            self.check_expanded(&expanded, program.as_deref(), given, &display);
        }
        // (6) Whether the user allowed the server to receive its configured values.
        let grant = mcp_name.as_ref().map_or(GrantState::NotAssigned, |_| {
            let current = record_of(
                &effective.server_identity,
                &effective.execution,
                &inputs,
                expanded.as_ref().ok(),
                self.facts.code,
            );
            let record = given.config.and_then(|config| {
                config
                    .allowed_servers
                    .get(&identity)?
                    .get(self.name.as_str())
            });
            grant_of(record.map(|record| &record.value), current)
        });
        let delivery = match (&effective.execution, given.secret_headers) {
            (PlannedExecution::Method(Execution::Remote(_)), SecretHeaders::Proxied) => {
                CredentialDelivery::Proxy
            }
            _ => CredentialDelivery::Environment,
        };
        Some(PlannedServer {
            name: self.name.clone(),
            display,
            method: effective.method,
            execution: effective.execution,
            inputs,
            required: server.required,
            program,
            uv_environment,
            registry: if effective.replaced {
                None
            } else {
                server.registry.clone()
            },
            server_identity: effective.server_identity,
            delivery: Some(delivery),
            configuration: mcp_name,
            replaced: effective.replaced,
            grant,
        })
    }

    /// The program that starts `execution`: a package's or a bundled server's runner, found on
    /// the host or, on a VM, the guest's by its name, or a command's program.
    fn program(
        &mut self,
        execution: &PlannedExecution,
        given: &PlanInputs<'_>,
        display: &ServerDisplay,
    ) -> Option<String> {
        let runner = match execution {
            PlannedExecution::Command(command) => {
                return self.command_program(&command.program, given.env, display);
            }
            PlannedExecution::Method(Execution::Package(package)) => {
                runner_of(package.registry_type())
            }
            PlannedExecution::Method(Execution::Bundle(bundle)) => {
                runtime_runner(bundle.manifest().runtime())
            }
            PlannedExecution::Method(Execution::Remote(_)) => None,
        };
        let (runner, hint) = runner?;
        match given.backend {
            // The guest starts the server with its own runner, on its own `PATH`.
            Backend::Vm => Some(runner.to_owned()),
            Backend::Host => self.runner(runner, hint, given, display),
        }
    }

    /// Adds a problem for each required input without a value, attaching the server's combined
    /// remediation once (to the first missing input), and says whether there was one.
    fn any_missing(
        &mut self,
        inputs: &BTreeMap<String, PlannedInput>,
        mcp_name: Option<&str>,
        display: &ServerDisplay,
    ) -> bool {
        let missing: Vec<(&String, &PlannedInput)> = inputs
            .iter()
            .filter(|(_, planned)| {
                planned.source == InputValueSource::Missing && planned.decl.is_required
            })
            .collect();
        if missing.is_empty() {
            return false;
        }
        let mut steps = self.setup_steps(&missing, mcp_name);
        for (input, planned) in &missing {
            let step_list = if self.facts.interaction == Interaction::Terminal {
                steps.clone()
            } else {
                std::mem::take(&mut steps)
            };
            self.input_missing(input, &planned.decl, display, step_list);
        }
        true
    }

    /// The problems of the server's values as expanded: one that does not expand, and one the
    /// harness would expand again.
    fn check_expanded(
        &mut self,
        expanded: &Result<ExpandedServer, pandra_package::ExpandError>,
        program: Option<&str>,
        given: &PlanInputs<'_>,
        display: &ServerDisplay,
    ) {
        match expanded {
            Err(error) => self.add(
                IssueCode::InputInvalid,
                format!(
                    "MCP server \"{}\" of {}: {error}",
                    Untrusted(self.name.as_str()),
                    Untrusted(self.facts.name)
                ),
                json!({ "server": self.name.as_str(), "identity": display.lines() }),
                [],
            ),
            Ok(expanded) => {
                if given.adapter.expands_dollar_brace() {
                    self.check_dollar_brace(
                        expanded,
                        program,
                        given.secret_headers,
                        display,
                        given.adapter.display_name(),
                    );
                }
                let undeliverable = Undeliverable::of(given.adapter);
                let mut places = undeliverable.argument_places(expanded);
                places.extend(undeliverable.secret_header_places(expanded, given.secret_headers));
                places.extend(given.delivery.by_name_places(expanded));
                self.undeliverable(places, display);
            }
        }
    }

    /// The problems of values the harness cannot take as planned, at their places.
    fn undeliverable(&mut self, places: Vec<(String, String)>, display: &ServerDisplay) {
        for (place, what) in places {
            self.add(
                IssueCode::McpValueUndeliverable,
                format!("MCP server \"{}\": {what}", Untrusted(self.name.as_str())),
                json!({
                    "servers": [self.name.as_str()],
                    "place": place,
                    "identity": display.lines(),
                }),
                [],
            );
        }
    }

    /// The problem of a configuration whose server cannot run.
    fn effective_problem(
        &mut self,
        server: &McpServer,
        error: EffectiveError,
        assigned: Option<(&String, &Located<McpConfiguration>)>,
    ) {
        match error {
            EffectiveError::Unsupported { method, reasons } => {
                self.unsupported(server, &method, &reasons);
            }
            EffectiveError::UnknownMethod { written, why } => self.add(
                IssueCode::McpMethodUnknown,
                format!(
                    "MCP server \"{}\" of {}: method {} is not one it can use: {why}",
                    Untrusted(self.name.as_str()),
                    Untrusted(self.facts.name),
                    Untrusted(&written)
                ),
                json!({ "server": self.name.as_str(), "method": written }),
                [],
            ),
            EffectiveError::Replacement { reasons } => {
                let (mcp_name, configuration) =
                    assigned.expect("only a configuration replaces a server");
                let line = configuration
                    .value
                    .change
                    .as_ref()
                    .map_or(configuration.at.line, |change| change.at.line);
                let mut issue = invalid_value(
                    configuration.at.file.to_path_buf(),
                    format!("mcp.{mcp_name}"),
                    line,
                    "a replacement that can run",
                );
                if let Some(details) = issue.details.as_mut() {
                    details["reasons"] = json!(reasons);
                }
                self.problems.push((issue, Vec::new()));
            }
        }
    }

    /// The problem of a configured value the input cannot take.
    fn secrecy_problem(&mut self, problem: &Secrecy, mcp_name: &str, display: &ServerDisplay) {
        let identity = self.facts.identity.to_string();
        match problem {
            Secrecy::NotSecret { input, secret } => self.add(
                IssueCode::InputNotSecret,
                format!(
                    "MCP server \"{}\" of {}: input \"{}\" is not secret, so it cannot take the logical secret \"{}\"",
                    Untrusted(self.name.as_str()),
                    Untrusted(&identity),
                    Untrusted(input),
                    secret.as_str()
                ),
                json!({
                    "server": self.name.as_str(),
                    "input": input,
                    "identity": display.lines(),
                }),
                [Remediation {
                    command: CommandLine::new(self.facts.pandra.iter().cloned().chain([
                        "config".to_owned(),
                        "mcp".to_owned(),
                        "set".to_owned(),
                        mcp_name.to_owned(),
                        "--agent".to_owned(),
                        self.facts.config_reference.to_owned(),
                        "--server".to_owned(),
                        self.name.as_str().to_owned(),
                        "--value".to_owned(),
                        format!("{input}=VALUE"),
                    ])),
                    needs_user: true,
                    description: "give the input a value".to_owned(),
                }],
            ),
            Secrecy::Literal { input } => self.add(
                IssueCode::InputInvalid,
                format!(
                    "MCP server \"{}\" of {}: input {} is secret; give it with --secret",
                    Untrusted(self.name.as_str()),
                    Untrusted(&identity),
                    Untrusted(input)
                ),
                json!({
                    "server": self.name.as_str(),
                    "input": input,
                    "identity": display.lines(),
                }),
                [],
            ),
        }
    }

    /// A command's program: a name without `/` looked up on `PATH`, else the path as the
    /// configuration resolved it.
    fn command_program(
        &mut self,
        program: &str,
        env: &EnvVars,
        display: &ServerDisplay,
    ) -> Option<String> {
        if program.contains('/') {
            return Some(program.to_owned());
        }
        let found = find_program(program, env).and_then(|path| path.to_str().map(str::to_owned));
        if found.is_none() {
            self.runner_missing(
                format!(
                    "MCP server \"{}\" needs {}, which is not on PATH",
                    Untrusted(self.name.as_str()),
                    Untrusted(program)
                ),
                program,
                "install it, or give its path in the MCP configuration",
                display,
            );
        }
        found
    }

    fn add(
        &mut self,
        code: IssueCode,
        message: String,
        details: Value,
        steps: impl IntoIterator<Item = Remediation>,
    ) {
        self.problems.push((
            Issue {
                code,
                message,
                details: Some(details),
            },
            steps.into_iter().collect(),
        ));
    }

    /// The problem for a method that cannot run, with every reason. Its identity is the
    /// registry's, when there is one: without a runnable method there is nothing else to name.
    fn unsupported(&mut self, server: &McpServer, method: &str, reasons: &[String]) {
        let identity: Vec<String> = server
            .registry
            .iter()
            .flat_map(|_| {
                server_lines(
                    &ServerRows::of_identity(&method_identity(server.registry.as_ref(), None)),
                    0,
                )
            })
            .collect();
        self.add(
            IssueCode::McpMethodUnsupported,
            format!(
                "MCP server \"{}\" of {}: its method {} cannot run: {}",
                Untrusted(self.name.as_str()),
                Untrusted(self.facts.name),
                Untrusted(method),
                reasons.join("; ")
            ),
            json!({
                "server": self.name.as_str(),
                "method": method,
                "reasons": reasons,
                "identity": identity,
            }),
            [],
        );
    }

    /// The steps that configure missing inputs: nothing when configuration is disabled
    /// (`--no-config` or `PANDRA_NO_CONFIG`), `config setup` on a terminal, and `config secret
    /// set` (when any missing input is secret) plus `config mcp set` otherwise.
    fn setup_steps(
        &mut self,
        missing: &[(&String, &PlannedInput)],
        mcp_name: Option<&str>,
    ) -> Vec<Remediation> {
        if self.facts.config_disabled {
            return Vec::new();
        }
        // A resumed session's `reference` is a bare digest, which `config mcp set` and `config
        // setup` cannot resolve for a local project; use its configuration reference instead.
        let agent_ref = if self.facts.reference.starts_with("sha256:") {
            self.facts.config_reference
        } else {
            self.facts.reference
        };
        if self.facts.interaction == Interaction::Terminal {
            return vec![Remediation {
                command: CommandLine::new(
                    self.facts
                        .pandra
                        .iter()
                        .map(String::as_str)
                        .chain(["config", "setup", agent_ref]),
                ),
                needs_user: true,
                description: "configure the input".to_owned(),
            }];
        }
        let mut steps = Vec::new();
        if missing.iter().any(|(_, planned)| planned.decl.is_secret) {
            steps.push(Remediation {
                command: CommandLine::new(
                    self.facts
                        .pandra
                        .iter()
                        .map(String::as_str)
                        .chain(["config", "secret", "set", "NAME", "--env", "VAR"]),
                ),
                needs_user: false,
                description: "register a logical secret if needed".to_owned(),
            });
        }
        steps.push(missing_inputs_mcp_set_step(
            &self.facts.pandra,
            agent_ref,
            self.facts.identity,
            self.name.as_str(),
            mcp_name,
            missing,
            self.proposed,
        ));
        steps
    }

    /// The problem for a required input with no value.
    fn input_missing(
        &mut self,
        input: &str,
        decl: &InputDecl,
        display: &ServerDisplay,
        steps: Vec<Remediation>,
    ) {
        let secret = if decl.is_secret { " (secret)" } else { "" };
        let disabled = if self.facts.config_disabled {
            " Configuration is disabled (--no-config or PANDRA_NO_CONFIG); run on a terminal to enter it, or enable a configuration file."
        } else {
            ""
        };
        let identity = server_lines(&display.rows(Vec::new(), vec![input_row(input, decl)]), 0);
        let mut details = json!({
            "server": self.name.as_str(),
            "input": input,
            "secret": decl.is_secret,
            "identity": identity,
        });
        if self.facts.config_disabled {
            details["config_disabled"] = json!(true);
        }
        self.add(
            IssueCode::InputMissing,
            format!(
                "MCP server \"{}\" of {} needs input \"{}\"{secret}, which is not configured.{disabled}",
                Untrusted(self.name.as_str()),
                Untrusted(self.facts.name),
                Untrusted(input)
            ),
            details,
            steps,
        );
    }

    /// The problems for the texts of `expanded` and `program` that hold `${`, which `harness`
    /// would expand.
    fn check_dollar_brace(
        &mut self,
        expanded: &ExpandedServer,
        program: Option<&str>,
        secret_headers: SecretHeaders,
        display: &ServerDisplay,
        harness: &str,
    ) {
        for (place, what) in dollar_brace_places(expanded, program, secret_headers) {
            self.add(
                IssueCode::McpValueUnsupported,
                format!(
                    "MCP server \"{}\": {what} contains \"${{\", which {harness} would expand; it cannot be sent as written",
                    Untrusted(self.name.as_str())
                ),
                json!({
                    "server": self.name.as_str(),
                    "place": place,
                    "identity": display.lines(),
                }),
                [],
            );
        }
    }

    /// The problems of a bundled server's paths the harness cannot take, before the run prepares
    /// anything: its directory, which is below the data directory in a generation whose other
    /// components are ASCII without `$`, and its uv environment `uv_environment`.
    fn check_bundle_paths(
        &mut self,
        execution: &PlannedExecution,
        uv_environment: Option<&Path>,
        given: &PlanInputs<'_>,
        display: &ServerDisplay,
    ) {
        if !matches!(execution, PlannedExecution::Method(Execution::Bundle(_))) {
            return;
        }
        let harness = given
            .adapter
            .expands_dollar_brace()
            .then(|| given.adapter.display_name());
        let paths = [
            (Some(given.dirs.data_dir()), "its directory", None),
            (
                uv_environment,
                "its uv environment",
                Some(UV_PROJECT_ENVIRONMENT),
            ),
        ];
        for (path, what, variable) in paths {
            let Some((code, reason)) = path.and_then(|path| path_problem(path, what, harness))
            else {
                continue;
            };
            self.add(
                code,
                format!("MCP server \"{}\": {reason}", Untrusted(self.name.as_str())),
                json!({
                    "server": self.name.as_str(),
                    "place": variable.map(|name| format!("env.{name}")),
                    "identity": display.lines(),
                }),
                [],
            );
        }
    }

    /// The program `runner`: `[runners]`, else `PATH`, with `hint` for installing it. Nothing is
    /// executed.
    fn runner(
        &mut self,
        runner: &str,
        hint: &str,
        given: &PlanInputs<'_>,
        display: &ServerDisplay,
    ) -> Option<String> {
        let (config, env, home) = (given.config, given.env, given.dirs.home());
        let configured =
            config.and_then(|config| config.runners.get(runner).map(|written| (config, written)));
        let found = if let Some((config, written)) = configured {
            let path = configured_runner(config, &written.value, env, home)
                .filter(|path| is_executable_file(path));
            let Some(path) = path else {
                let issue = invalid_value(
                    config.path().to_owned(),
                    format!("runners.{runner}"),
                    written.at.line,
                    "an existing executable file",
                );
                self.problems.push((issue, Vec::new()));
                return None;
            };
            path
        } else {
            let Some(path) = find_program(runner, env) else {
                self.runner_missing(
                    format!(
                        "MCP server \"{}\" needs {runner}, which is not on PATH",
                        Untrusted(self.name.as_str())
                    ),
                    runner,
                    hint,
                    display,
                );
                return None;
            };
            path
        };
        if let Some(text) = found.to_str() {
            Some(text.to_owned())
        } else {
            self.runner_missing(
                format!(
                    "MCP server \"{}\": the path of {runner} is not UTF-8, which mcp.json cannot hold",
                    Untrusted(self.name.as_str())
                ),
                runner,
                hint,
                display,
            );
            None
        }
    }

    fn runner_missing(
        &mut self,
        message: String,
        runner: &str,
        hint: &str,
        display: &ServerDisplay,
    ) {
        self.add(
            IssueCode::RunnerMissing,
            message,
            json!({
                "server": self.name.as_str(),
                "runner": runner,
                "identity": display.lines(),
            }),
            [Remediation {
                command: CommandLine::new(Vec::<String>::new()),
                needs_user: true,
                description: hint.to_owned(),
            }],
        );
    }
}

/// Builds the `pandra config mcp set` remediation step for a server's missing required inputs,
/// reusing `mcp_name` when assigned or proposing a distinct name from `proposed`.
pub(crate) fn missing_inputs_mcp_set_step(
    pandra: &[String],
    agent_ref: &str,
    identity: &Identity,
    server: &str,
    mcp_name: Option<&str>,
    missing: &[(&String, &PlannedInput)],
    proposed: &mut Proposed<'_>,
) -> Remediation {
    let mcp_name = mcp_name.map_or_else(|| proposed.mcp(identity, server), str::to_owned);
    let mut words = pandra.to_vec();
    words.extend([
        "config".to_owned(),
        "mcp".to_owned(),
        "set".to_owned(),
        mcp_name,
    ]);
    words.extend(option_args("--agent", agent_ref));
    words.extend(option_args("--server", server));
    for (input, planned) in missing {
        let (flag, value) = if planned.decl.is_secret {
            ("--secret", "NAME")
        } else {
            ("--value", "VALUE")
        };
        words.extend(option_args(flag, &format!("{input}={value}")));
    }
    Remediation {
        command: CommandLine::new(words),
        needs_user: true,
        description: "assign the missing inputs, naming a logical secret for each secret one"
            .to_owned(),
    }
}
