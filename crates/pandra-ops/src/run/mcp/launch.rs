//! The launch servers built from the plan: the servers the harness starts or connects to, the
//! client servers Pandra itself connects to, and the delivery of secret values as placeholders the
//! proxy replaces or as variables the harness's environment holds.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use pandra_config::HeaderTemplate;
use pandra_harness::{
    EnvValue, HeaderValue, LaunchArg, MCP_PASSTHROUGH, McpLaunchServer, McpLaunchTransport,
    RemoteKind,
};
use pandra_package::bundle::Runtime;
use pandra_package::{
    Execution, Expanded, Piece, RegistryType, ServerName, Untrusted, is_header_text,
};
use pandra_protocol::{
    CommandLine, ErrorCode, HeaderForm, Issue, IssueCode, MCP_ENV_PREFIX, ReservedEnv,
    RuntimeMcpServer, RuntimeTransport, SecretName,
};
use pandra_proxy::{Binding, ProxyPlan};
use pandra_secrets::SecretValue;
use serde_json::json;

use super::{
    BUNDLES, Delivery, ExpandedServer, McpPlan, PACKAGE_WAIT, PlannedExecution, PlannedServer,
    REMOTE_WAIT, SecretHeaders, dollar_brace_places, expand_at,
};
use crate::run::secrets::LaunchAdditions;
use crate::{OpError, Remediation};

/// The launch servers of `plan` for the workspace `workspace`, with each bundled server's files at
/// `<generation>/mcp/<name>` and the runs' secrets delivered:
/// a secret header value becomes a placeholder bound in `proxy` for the server's origin, or, with
/// the proxy off (`proxy` is `None`), a reference to a `PANDRA_MCP_S<n>` variable; a secret in a
/// stdio server's environment is such a reference too, or, on a harness that passes a server's
/// variables only by name, the variable of the name the server reads. The variables are in the returned
/// additions, which join the launch after the adapter built it, so the adapter sees names and
/// placeholders only. `resolved` is borrowed: one logical secret may serve several inputs.
///
/// # Errors
///
/// `preflight_failed` with an `input_invalid` issue when a value no longer expands, which the
/// preflight's own expansion already ruled out, or a header value built from a secret has a
/// control character; with an `mcp_value_unsupported` issue when the workspace path brings `${`
/// into a text the harness would expand, or, with the proxy off, a secret header value holds
/// `${`, or the path of a bundled server's directory or uv environment holds `${`;
/// `mcp_value_undeliverable` when such a path is not UTF-8, or when the harness passes variables
/// by name and two servers read
/// one name with different values or a server reads one the harness or Pandra uses, or when the
/// harness drops a blank header and a secret header is blank; and the proxy's error for an origin
/// it cannot bind. No message holds a secret value.
///
/// # Panics
///
/// When a planned package or a bundled server of the `node` or `uv` runtime has no runner, which
/// planning reports as a blocker, or a secret the plan names was not read.
pub(crate) fn launch_servers(
    plan: &McpPlan,
    resolved: &BTreeMap<SecretName, SecretValue>,
    workspace: &str,
    generation: &Path,
    mut proxy: Option<&mut ProxyPlan>,
    proxy_on: &CommandLine,
    client: Vec<ClientServer>,
) -> Result<LaunchedServers, OpError> {
    let secret_headers = if proxy.is_some() {
        SecretHeaders::Proxied
    } else {
        SecretHeaders::InEnvironment
    };
    let mut additions = LaunchAdditions::default();
    let mut servers = Vec::new();
    let mut by_name = ByName::default();
    for planned in &plan.servers {
        let refused = |code, message, place| launch_refusal(planned, code, message, place);
        // (1) The values: text for literals, opaque pieces for secrets, whose values stay here.
        let secrets = InputSecrets::of(planned, resolved);
        // (2) Expanded for the workspace, with a bundled server's files in the generation.
        let (root, uv_environment) = bundle_paths(plan, planned, generation)?;
        let expanded = expand_at(
            &planned.execution,
            &planned.inputs,
            workspace,
            root.as_deref().unwrap_or_default(),
        )
        .map_err(|error| {
            refused(
                IssueCode::InputInvalid,
                format!(
                    "MCP server \"{}\" cannot start: {error}",
                    Untrusted(planned.name.as_str())
                ),
                None,
            )
        })?;
        // A runner found on the host, else the program the runtime names, such as a `binary`
        // server's entry point.
        let program = match &expanded {
            ExpandedServer::Package { program, .. } => planned.program.clone().or(program.clone()),
            ExpandedServer::Remote { .. } => None,
        };
        if let Some(harness) = plan.expanded_by
            && let Some((place, what)) =
                dollar_brace_places(&expanded, program.as_deref(), secret_headers).pop()
        {
            return Err(refused(
                IssueCode::McpValueUnsupported,
                format!(
                    "MCP server \"{}\" cannot start: {what} contains \"${{\" once the workspace path is in it, which {harness} would expand",
                    Untrusted(planned.name.as_str())
                ),
                Some(place),
            ));
        }
        // The workspace path can make an argument start with `~/` (`~${WORKSPACE}`), which the
        // planning, with no workspace yet, could not see.
        if let Some((place, what)) = plan.undeliverable.argument_places(&expanded).pop() {
            return Err(refused(
                IssueCode::McpValueUndeliverable,
                format!(
                    "MCP server \"{}\" cannot start: {what}",
                    Untrusted(planned.name.as_str())
                ),
                Some(place),
            ));
        }
        // (3) and (4): stdio values as variables, remote headers as placeholders or variables.
        let transport = match expanded {
            ExpandedServer::Package { args, env, .. } => {
                let mut delivered =
                    deliver_env(plan, planned, env, &secrets, &mut by_name, &mut additions)?;
                // The package refuses `UV_PROJECT_ENVIRONMENT` in a `uv` server's own variables.
                if let Some(path) = uv_environment {
                    delivered.push((UV_PROJECT_ENVIRONMENT.to_owned(), EnvValue::Text(path)));
                }
                McpLaunchTransport::Stdio {
                    program: program.expect("a planned package or command has its program"),
                    args,
                    env: delivered,
                }
            }
            ExpandedServer::Remote { kind, url, headers } => McpLaunchTransport::Remote {
                headers: deliver_headers(
                    plan,
                    planned,
                    headers,
                    &url,
                    &secrets,
                    proxy.as_deref_mut().ok_or(proxy_on),
                    &mut additions,
                )?,
                kind,
                url,
            },
        };
        servers.push(McpLaunchServer {
            name: planned.name.clone(),
            transport,
        });
    }
    let (warnings, recorded) =
        add_client_servers(plan, client, &mut servers, &mut by_name, &mut additions)?;
    Ok(LaunchedServers {
        servers,
        additions,
        warnings,
        recorded,
    })
}

