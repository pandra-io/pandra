//! The network rules of a VM run, built in the preflight: the destinations its preset gives, those
//! the configuration and the flags add, and the ports it publishes; and the guest's network files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::Ipv4Addr;

use pandra_config::{
    KeyPath, Location, PolicySettings, Resolved, RunSettings, SetBy, ValueSpec, VmSettings,
};
use pandra_guest::boot::GuestFile;
use pandra_harness::GuestLogin;
use pandra_net::{Destination, HostPattern, NetConfig, Refusal, RefusalReason, Rules, Scope};
use pandra_package::bundle::Runtime;
use pandra_package::{Escaped, Execution, RegistryType, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, InteractionMode, Issue, IssueCode, NetworkDestination, NetworkPreset,
    NetworkSection, PublishSpec, SessionNetwork, ValueOrigin, ValueOriginKind,
};
use pandra_proxy::Origin;
use pandra_state::SessionRecord;
use serde_json::json;

use super::login::login_destinations;
use super::plan::VmPlanInput;
use crate::policy::Approvals;
use crate::problems::{Problems, issue};
use crate::run::dry_run::placeholder_ids;
use crate::run::mcp::{PlannedExecution, PlannedServer};
use crate::run::plan::PlannedBackend;
use crate::run::preflight::preflight_resume_in;
use crate::run::{PreflightMode, Preflighted, ResumePrompt, ResumeRequest, RunOptions, VmOptions};
use crate::session::SessionChoice;
use crate::{Context, OpError};

/// The most destinations a run adds through the `policy` tables and `--allow-host` together.
pub(crate) const MAX_ADDED_DESTINATIONS: usize = 1024;

/// The most ports a run publishes through the `vm` tables and `--publish` together.
pub(crate) const MAX_PUBLISHED_PORTS: usize = 256;

/// What put a destination in a run's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DestinationSource {
    /// The origin of the target's credential.
    Model,
    /// An origin of the host's login the guest uses.
    Login,
    /// A host of the token for named hosts of this name.
    Token(String),
    /// The remote MCP server of this name.
    McpServer(String),
    /// The registry of the runner of the first package server of this name.
    Runner(String),
    /// The `balanced` preset's list.
    Balanced,
    /// A `policy` table's `allow-hosts`.
    Config(ValueOrigin),
    /// `--allow-host`.
    Flag,
    /// An approval for the session's VM disk: `pandra policy allow host`, or an ACP client's.
    Approved,
}

/// A destination of a run's rules, with what put it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedDestination {
    pub destination: Destination,
    pub source: DestinationSource,
}

/// A run's network: its preset, its destinations in order, and the ports it publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkPlan {
    pub preset: NetworkPreset,
    pub destinations: Vec<PlannedDestination>,
    pub publish: Vec<PublishSpec>,
}

impl NetworkPlan {
    /// The rules the stack enforces: every destination, and every public one under `open`; a
    /// server's address that is local, or one of the host's addresses `host_addrs` at launch, is
    /// left out, since the host's addresses can change after the plan.
    pub(crate) fn to_rules(&self, host_addrs: &[Ipv4Addr]) -> Rules {
        let (scope, destinations) = self.rule_parts(host_addrs);
        Rules::new(scope, destinations)
    }

    /// The scope and the destinations of [`to_rules`](Self::to_rules).
    pub(crate) fn rule_parts(&self, host_addrs: &[Ipv4Addr]) -> (Scope, Vec<Destination>) {
        let scope = if self.preset == NetworkPreset::Open {
            Scope::AllPublic
        } else {
            Scope::Listed
        };
        let destinations = self
            .destinations
            .iter()
            .filter(|planned| {
                !matches!(planned.source, DestinationSource::McpServer(_))
                    || package_may_name(&planned.destination, host_addrs)
            })
            .map(|planned| planned.destination.clone())
            .collect();
        (scope, destinations)
    }