/// The servers a run launches its harness with, the files and variables they need, the
/// warnings about client servers left out, and what the run records of the client servers kept.
pub(crate) struct LaunchedServers {
    pub(crate) servers: Vec<McpLaunchServer>,
    pub(crate) additions: LaunchAdditions,
    pub(crate) warnings: Vec<Issue>,
    pub(crate) recorded: Vec<RuntimeMcpServer>,
}

/// An MCP server an ACP client adds to its session, as a runtime server.
#[derive(Debug)]
pub struct ClientServer {
    /// The server's name.
    pub name: ServerName,
    /// How the harness reaches it.
    pub transport: ClientTransport,
}

/// How the harness reaches a [`ClientServer`]. Values are secrets: they reach the harness only
/// through variables its generated configuration refers to.
#[derive(Debug)]
pub enum ClientTransport {
    /// A program the harness starts.
    Stdio {
        /// The program, as the client gave it.
        command: String,
        /// Its arguments, as the client gave them.
        args: Vec<String>,
        /// Its environment variables.
        env: Vec<(String, SecretValue)>,
    },
    /// A server reached over streamable HTTP.
    Http {
        /// The URL, as the client gave it.
        url: String,
        /// The headers of every request.
        headers: Vec<(String, SecretValue)>,
    },
}