    /// The network as a run's start reports it: the preset and how many destinations it lists.
    pub(crate) fn session_network(&self) -> SessionNetwork {
        SessionNetwork {
            preset: self.preset,
            destinations: u32::try_from(self.destinations.len()).unwrap_or(u32::MAX),
        }
    }

    /// The destinations the configuration and the flags added, as `HOST:PORT`, which the run
    /// record keeps.
    pub(crate) fn added_hosts(&self) -> Vec<String> {
        self.destinations
            .iter()
            .filter(|planned| {
                matches!(
                    planned.source,
                    DestinationSource::Config(_) | DestinationSource::Flag
                )
            })
            .map(|planned| planned.destination.to_string())
            .collect()
    }

    /// Adds `destinations`, approved for the session, after the others with the source
    /// [`DestinationSource::Approved`]; a destination the plan lists already keeps its source and
    /// is listed once.
    pub(crate) fn add_approved(&mut self, destinations: &[Destination]) {
        let mut listed: HashSet<Destination> = self
            .destinations
            .iter()
            .map(|planned| planned.destination.clone())
            .collect();
        for destination in destinations {
            if listed.insert(destination.clone()) {
                self.destinations.push(PlannedDestination {
                    destination: destination.clone(),
                    source: DestinationSource::Approved,
                });
            }
        }
    }
}

/// The networks a preflight plans for a run: its own, what stops it, and each wider preset's.
#[derive(Debug, Clone)]
pub(crate) struct PlannedNetworks {
    pub plan: NetworkPlan,
    /// What its planning found wrong with the run's own network, which stops the run.
    pub issues: Vec<Issue>,
    /// The plan of each preset wider than the run's, with the run's other inputs, or why it
    /// cannot be planned, which stops nothing until the preset is asked for.
    pub wider: Vec<(NetworkPreset, Result<NetworkPlan, OpError>)>,
}

/// The networks of the run of `input`: its preset is `--network-preset`'s, else the one recorded for
/// its session's disk in `approvals`, else the configuration's, else `minimal`; the destinations
/// `approvals` keeps come after every other, and what stops the run goes to `problems`.
pub(crate) fn plan_network(
    cx: &Context,
    input: &VmPlanInput<'_>,
    (login, approvals): (Option<&GuestLogin>, &Approvals),
    problems: &mut Problems,
) -> PlannedNetworks {
    let settings = input.settings;
    let preset = input
        .options
        .network
        .or(approvals.network)
        .or_else(|| {
            settings
                .policy
                .network
                .as_ref()
                .map(|network| network.value)
        })
        .unwrap_or_default();
    let model = model_origin(settings);
    // The launch reads the addresses again and fails without them.
    let host = super::egress::planned_host_addrs(cx, problems);
    let inputs = NetworkInputs {
        preset,
        settings,
        model_origin: model.as_deref(),
        login,
        servers: &input.mcp.servers,
        flag_hosts: &input.options.allow_hosts,
        flag_ports: &input.options.publish,
        approved_hosts: &approvals.hosts,
        host_addrs: &host,
    };
    let mut own = Problems::default();
    let plan = network_plan(&inputs, &mut own);
    let issues: Vec<Issue> = own.found().iter().map(|(issue, _)| issue.clone()).collect();
    problems.extend(own.into_found());
    let wider = NetworkPreset::ALL
        .into_iter()
        .filter(|wider| *wider > preset)
        .map(|wider| {
            let inputs = NetworkInputs {
                preset: wider,
                ..inputs
            };
            let mut found = Problems::default();
            let plan = network_plan(&inputs, &mut found);
            let planned = if found.is_empty() {
                Ok(plan)
            } else {
                Err(network_error(wider, found.into_issues()))
            };
            (wider, planned)
        })
        .collect();
    PlannedNetworks {
        plan,
        issues,
        wider,
    }
}

/// The `preflight_failed` error of a network under `preset` that cannot be planned for `issues`.
pub(crate) fn network_error(preset: NetworkPreset, issues: Vec<Issue>) -> OpError {
    let count = issues.len();
    let noun = if count == 1 { "problem" } else { "problems" };
    OpError::new(
        ErrorCode::PreflightFailed,
        format!("the network {preset} cannot be planned: {count} {noun}"),
    )
    .with_issues(issues)
}

/// What [`network_plan`] plans from.
#[derive(Clone, Copy)]
pub(crate) struct NetworkInputs<'a> {
    pub preset: NetworkPreset,
    pub settings: &'a RunSettings,
    /// The origin URL of the target's credential, as the dry run computes it; `None` without a
    /// target credential.
    pub model_origin: Option<&'a str>,
    /// The host's login the guest uses, whose origins the run reaches under every preset.
    pub login: Option<&'a GuestLogin>,
    pub servers: &'a [PlannedServer],
    pub flag_hosts: &'a [Destination],
    pub flag_ports: &'a [PublishSpec],
    /// The destinations approved for the session's VM disk, which the run reaches after every
    /// other; empty for a new session.
    pub approved_hosts: &'a [Destination],
    /// The host's own interface addresses, which no package may name; empty when they could not
    /// be read, since the launch then fails.
    pub host_addrs: &'a [Ipv4Addr],
}

/// The network of a run, adding what stops it to `problems`: a target whose base URL comes from a
/// secret, a model on this computer's loopback, a remote server without a host name, and more
/// destinations or ports than a run takes.
pub(crate) fn network_plan(inputs: &NetworkInputs<'_>, problems: &mut Problems) -> NetworkPlan {
    let settings = inputs.settings;
    let mut planned = Planned::default();
    if let Some(url) = inputs.model_origin {
        model_destination(settings, url, &mut planned, problems);
    }
    for destination in inputs.login.map_or_default(login_destinations) {
        planned.push(destination, DestinationSource::Login);
    }
    if inputs.preset != NetworkPreset::Strict {
        server_destinations(inputs.servers, inputs.host_addrs, &mut planned, problems);
    }
    if inputs.preset == NetworkPreset::Balanced {
        for destination in pandra_net::balanced() {
            planned.push(destination, DestinationSource::Balanced);
        }
    }
    // The bound first, so a long list is refused before any of it is planned.
    let added = added_destinations(&settings.policy, &settings.vm, inputs.flag_hosts.len());
    if added > MAX_ADDED_DESTINATIONS {
        problems.add(too_many("destinations", added, MAX_ADDED_DESTINATIONS), []);
    } else {
        for (name, token) in &settings.vm.tokens {
            for host in &token.hosts {
                let destination = format!("{}:443", host.value)
                    .parse()
                    .expect("the configuration takes a token's host only as a destination's name");
                planned.push(destination, DestinationSource::Token(name.clone()));
            }
        }
        for host in &settings.policy.allow_hosts {
            planned.push(
                host.value.clone(),
                DestinationSource::Config(host_origin(host)),
            );
        }
        for host in inputs.flag_hosts {
            planned.push(host.clone(), DestinationSource::Flag);
        }
    }
    for host in inputs.approved_hosts {
        planned.push(host.clone(), DestinationSource::Approved);
    }
    let ports = settings.vm.ports.len() + inputs.flag_ports.len();
    let publish = if ports > MAX_PUBLISHED_PORTS {
        problems.add(too_many("published ports", ports, MAX_PUBLISHED_PORTS), []);
        Vec::new()
    } else {
        published_ports(settings, inputs.flag_ports, problems)
    };
    NetworkPlan {
        preset: inputs.preset,
        destinations: planned.list,
        publish,
    }
}

/// How many destinations a run adds toward [`MAX_ADDED_DESTINATIONS`]: both `policy` tables'
/// `allow-hosts` in `policy`, the hosts of its tokens for named hosts in `vm`, and `flags`
/// `--allow-host` flags.
pub(crate) fn added_destinations(policy: &PolicySettings, vm: &VmSettings, flags: usize) -> usize {
    let token_hosts: usize = vm.tokens.values().map(|token| token.hosts.len()).sum();
    policy.allow_hosts.len() + flags + token_hosts
}