impl ClientServer {
    /// What a record keeps of the server: its name, its transport, and its program's name or
    /// its URL's origin, never an argument, a header, or a value.
    fn recorded(&self) -> RuntimeMcpServer {
        let (transport, program_or_origin) = match &self.transport {
            ClientTransport::Stdio { command, .. } => (
                RuntimeTransport::Stdio,
                Path::new(command)
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            ),
            ClientTransport::Http { url, .. } => (
                RuntimeTransport::Http,
                pandra_proxy::Origin::from_url(url)
                    .map_or_else(|_| String::new(), |o| o.to_string()),
            ),
        };
        RuntimeMcpServer {
            name: self.name.as_str().to_owned(),
            transport,
            program_or_origin,
        }
    }
}

/// Adds the `client` servers to the run's `servers`: a name the agent's own servers (or an
/// earlier client server) have is left out with a warning, and every value goes into a variable
/// of the harness's environment, as a packaged server's secret does.
///
/// # Errors
///
/// `mcp_value_undeliverable` naming the client server when the harness cannot receive one of its
/// values intact: a `${` the harness would expand, an argument it would rewrite, a header it
/// would drop or that has a control character, or a variable it can pass only by a name another
/// server, the harness, or Pandra uses.
fn add_client_servers(
    plan: &McpPlan,
    client: Vec<ClientServer>,
    servers: &mut Vec<McpLaunchServer>,
    by_name: &mut ByName,
    additions: &mut LaunchAdditions,
) -> Result<(Vec<Issue>, Vec<RuntimeMcpServer>), OpError> {
    let packaged = servers.len();
    let mut warnings = Vec::new();
    let mut recorded = Vec::new();
    let mut values = 0;
    for server in client {
        let kept = server.recorded();
        let name = server.name;
        if let Some(index) = servers.iter().position(|known| known.name == name) {
            let shown = Untrusted(name.as_str());
            let message = if index < packaged {
                format!(
                    "the client's MCP server \"{shown}\" has the name of the agent's own server; using the agent's"
                )
            } else {
                format!("the client gave MCP server \"{shown}\" twice; using the first")
            };
            warnings.push(Issue {
                code: IssueCode::McpClientServerSkipped,
                message,
                details: Some(json!({ "server": name.as_str() })),
            });
            continue;
        }
        recorded.push(kept);
        let transport = match server.transport {
            ClientTransport::Stdio { command, args, env } => client_stdio(
                plan,
                &name,
                command,
                args,
                env,
                &mut values,
                by_name,
                additions,
            )?,
            ClientTransport::Http { url, headers } => {
                client_http(plan, &name, url, headers, &mut values, additions)?
            }
        };
        servers.push(McpLaunchServer { name, transport });
    }
    Ok((warnings, recorded))
}

/// The error of a client server `name` whose value cannot reach the harness, as `what` says.
fn client_refusal(plan: &McpPlan, name: &ServerName, what: &str) -> OpError {
    undeliverable(
        format!(
            "MCP server \"{}\" cannot start: {what}",
            Untrusted(name.as_str())
        ),
        plan,
        &[name],
    )
    // The client changes its own server's settings: no step of the package's applies.
    .without_remediation()
}

/// How the harness starts the client's stdio server `name`, with each variable's value in the
/// harness's environment.
#[expect(
    clippy::too_many_arguments,
    reason = "the server's parts and the run's shared accumulators"
)]
fn client_stdio(
    plan: &McpPlan,
    name: &ServerName,
    command: String,
    args: Vec<String>,
    env: Vec<(String, SecretValue)>,
    values: &mut usize,
    by_name: &mut ByName,
    additions: &mut LaunchAdditions,
) -> Result<McpLaunchTransport, OpError> {
    if let Some(harness) = plan.expanded_by
        && (command.contains("${") || args.iter().any(|arg| arg.contains("${")))
    {
        return Err(client_refusal(
            plan,
            name,
            &format!("its command or an argument contains \"${{\", which {harness} would expand"),
        ));
    }
    if let Some(what) = plan.undeliverable.command_problem(&command) {
        return Err(client_refusal(plan, name, &what));
    }
    if let Some((_, what)) = plan.undeliverable.tilde_args(&args).pop() {
        return Err(client_refusal(plan, name, &what));
    }
    let mut delivered = Vec::new();
    for (variable_name, value) in env {
        if variable_name.parse::<pandra_package::EnvVarName>().is_err() {
            return Err(client_refusal(
                plan,
                name,
                &format!(
                    "{} is not an environment variable's name",
                    Untrusted(&variable_name)
                ),
            ));
        }
        // A process's environment cannot hold a NUL, so the harness would not start.
        if value.expose().contains('\0') {
            return Err(client_refusal(
                plan,
                name,
                &format!("the value of {} contains a NUL", Untrusted(&variable_name)),
            ));
        }
        let variable = match &plan.delivery.env_by_name {
            None => client_variable(&value, values, additions),
            Some(_) => by_name
                .add(plan, name, &variable_name, value, additions)
                .map_err(OpError::without_remediation)?,
        };
        delivered.push((variable_name, EnvValue::Reference { variable }));
    }
    Ok(McpLaunchTransport::Stdio {
        program: command,
        args,
        env: delivered,
    })
}