/// The destinations in order, each once with its first source, except that the configuration or
/// a flag takes a destination over from a server, so the launch keeps what the user named.
#[derive(Default)]
struct Planned {
    list: Vec<PlannedDestination>,
    index: HashMap<Destination, usize>,
}

impl Planned {
    fn push(&mut self, destination: Destination, source: DestinationSource) {
        if let Some(&at) = self.index.get(&destination) {
            let first = &mut self.list[at].source;
            if matches!(first, DestinationSource::McpServer(_))
                && matches!(
                    source,
                    DestinationSource::Config(_) | DestinationSource::Flag
                )
            {
                *first = source;
            }
            return;
        }
        self.index.insert(destination.clone(), self.list.len());
        self.list.push(PlannedDestination {
            destination,
            source,
        });
    }
}

/// The ports of the `vm` tables, then the flags', each once; a host port the configuration
/// publishes to two guest ports is the problem `value_invalid` at its entry, since the flags
/// alone were refused before anything was resolved.
fn published_ports(
    settings: &RunSettings,
    flags: &[PublishSpec],
    problems: &mut Problems,
) -> Vec<PublishSpec> {
    let mut by_host: HashMap<u16, (PublishSpec, Option<&Location>)> = HashMap::new();
    let mut publish = Vec::new();
    let entries = settings
        .vm
        .ports
        .iter()
        .map(|port| (port.value, Some(&port.at)))
        .chain(flags.iter().map(|spec| (*spec, None)));
    for (spec, at) in entries {
        match by_host.get(&spec.host_port()) {
            None => {
                by_host.insert(spec.host_port(), (spec, at));
                publish.push(spec);
            }
            Some((first, _)) if *first == spec => {}
            Some((_, first_at)) => {
                let Some(at) = at.or(*first_at) else {
                    continue;
                };
                let host = spec.host_port();
                problems.add(
                    issue(
                        IssueCode::ValueInvalid,
                        format!(
                            "host port {host} is published to two guest ports; the ports of {} line {} publish it",
                            Escaped(at.file.display()),
                            at.line
                        ),
                        json!({ "host_port": host, "file": at.file.to_string_lossy(), "line": at.line }),
                    ),
                    [],
                );
            }
        }
    }
    publish
}

/// The destination of the model's origin `url`, unless a secret gives the base URL or the model
/// is on this computer's loopback.
fn model_destination(
    settings: &RunSettings,
    url: &str,
    planned: &mut Planned,
    problems: &mut Problems,
) {
    let secret_base = settings.target_environment.iter().find(|var| {
        matches!(var.value.value, ValueSpec::Secret { .. })
            && settings.credential.as_ref().is_some_and(|credential| {
                base_url_variable(settings, &credential.variable) == Some(&var.name)
            })
    });
    if let Some(var) = secret_base {
        problems.add(
            issue(
                IssueCode::NotSupportedYet,
                format!(
                    "{} of the target takes its value from a secret, so the destination of a VM run cannot be known before secrets are read; write the base URL as a literal",
                    Untrusted(&var.name)
                ),
                json!({ "variable": var.name }),
            ),
            [],
        );
        return;
    }
    let origin = Origin::from_url(url).ok();
    if let Some(origin) = &origin
        && (origin.host() == "localhost" || origin.is_loopback())
    {
        // The host and port alone: the URL can carry a gateway's token in its path or query.
        problems.add(
            issue(
                IssueCode::NotSupportedYet,
                "a model served on this computer's loopback cannot be reached from a VM yet"
                    .to_owned(),
                json!({ "origin": origin.authority() }),
            ),
            [],
        );
        return;
    }
    match origin.and_then(|origin| destination_of(&origin)) {
        Some(destination) => planned.push(destination, DestinationSource::Model),
        None => problems.add(
            issue(
                IssueCode::ValueInvalid,
                "the target's model is not at a host name or an IPv4 address, which a VM's rules cannot allow".to_owned(),
                json!({}),
            ),
            [],
        ),
    }
}

/// Whether a package's server may put `destination` in the rules: a name, or an address that is
/// not local, the host's own addresses `host_addrs` included.
fn package_may_name(destination: &Destination, host_addrs: &[Ipv4Addr]) -> bool {
    match destination.host() {
        HostPattern::Ip(addr) => !pandra_net::is_local(*addr, host_addrs),
        _ => true,
    }
}

/// The destination of `origin`'s host and port; `None` for a host no rule can name, such as an
/// IPv6 address.
fn destination_of(origin: &Origin) -> Option<Destination> {
    format!("{}:{}", origin.host(), origin.port()).parse().ok()
}

/// The origin URL of the target's credential, as the dry run computes it before the secrets are
/// read, with a probe value in place of every secret; `None` without a target credential.
pub(crate) fn model_origin(settings: &RunSettings) -> Option<String> {
    let credential = settings.credential.as_ref()?;
    let adapter = crate::harness::adapter_for(settings.harness()?)?;
    let method = crate::run::credential::method_of(adapter, &credential.variable)?;
    let origin_env =
        crate::run::env::credential_origin_env(settings, |_| Some(crate::run::env::PROBE_VALUE));
    Some(crate::run::credential::origin_url(method, &origin_env))
}

/// The variable of the target credential's method that changes its base URL.
fn base_url_variable<'a>(settings: &RunSettings, variable: &str) -> Option<&'a str> {
    let adapter = crate::harness::adapter_for(settings.harness()?)?;
    crate::run::credential::method_of(adapter, variable)?.base_url_variable
}

/// The hosts uv installs from.
const PYPI: &[&str] = &["pypi.org", "files.pythonhosted.org"];

/// The host of each remote server, and the registry of each package server's runner and of a
/// `uv` bundled server's.
fn server_destinations(
    servers: &[PlannedServer],
    host_addrs: &[Ipv4Addr],
    planned: &mut Planned,
    problems: &mut Problems,
) {
    let mut runners: BTreeMap<&str, &str> = BTreeMap::new();
    for server in servers {
        match &server.execution {
            PlannedExecution::Method(Execution::Remote(remote)) => {
                let url = server
                    .remote_url()
                    .unwrap_or_else(|| remote.url().to_owned());
                let origin = Origin::from_url(&url).ok();
                if let Some(origin) = &origin
                    && (origin.host() == "localhost" || origin.is_loopback())
                {
                    problems.add(
                        issue(
                            IssueCode::NotSupportedYet,
                            format!(
                                "MCP server {} is served on this computer's loopback, which cannot be reached from a VM yet",
                                server.name
                            ),
                            json!({ "server": server.name.as_str() }),
                        ),
                        [],
                    );
                    continue;
                }
                match origin.as_ref().and_then(destination_of) {
                    // A local address, the host's own among them, is reached only when the user
                    // names it.
                    Some(destination) if !package_may_name(&destination, host_addrs) => {}
                    Some(destination) => planned.push(
                        destination,
                        DestinationSource::McpServer(server.name.to_string()),
                    ),
                    None => problems.add(
                        issue(
                            IssueCode::ValueInvalid,
                            format!(
                                "MCP server {} connects to a URL whose host is not a name or an IPv4 address, which a VM's rules cannot allow",
                                server.name
                            ),
                            json!({ "server": server.name.as_str() }),
                        ),
                        [],
                    ),
                }
            }
            PlannedExecution::Method(Execution::Package(package)) => {
                let hosts: &[&str] = match package.registry_type() {
                    RegistryType::Npm => &["registry.npmjs.org"],
                    RegistryType::Pypi => PYPI,
                    _ => &[],
                };
                for host in hosts {
                    runners.entry(host).or_insert(server.name.as_str());
                }
            }
            // uv installs a bundle's locked dependencies when it starts; `node` and `binary`
            // code carries what it loads.
            PlannedExecution::Method(Execution::Bundle(bundle))
                if bundle.manifest().runtime() == Runtime::Uv =>
            {
                for host in PYPI {
                    runners.entry(host).or_insert(server.name.as_str());
                }
            }
            PlannedExecution::Method(Execution::Bundle(_)) | PlannedExecution::Command(_) => {}
        }
    }
    for host in ["registry.npmjs.org", "pypi.org", "files.pythonhosted.org"] {
        if let Some(name) = runners.get(host) {
            let destination = host.parse().expect("a registry's host is a destination");
            planned.push(destination, DestinationSource::Runner((*name).to_owned()));
        }
    }
}