/// How the harness reaches the client's HTTP server `name`, with each header's value in the
/// harness's environment.
fn client_http(
    plan: &McpPlan,
    name: &ServerName,
    url: String,
    headers: Vec<(String, SecretValue)>,
    values: &mut usize,
    additions: &mut LaunchAdditions,
) -> Result<McpLaunchTransport, OpError> {
    let expands = plan.expanded_by;
    if let Some(harness) = expands
        && url.contains("${")
    {
        return Err(client_refusal(
            plan,
            name,
            &format!("its URL contains \"${{\", which {harness} would expand"),
        ));
    }
    let mut delivered = Vec::new();
    for (header, value) in headers {
        let text = value.expose();
        let shown = Untrusted(&header);
        let problem = if plan.delivery.blank_headers_dropped && text.trim().is_empty() {
            Some(format!(
                "the value of header {shown} is empty or only whitespace, and the harness would leave the header out without a message"
            ))
        } else if !is_header_text(text) {
            Some(format!("header {shown} has a control character"))
        } else if let Some(harness) = plan.undeliverable.headers_in_file() {
            // A client's header is a secret, and no proxy stands in for it.
            Some(format!(
                "header {shown} holds a secret, which {harness} would keep in a file"
            ))
        } else if let Some(harness) = expands
            && text.contains("${")
        {
            Some(format!(
                "{harness} would expand the \"${{\" in the value of header {shown}"
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(client_refusal(plan, name, &problem));
        }
        let variable = client_variable(&value, values, additions);
        delivered.push((header, HeaderValue::EnvReference { variable }));
    }
    Ok(McpLaunchTransport::Remote {
        kind: RemoteKind::StreamableHttp,
        url,
        headers: delivered,
    })
}

/// Adds a `PANDRA_MCP_C<n>` variable holding a client server's `value` to `additions`, and
/// returns its name.
fn client_variable(
    value: &SecretValue,
    count: &mut usize,
    additions: &mut LaunchAdditions,
) -> String {
    *count += 1;
    let name = format!("{MCP_ENV_PREFIX}C{count}");
    set_env(additions, &name, OsString::from(value.expose()));
    name
}

/// The `preflight_failed` error of a server that cannot start, with its issue at `place`.
pub(crate) fn launch_refusal(
    planned: &PlannedServer,
    code: IssueCode,
    message: String,
    place: Option<String>,
) -> OpError {
    let mut details = json!({
        "server": planned.name.as_str(),
        "identity": planned.display.lines(),
    });
    if let Some(place) = place {
        details["place"] = json!(place);
    }
    OpError::new(ErrorCode::PreflightFailed, message.clone()).with_issues(vec![Issue {
        code,
        message,
        details: Some(details),
    }])
}

/// `planned`'s variables `env` as the harness receives them: each one's text, or a reference to
/// a variable of the harness's environment that holds its secret.
fn deliver_env(
    plan: &McpPlan,
    planned: &PlannedServer,
    env: Vec<(String, Expanded)>,
    secrets: &InputSecrets<'_>,
    by_name: &mut ByName,
    additions: &mut LaunchAdditions,
) -> Result<Vec<(String, EnvValue)>, OpError> {
    env.into_iter()
        .map(|(name, value)| {
            if let Some(text) = value.to_text() {
                return Ok((name, EnvValue::Text(text)));
            }
            let value = secrets.env_value(&value);
            let variable = match &plan.delivery.env_by_name {
                None => variable(OsString::from(value), additions),
                Some(_) => by_name.add(
                    plan,
                    &planned.name,
                    &name,
                    SecretValue::new(value),
                    additions,
                )?,
            };
            Ok((name, EnvValue::Reference { variable }))
        })
        .collect()
}

/// Where a bundled server `planned` runs from, `<generation>/mcp/<name>`, and its uv
/// environment, as the texts the harness receives; both `None` for any other server.
fn bundle_paths(
    plan: &McpPlan,
    planned: &PlannedServer,
    generation: &Path,
) -> Result<(Option<String>, Option<String>), OpError> {
    let root = match &planned.execution {
        PlannedExecution::Method(Execution::Bundle(_)) => {
            let root = generation.join(BUNDLES).join(planned.name.as_str());
            Some(path_text(plan, planned, &root, "its directory", None)?)
        }
        _ => None,
    };
    let uv_environment = planned
        .uv_environment
        .as_deref()
        .map(|path| {
            let place = Some(format!("env.{UV_PROJECT_ENVIRONMENT}"));
            path_text(plan, planned, path, "its uv environment", place)
        })
        .transpose()?;
    Ok((root, uv_environment))
}

/// The variable that names the environment uv installs a `uv` bundled server's dependencies into.
pub(super) const UV_PROJECT_ENVIRONMENT: &str = "UV_PROJECT_ENVIRONMENT";

/// `path`, which holds `what` of `planned`, as the text the harness receives: refused at `place`
/// as [`path_problem`] says. Planning refuses such a path before the run changes anything; this
/// keeps the launch from passing one on.
fn path_text(
    plan: &McpPlan,
    planned: &PlannedServer,
    path: &Path,
    what: &str,
    place: Option<String>,
) -> Result<String, OpError> {
    if let Some((code, reason)) = path_problem(path, what, plan.expanded_by) {
        return Err(launch_refusal(
            planned,
            code,
            format!(
                "MCP server \"{}\" cannot start: {reason}",
                Untrusted(planned.name.as_str())
            ),
            place,
        ));
    }
    Ok(path
        .to_str()
        .expect("path_problem refuses a path that is not UTF-8")
        .to_owned())
}

/// Why the harness cannot take `path`, which holds `what`: `mcp_value_undeliverable` when it is
/// not UTF-8, which its configuration cannot hold, and `mcp_value_unsupported` when it holds `${`
/// and `harness` would expand it; `None` when it can.
pub(super) fn path_problem(
    path: &Path,
    what: &str,
    harness: Option<&str>,
) -> Option<(IssueCode, String)> {
    let Some(text) = path.to_str() else {
        return Some((
            IssueCode::McpValueUndeliverable,
            format!("the path of {what} is not UTF-8"),
        ));
    };
    let harness = harness.filter(|_| text.contains("${"))?;
    Some((
        IssueCode::McpValueUnsupported,
        format!("the path of {what} contains \"${{\", which {harness} would expand"),
    ))
}

/// The secret value of each input of a server that takes one, with its template.
struct InputSecrets<'a>(BTreeMap<&'a str, (&'a SecretValue, Option<&'a HeaderTemplate>)>);

impl<'a> InputSecrets<'a> {
    /// The secrets of `planned`'s inputs, from `resolved`.
    fn of(planned: &'a PlannedServer, resolved: &'a BTreeMap<SecretName, SecretValue>) -> Self {
        Self(
            planned
                .inputs
                .iter()
                .filter_map(|(input, planned)| {
                    let (name, format) = planned.source.secret()?;
                    let value = resolved
                        .get(name)
                        .expect("the run reads every secret the plan names");
                    Some((input.as_str(), (value, format)))
                })
                .collect(),
        )
    }

    /// The real value of a header with secrets in it, each secret's template applied.
    fn header_value(&self, value: &Expanded) -> String {
        self.join(value, |secret, format| match format {
            Some(format) => format.apply(secret),
            None => secret.to_owned(),
        })
    }

    /// The real value of an environment variable with secrets in it; templates are for headers.
    fn env_value(&self, value: &Expanded) -> String {
        self.join(value, |secret, _| secret.to_owned())
    }

    fn join(
        &self,
        value: &Expanded,
        each: impl Fn(&str, Option<&HeaderTemplate>) -> String,
    ) -> String {
        let mut text = String::new();
        for piece in value.pieces() {
            match piece {
                Piece::Text(part) => text.push_str(part),
                Piece::Opaque { input } => {
                    let (secret, format) = self.0[input.as_str()];
                    text.push_str(&each(secret.expose(), format));
                }
            }
        }
        text
    }
}

impl Delivery {
    /// Why a server's variable `name`, holding a secret, cannot reach the server on a harness that
    /// passes variables by name; `None` when it can. It holds for the name alone, so the
    /// preflight refuses it before the run starts, and the launch again.
    fn by_name_refusal(&self, name: &str) -> Option<String> {
        let reserved = self.env_by_name.as_ref()?;
        let name = Untrusted(name);
        let pandras = name.0.starts_with(PANDRA_PREFIX)
            || ReservedEnv::pandra().reservation(name.0).is_some();
        if reserved.contains(&name.0) || pandras {
            return Some(format!(
                "the harness passes a server's variables by name and sets {name} itself, or hands it to every server"
            ));
        }
        if self.run_names.iter().any(|used| used == name.0) {
            return Some(format!(
                "the harness passes a server's variables by name, and the run's configuration or the harness's own settings already use {name}"
            ));
        }
        if places_programs(name.0) {
            return Some(format!(
                "the harness passes a server's variables by name, so {name} would also change how the harness and every command it runs find and load programs"
            ));
        }
        // In the harness's environment the variable reaches every command the agent runs and
        // every runner the harness starts, such as a `node` that launches the harness itself.
        RegistryType::configures_any_runner(name.0).then(|| {
            format!(
                "the harness passes a server's variables by name, so {name} would also configure the harness's own programs"
            )
        })
    }

    /// The places and the problems of `expanded`'s variables that hold a secret and cannot reach
    /// the server by name.
    pub(super) fn by_name_places(&self, expanded: &ExpandedServer) -> Vec<(String, String)> {
        let ExpandedServer::Package { env, .. } = expanded else {
            return Vec::new();
        };
        env.iter()
            .filter(|(_, value)| value.to_text().is_none())
            .filter_map(|(name, _)| {
                let why = self.by_name_refusal(name)?;
                Some((
                    format!("env.{name}"),
                    format!("it reads {} from a secret, but {why}", Untrusted(name)),
                ))
            })
            .collect()
    }
}

/// The variables local servers receive under their own names, for a harness that passes them so:
/// which server set each name, and to what.
#[derive(Default)]
struct ByName(BTreeMap<String, (ServerName, SecretValue)>);

impl ByName {
    /// Sets `name` to `value` in the harness's environment for `planned`, and returns it.
    ///
    /// The harness passes a local server its variables by name only and cannot rename them (Codex
    /// 0.167, and its main branch of 2026-11-11), so a name two servers read from different values,
    /// or one of the harness's or Pandra's own variables, would reach a server with another
    /// value; the run is refused instead. Once the harness can rename a variable, its servers get
    /// opaque names as on the other harnesses, and this goes.
    fn add(
        &mut self,
        plan: &McpPlan,
        server: &ServerName,
        name: &str,
        value: SecretValue,
        additions: &mut LaunchAdditions,
    ) -> Result<String, OpError> {
        if let Some(why) = plan.delivery.by_name_refusal(name) {
            return Err(undeliverable(
                format!(
                    "MCP server \"{}\" reads {} from a secret, but {why}",
                    Untrusted(server.as_str()),
                    Untrusted(name)
                ),
                plan,
                &[server],
            ));
        }
        if let Some((other, earlier)) = self.0.get(name) {
            if earlier.expose() == value.expose() {
                return Ok(name.to_owned());
            }
            return Err(undeliverable(
                format!(
                    "MCP servers \"{}\" and \"{}\" both read {} with different values, but the harness passes a server's variables by name, so both would receive one of them",
                    Untrusted(other.as_str()),
                    Untrusted(server.as_str()),
                    Untrusted(name)
                ),
                plan,
                &[other, server],
            ));
        }
        set_env(additions, name, OsString::from(value.expose()));
        self.0.insert(name.to_owned(), (server.clone(), value));
        Ok(name.to_owned())
    }
}

/// Whether `name` changes how every process that inherits it starts beyond the baseline the
/// harness hands every server (`PATH`, `HOME`, `SHELL`, `TMPDIR`): the libraries the loader adds
/// and the files a shell runs first.
fn places_programs(name: &str) -> bool {
    const NAMES: &[&str] = &["BASH_ENV", "ENV"];
    NAMES.contains(&name) || name.starts_with("LD_") || name.starts_with("DYLD_")
}

/// The prefix of the variables Pandra sets in a run, which no server's variable may take.
const PANDRA_PREFIX: &str = "PANDRA_";

/// The error of a value that cannot reach `servers` on this harness, with the step that runs the
/// agent on a harness that can deliver it, in the permission mode the run's steps take.
fn undeliverable(message: String, plan: &McpPlan, servers: &[&ServerName]) -> OpError {
    let names: Vec<&str> = servers.iter().map(|server| server.as_str()).collect();
    let reference = plan.step_reference();
    let quoted: Vec<String> = names
        .iter()
        .map(|name| format!("\"{}\"", Untrusted(name)))
        .collect();
    OpError::new(ErrorCode::McpValueUndeliverable, message)
        .with_details(json!({ "servers": names }))
        .with_remediation(Remediation {
            command: CommandLine::new(
                plan.pandra
                    .iter()
                    .map(String::as_str)
                    .chain(["run", reference.as_str()])
                    .chain(plan.repeated.args())
                    .chain(["--harness", "HARNESS", "--prompt", "..."]),
            ),
            needs_user: true,
            description: format!(
                "run the agent on another harness, or change MCP server {} so it reads its value under a name of its own",
                quoted.join(" or ")
            ),
        })
}

/// Adds a `PANDRA_MCP_S<n>` variable holding `value` to `additions`, and returns its name.
fn variable(value: OsString, additions: &mut LaunchAdditions) -> String {
    let name = format!("{MCP_ENV_PREFIX}S{}", additions.env.len() + 1);
    set_env(additions, &name, value);
    name
}

/// Sets `name` to `value` in the harness's environment.
fn set_env(additions: &mut LaunchAdditions, name: &str, value: OsString) {
    additions
        .env
        .push((OsString::from(name), LaunchArg::Text(value)));
}

/// The headers of the remote `planned` at `url`: text as it is, and a value with a secret in it,
/// built by `real`, as a placeholder `proxy` replaces or, without one, a variable in `additions`;
/// without the proxy, `proxy` holds the command that turns it back on, for the refusals it causes.
fn deliver_headers(
    plan: &McpPlan,
    planned: &PlannedServer,
    headers: Vec<(String, Expanded)>,
    url: &str,
    secrets: &InputSecrets<'_>,
    mut proxy: Result<&mut ProxyPlan, &CommandLine>,
    additions: &mut LaunchAdditions,
) -> Result<Vec<(String, HeaderValue)>, OpError> {
    let refused = |code, message, name: &str| {
        launch_refusal(planned, code, message, Some(format!("headers.{name}")))
    };
    let mut sent = Vec::new();
    for (name, value) in headers {
        if let Some(text) = value.to_text() {
            sent.push((name, HeaderValue::Text(text)));
            continue;
        }
        let header = SecretValue::new(secrets.header_value(&value));
        if plan.delivery.blank_headers_dropped && header.expose().trim().is_empty() {
            return Err(undeliverable(
                format!(
                    "MCP server \"{}\": the secret value of header {} is empty or only whitespace, and the harness would leave the header out without a message",
                    Untrusted(planned.name.as_str()),
                    Untrusted(&name)
                ),
                plan,
                &[&planned.name],
            ));
        }
        if !is_header_text(header.expose()) {
            return Err(refused(
                IssueCode::InputInvalid,
                format!(
                    "MCP server \"{}\": header {} has a control character",
                    Untrusted(planned.name.as_str()),
                    Untrusted(&name)
                ),
                &name,
            ));
        }
        let value = match &mut proxy {
            Ok(proxy) => {
                let placeholder = proxy.add(Binding {
                    origin: pandra_proxy::Origin::from_url(url)?,
                    header: name.clone(),
                    form: HeaderForm::Whole,
                    value: header,
                })?;
                HeaderValue::Placeholder(placeholder.as_str().to_owned())
            }
            Err(proxy_on) if plan.expanded_by.is_some() && header.expose().contains("${") => {
                return Err(refused(
                    IssueCode::McpValueUnsupported,
                    format!(
                        "MCP server \"{}\": with secret-proxy = false, the harness would expand the \"${{\" in the secret value of header {}",
                        Untrusted(planned.name.as_str()),
                        Untrusted(&name),
                    ),
                    &name,
                )
                .with_remediation(Remediation {
                    command: (*proxy_on).clone(),
                    needs_user: false,
                    description: "turn the secret proxy back on".to_owned(),
                }));
            }
            Err(_) => HeaderValue::EnvReference {
                variable: variable(OsString::from(header.expose()), additions),
            },
        };
        sent.push((name, value));
    }
    Ok(sent)
}

/// The origin of each remote server that receives a secret through the proxy, with how a warning
/// names it, so that a redirect away from it names the server.
pub(crate) fn proxied_servers(
    servers: &[McpLaunchServer],
    agent: &str,
) -> Vec<(pandra_proxy::Origin, String)> {
    servers
        .iter()
        .filter_map(|server| match &server.transport {
            McpLaunchTransport::Remote { url, headers, .. }
                if headers
                    .iter()
                    .any(|(_, value)| matches!(value, HeaderValue::Placeholder(_))) =>
            {
                let origin = pandra_proxy::Origin::from_url(url).ok()?;
                let named = format!(
                    "MCP server \"{}\" of {}",
                    Untrusted(server.name.as_str()),
                    Untrusted(agent)
                );
                Some((origin, named))
            }
            _ => None,
        })
        .collect()
}

/// The names of [`MCP_PASSTHROUGH`] that the harness's environment sets, in that list's order:
/// `child_env` is the run's child environment before the adapter's variables, after removals and
/// configured values, and `additions` the variables the run adds after the launch, such as the
/// proxy's.
pub(crate) fn passthrough_names(
    child_env: &[(OsString, OsString)],
    additions: &LaunchAdditions,
) -> Vec<String> {
    MCP_PASSTHROUGH
        .iter()
        .filter(|name| {
            child_env.iter().any(|(set, _)| set == **name)
                || additions.env.iter().any(|(set, _)| set == **name)
        })
        .map(|name| (*name).to_owned())
        .collect()
}

/// How long the harness waits for `servers`: longer when one is a package, whose first start
/// downloads it, or a `uv` bundled server, whose first start installs its dependencies.
pub(crate) fn mcp_wait(servers: &[PlannedServer]) -> Duration {
    if servers.iter().any(|server| match &server.execution {
        PlannedExecution::Method(Execution::Package(_)) | PlannedExecution::Command(_) => true,
        PlannedExecution::Method(Execution::Bundle(bundle)) => {
            bundle.manifest().runtime() == Runtime::Uv
        }
        PlannedExecution::Method(Execution::Remote(_)) => false,
    }) {
        PACKAGE_WAIT
    } else {
        REMOTE_WAIT
    }
}

/// Whether `input` is a whole header value of `execution`, the one place a header template
/// applies: a remote's header with no value of its own, as a registry entry declares a secret
/// header, or one whose value is the input's placeholder alone.
pub(crate) fn whole_header(execution: &PlannedExecution, input: &str) -> bool {
    let PlannedExecution::Method(Execution::Remote(remote)) = execution else {
        return false;
    };
    let placeholder = format!("{{{input}}}");
    remote
        .headers()
        .iter()
        .any(|header| match &header.fields.value {
            None => header.name == input,
            Some(value) => *value == placeholder,
        })
}