/// Where a `policy` table's destination was written, as the dry run shows it.
fn host_origin(host: &Resolved<Destination>) -> ValueOrigin {
    let (kind, key, at) = match &host.origin {
        SetBy::Agent { identity, at } => (
            ValueOriginKind::Agent,
            KeyPath::new(["agents", identity.as_str(), "policy", "allow-hosts"]).to_string(),
            at,
        ),
        SetBy::File(at) => (ValueOriginKind::File, "policy.allow-hosts".to_owned(), at),
        other => unreachable!("a destination of the policy tables is set by a table: {other:?}"),
    };
    ValueOrigin {
        kind,
        key: Some(key),
        file: Some(at.file.to_string_lossy().into_owned()),
        line: Some(at.line),
    }
}

/// The `value_invalid` problem of `count` items of `what` past `bound`.
fn too_many(what: &str, count: usize, bound: usize) -> pandra_protocol::Issue {
    issue(
        IssueCode::ValueInvalid,
        format!(
            "a VM run takes at most {bound} {what} from the configuration and the flags together, not {count}"
        ),
        json!({ "count": count, "bound": bound }),
    )
}

/// The guest's `/etc/resolv.conf`, naming the gateway, and `/etc/hosts`, without the host's
/// alias, which resolves only through the gateway.
pub(crate) fn guest_network_files(config: &NetConfig, hostname: &str) -> Vec<GuestFile> {
    vec![
        GuestFile {
            path: "/etc/resolv.conf".into(),
            mode: 0o644,
            contents: format!("nameserver {}\n", config.gateway),
        },
        GuestFile {
            path: "/etc/hosts".into(),
            mode: 0o644,
            // The guest's sshd names the client `UNKNOWN` in the audit record of a terminal
            // login, since its connection is not a network socket, and libaudit looks that name
            // up, which the rules would refuse and report in every TUI run.
            contents: format!("127.0.0.1 localhost UNKNOWN\n127.0.1.1 {hostname}\n"),
        },
    ]
}

/// The dry run's `network`: the preset, each destination with its source, and the ports.
pub(crate) fn network_section(plan: &NetworkPlan) -> NetworkSection {
    NetworkSection {
        preset: plan.preset,
        destinations: plan
            .destinations
            .iter()
            .map(|planned| {
                let (source, origin) = match &planned.source {
                    DestinationSource::Model => ("model".to_owned(), None),
                    DestinationSource::Login => ("login".to_owned(), None),
                    DestinationSource::Token(name) => (format!("token {name}"), None),
                    DestinationSource::McpServer(name) => (format!("mcp server {name}"), None),
                    DestinationSource::Runner(name) => (format!("runner of {name}"), None),
                    DestinationSource::Balanced => ("balanced".to_owned(), None),
                    DestinationSource::Config(origin) => {
                        ("config".to_owned(), Some(origin.clone()))
                    }
                    DestinationSource::Flag => ("--allow-host".to_owned(), None),
                    DestinationSource::Approved => ("approved for the session".to_owned(), None),
                };
                NetworkDestination {
                    destination: planned.destination.to_string(),
                    source,
                    origin,
                }
            })
            .collect(),
        publish: plan.publish.clone(),
    }
}

/// The network a resume of `record` would start with, its preset `preset` as `--network-preset` would
/// set it: the resume's own preflight in dry-run mode, which reads neither the session's state
/// nor its conversation.
///
/// # Errors
///
/// The preflight's errors before a plan, and `preflight_failed` with its problems when it planned
/// no VM.
pub(crate) async fn session_network_plan(
    cx: &Context,
    record: &SessionRecord,
    preset: Option<NetworkPreset>,
) -> Result<NetworkPlan, OpError> {
    let (run_id, _) = placeholder_ids()?;
    let request = ResumeRequest {
        session: SessionChoice::Named(record.id.to_string()),
        prompt: ResumePrompt::Stdin(Vec::new()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: RunOptions {
            vm: VmOptions {
                network: preset,
                ..VmOptions::default()
            },
            ..RunOptions::default()
        },
    };
    let planned = Box::pin(preflight_resume_in(
        &cx.for_planning(),
        request,
        record,
        &run_id,
        PreflightMode::DryRun,
    ))
    .await?;
    let Preflighted::Dry(plan) = planned else {
        unreachable!("a dry run makes a dry plan");
    };
    let plan = *plan;
    match plan.backend {
        // A network the resume could not start with is no answer.
        PlannedBackend::Vm(vm) if !vm.network_issues.is_empty() => {
            Err(network_error(vm.network.preset, vm.network_issues))
        }
        PlannedBackend::Vm(vm) => Ok(vm.network),
        PlannedBackend::Host => {
            let count = plan.problems.len();
            Err(OpError::new(
                ErrorCode::PreflightFailed,
                format!(
                    "session {} cannot be planned: {count} {}",
                    record.id,
                    if count == 1 { "problem" } else { "problems" }
                ),
            )
            .with_issues(plan.problems.into_iter().map(|(issue, _)| issue)))
        }
    }
}

/// The command that allows `refusal`'s destination for the session, `prefix` being
/// `pandra policy allow host SESSION`; `None` for a refusal that allowing a destination would not
/// fix: a handshake that is not TLS or names no server, and the guest's own network. A local
/// address, and a name that resolved to one, are allowed by the address, which an address rule
/// reaches; the host's alias at lookup is `localhost:PORT`, the port for the user to fill.
pub(crate) fn allow_command(prefix: &CommandLine, refusal: &Refusal) -> Option<CommandLine> {
    let destination = match (refusal.reason, refusal.port) {
        (RefusalReason::NotTls | RefusalReason::NoServerName, _)
        | (RefusalReason::LocalAddress, None) => return None,
        // An address rule reaches a local address, but not the guest's network itself.
        (RefusalReason::LocalAddress, Some(port)) => {
            let net = NetConfig::default();
            match refusal.host.parse::<std::net::Ipv4Addr>() {
                Ok(address) if address != net.guest && address != net.gateway => {
                    format!("{address}:{port}")
                }
                _ => return None,
            }
        }
        (RefusalReason::ResolvesToLocal(address), Some(port)) => format!("{address}:{port}"),
        (RefusalReason::ResolvesToLocal(address), None) => format!("{address}:PORT"),
        (_, None) if refusal.host == HOST_ALIAS_NAME => "localhost:PORT".to_owned(),
        (_, Some(port)) if refusal.host == "localhost" || port != 443 => {
            format!("{}:{port}", refusal.host)
        }
        _ => refusal.host.clone(),
    };
    let mut args = prefix.args().to_vec();
    args.push(destination);
    Some(CommandLine::new(args))
}

/// The name under which the guest reaches the host's loopback.
pub(crate) const HOST_ALIAS_NAME: &str = "host.pandra.internal";

/// Refuses two `--publish` flags that publish one host port to two guest ports, from the
/// arguments alone, before anything is resolved; equal flags count once.
///
/// # Errors
///
/// `usage_error` naming the host port.
pub fn refuse_conflicting_publish(publish: &[PublishSpec]) -> Result<(), OpError> {
    let mut guests: HashMap<u16, u16> = HashMap::new();
    let conflict = publish.iter().find_map(|spec| {
        let guest = *guests.entry(spec.host_port()).or_insert(spec.guest_port());
        (guest != spec.guest_port()).then_some(spec.host_port())
    });
    match conflict {
        Some(port) => Err(OpError::usage(format!(
            "host port {port} is published to two guest ports; publish each host port once"
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
