//! The secret proxy in a run: started before the harness when the run has values to substitute,
//! stopped when the run lets go of it, and its connection failures reported as warnings.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::Arc;

use pandra_fs::{EnvVars, NetworkMode};
use pandra_harness::{FileRole, LaunchArg, LaunchFile, McpLaunchServer, RoleRef};
use pandra_http::NetPolicy;
use pandra_package::Untrusted;
use pandra_protocol::{
    CommandLine, ErrorCode, InteractionMode, Issue, IssueCode, RuntimeMcpServer, SecretName,
};
use pandra_proxy::{BUNDLE_FILE, Origin, ProxyPlan, ProxyValue, RunningProxy};
use pandra_state::{HomeItem, SessionRecord};
use serde_json::json;

use pandra_secrets::{
    SecretError, SecretValue, StoreKind, StoreState, Unreadable, ValueSource, secret_override,
    store_credential_vars,
};

use super::mcp;
use super::plan::RunPlan;
use super::prepare::PreparedRun;
use super::vm::egress::RunEgress;
use super::vm::host::vm_host_parts;
use super::vm::login::{
    GuestCredentials, LoginKeeper, login_env, login_home, prepare_login, resume_step, sign_in_again,
};
use super::vm::publish::{BoundPort, bind_published};
use super::vm::start::VmHostParts;
use super::vm::tokens::{bind_tokens, token_env};
use crate::config::secret::secrets_for;
use crate::remedy::{config_command, config_command_elsewhere};
use crate::session::ancestry::is_nested;
use crate::{Context, OpError, Remediation};

mod credential;
mod warnings;

pub(crate) use warnings::ProxyWarnings;

/// The files and variables a run adds to the harness's launch after the adapter built it.
///
/// No `Debug`: the variables hold the proxy's token, and later a credential.
#[derive(Default)]
pub(crate) struct LaunchAdditions {
    pub(crate) files: Vec<LaunchFile>,
    pub(crate) env: Vec<(OsString, LaunchArg)>,
    /// The target credential's variable and text, set last under the name the launch reads it
    /// by.
    pub(crate) credential: Option<(&'static str, LaunchArg)>,
    /// A VM run's proxy, egress, and published listeners, which the launch hands its VM.
    pub(crate) vm: Option<VmHostParts>,
    /// Files of the session's harness home the run writes, such as a guest login's file that
    /// holds its placeholder.
    pub(crate) home: Vec<HomeItem>,
    /// Whether the run bound the host's login for its guest.
    pub(crate) guest_login: bool,
}

/// Starts the proxy when the plan has bindings; a run with nothing to replace starts none.
///
/// The upstream policy is online even in an offline invocation: offline mode limits Pandra's own
/// downloads, not the harness's requests.
/// `merged` is the snapshot with the configured layers over it, the environment the harness
/// itself sees, so the proxy reaches the network as the harness would.
/// `servers` names the MCP server behind each origin that receives a secret, for the warnings.
async fn start_proxy(
    cx: &Context,
    plan: ProxyPlan,
    merged: &EnvVars,
    servers: Vec<(Origin, String)>,
) -> Result<Option<RunningProxy>, OpError> {
    if plan.is_empty() {
        return Ok(None);
    }
    let policy = NetPolicy::from_env(merged, NetworkMode::Online)?;
    let events = Arc::new(ProxyWarnings::new(cx.shared_events(), servers));
    let proxy = RunningProxy::start(plan, &policy, merged, events).await?;
    Ok(Some(proxy))
}

/// The proxy's bundle as a launch file in the run's private directory, and its variables, the
/// bundle's path named by its role.
fn proxy_additions(proxy: &RunningProxy) -> LaunchAdditions {
    let files = proxy
        .launch_files()
        .into_iter()
        .map(|file| LaunchFile {
            path: file.path.to_owned(),
            contents: file.contents,
            mode: file.mode,
        })
        .collect();
    let env = proxy
        .launch_env()
        .into_iter()
        .map(|var| {
            let value = match var.value {
                ProxyValue::Text(text) => LaunchArg::Text(text.into()),
                ProxyValue::BundlePath => LaunchArg::Path(RoleRef {
                    role: FileRole::Run,
                    path: BUNDLE_FILE.to_owned(),
                }),
            };
            (OsString::from(var.name), value)
        })
        .collect();
    LaunchAdditions {
        files,
        env,
        ..LaunchAdditions::default()
    }
}

/// A target credential as the launch places it: the variable and the text it holds, a
/// placeholder or, with `secret-proxy = false`, the real value. Adapters never see it, but for
/// [`Adapter::credential_approval`](pandra_harness::Adapter::credential_approval), which reads the
/// harness's final environment.
struct LaunchCredential {
    pub(crate) variable: &'static str,
    pub(crate) text: SecretValue,
}

/// The proxy's files and variables, or none, and the credential's variable last, so that it
/// replaces whatever the adapter or the snapshot set under that name.
fn launch_additions_for(
    proxy: Option<&RunningProxy>,
    credential: Option<&LaunchCredential>,
) -> LaunchAdditions {
    let mut additions = proxy.map_or_default(proxy_additions);
    additions.credential = credential.map(|credential| {
        (
            credential.variable,
            LaunchArg::Text(credential.text.expose().into()),
        )
    });
    additions
}

/// What a run reads and binds before it begins, so that a secret it cannot read leaves no
/// session behind: the configured variables with their values, the environment the harness
/// sees, the proxy's bindings, and the credential's variable.
///
/// No `Debug`: the variables and the credential hold secret values.
pub(crate) struct RunSecrets {
    /// Every secret the run read, by name, which the MCP servers' values are taken from.
    pub(crate) values: BTreeMap<SecretName, SecretValue>,
    pub(crate) configured: Vec<(OsString, OsString)>,
    pub(crate) merged: EnvVars,
    pub(crate) proxy_plan: ProxyPlan,
    credential: Option<LaunchCredential>,
    /// A VM run's published listeners, bound before anything else.
    published: Vec<BoundPort>,
    /// What a VM run binds for its guest: the host's login.
    guest: GuestCredentials,
}

/// What a launch takes from the run's secrets once its MCP servers and its proxy are set up.
///
/// No `Debug`: the variables hold secret values and the proxy's token.
pub(crate) struct LaunchSecrets {
    /// The configured variables with their values.
    pub(crate) configured: Vec<(OsString, OsString)>,
    /// The MCP servers, and the files and variables the launch adds for them, the proxy, and the
    /// credential.
    pub(crate) additions: (Vec<McpLaunchServer>, LaunchAdditions),
    /// Lives until the harness exits; dropping it stops the proxy.
    pub(crate) proxy: Option<RunningProxy>,
    /// What of a VM run lives until the run's end.
    pub(crate) held: HeldLaunch,
}

/// What a VM run's launch sets up that the run holds until its end; empty for a host run.
#[derive(Default)]
pub(crate) struct HeldLaunch {
    /// The egress, whose record of refusals the run reports.
    pub(crate) egress: Option<Arc<RunEgress>>,
    /// The keeper of the host's login, whose expiry stops the run.
    pub(crate) keeper: Option<LoginKeeper>,
}

impl RunSecrets {
    /// Binds the MCP servers of `prepared`'s plan, and the client's servers `client`, for a
    /// harness working in `workspace`, with each bundled server in `prepared`'s generation,
    /// touching nothing: a server that cannot start is refused before the run begins. The
    /// secrets' values are dropped once the servers took theirs.
    ///
    /// # Errors
    ///
    /// The errors of [`mcp::launch_servers`].
    pub(crate) fn bind(
        self,
        cx: &Context,
        prepared: &PreparedRun<'_>,
        workspace: &str,
        client: Vec<mcp::ClientServer>,
    ) -> Result<BoundServers, OpError> {
        let plan = prepared.plan;
        let Self {
            values,
            configured,
            merged,
            mut proxy_plan,
            credential,
            published,
            guest,
        } = self;
        let proxy_on = config_command(
            cx,
            [
                "set".to_owned(),
                format!("harnesses.{}.secret-proxy", plan.mcp.harness),
                "true".to_owned(),
            ],
        );
        let servers = mcp::launch_servers(
            &plan.mcp,
            &values,
            workspace,
            &prepared.assets.generation.dir,
            plan.settings.secret_proxy.value.then_some(&mut proxy_plan),
            &proxy_on,
            client,
        )?;
        Ok(BoundServers {
            servers,
            configured,
            merged,
            proxy_plan,
            credential,
            published,
            guest,
        })
    }

    /// [`bind`](Self::bind)s the MCP servers of `prepared`'s plan for the harness of `session`,
    /// then [`start`](BoundServers::start)s the proxy.
    ///
    /// # Errors
    ///
    /// The errors of binding the servers and of starting the proxy.
    pub(crate) async fn launch(
        self,
        cx: &Context,
        prepared: &PreparedRun<'_>,
        session: &SessionRecord,
    ) -> Result<LaunchSecrets, OpError> {
        self.bind(cx, prepared, &session.workspace.path, Vec::new())?
            .start(cx, prepared.plan, session)
            .await
    }
}

/// The run's secrets once its MCP servers are bound, before the proxy starts.
///
/// No `Debug`: the variables hold secret values.
pub(crate) struct BoundServers {
    servers: mcp::LaunchedServers,
    configured: Vec<(OsString, OsString)>,
    merged: EnvVars,
    proxy_plan: ProxyPlan,
    credential: Option<LaunchCredential>,
    published: Vec<BoundPort>,
    guest: GuestCredentials,
}

impl BoundServers {
    /// The warnings about the client's servers left out.
    pub(crate) fn warnings(&self) -> &[Issue] {
        &self.servers.warnings
    }

    /// What the run records of the client's servers it kept.
    pub(crate) fn recorded(&self) -> &[RuntimeMcpServer] {
        &self.servers.recorded
    }

    /// Starts the proxy, which reports through `cx`, and gathers what the launch adds.
    ///
    /// # Errors
    ///
    /// The errors of starting the proxy.
    pub(crate) async fn start(
        self,
        cx: &Context,
        plan: &RunPlan,
        session: &SessionRecord,
    ) -> Result<LaunchSecrets, OpError> {
        let Self {
            servers,
            configured,
            merged,
            proxy_plan,
            credential,
            published,
            guest,
        } = self;
        let proxied = mcp::proxied_servers(&servers.servers, &plan.mcp.agent);
        // A VM run's proxy serves the streams its stack hands it, with every binding in place
        // before the VM starts; a host run's listens on the host.
        let (proxy, vm) = match plan.backend.vm() {
            Some(vm_plan) => {
                let warnings = Arc::new(ProxyWarnings::new(cx.shared_events(), proxied));
                let parts = vm_host_parts(
                    cx,
                    (proxy_plan, &merged),
                    Arc::clone(&warnings),
                    (published, session),
                )?;
                (None, Some((parts, warnings, vm_plan)))
            }
            None => (start_proxy(cx, proxy_plan, &merged, proxied).await?, None),
        };
        let mut additions = launch_additions_for(proxy.as_ref(), credential.as_ref());
        additions.files.extend(servers.additions.files);
        additions.env.extend(servers.additions.env);
        let mut egress = None;
        let mut keeper = None;
        if let Some(((mut parts, env), warnings, vm_plan)) = vm {
            additions.env.extend(env);
            additions.env.extend(token_env(&guest.tokens));
            parts.tokens = guest.tokens;
            if let Some(login) = guest.login {
                additions.env.extend(login_env(&login));
                additions.guest_login = true;
                additions.home.extend(login_home(&login));
                let resume =
                    (plan.interaction != InteractionMode::Acp).then(|| resume_step(cx, session));
                let steps = plan.login_steps.steps(
                    &sign_in_again(plan.harness.adapter),
                    resume,
                    &plan.pinned.after_start(),
                );
                let kept = LoginKeeper::start(
                    cx,
                    plan.harness.adapter,
                    login,
                    &vm_plan.host_program,
                    &parts.proxy,
                    steps,
                );
                // Before the guest exists, so no rejection goes unheard.
                warnings.keep(kept.handle());
                keeper = Some(kept);
            }
            egress = Some(Arc::clone(&parts.egress));
            additions.vm = Some(parts);
        }
        Ok(LaunchSecrets {
            configured,
            additions: (servers.servers, additions),
            proxy,
            held: HeldLaunch { egress, keeper },
        })
    }
}

/// Reads the secrets, then builds the environment the harness sees, then binds the credential to
/// its origin (a target's variable may name a secret): a target's credential to the one the
/// target gives, a key the harness keeps to the one the target or the inherited environment
/// gives; then a VM run's host login and tokens for named hosts.
///
/// # Errors
///
/// The errors of [`read_run_secrets`], [`bind_credential`], [`prepare_login`], and
/// [`bind_tokens`].
pub(crate) async fn prepare_secrets(cx: &Context, plan: &RunPlan) -> Result<RunSecrets, OpError> {
    // A port in use fails the run before a secret is read and before it begins.
    let published = match plan.backend.vm() {
        Some(vm) => bind_published(plan, &vm.network)?,
        None => Vec::new(),
    };
    let values = read_run_secrets(cx, plan).await?;
    let configured = super::env::configured_resolved(&plan.settings, &values);
    let merged = super::env::merged_snapshot(cx.env_vars(), &configured);
    let secret = |name: &SecretName| values.get(name).map(SecretValue::expose);
    let origin_env = if plan.settings.credential.is_some() {
        super::env::credential_origin_env(&plan.settings, secret)
    } else {
        super::env::kept_key_origin_env(cx.env_vars(), &plan.settings, secret)
    };
    let credential = credential::run_credential(cx, plan, &values, &merged)?;
    let (mut proxy_plan, credential) =
        credential::bind_credential(cx, plan, credential, &origin_env)?;
    // Boxed: a keychain read or a command's capture would make every entry point's future large.
    let mut guest = Box::pin(prepare_login(cx, plan, &mut proxy_plan)).await?;
    // Tokens go only into a VM, whatever `secret-proxy` says.
    if plan.backend.vm().is_some() {
        guest.tokens = bind_tokens(&mut proxy_plan, &plan.settings.vm.tokens, &values)?;
    }
    Ok(RunSecrets {
        values,
        configured,
        merged,
        proxy_plan,
        credential,
        published,
        guest,
    })
}

/// Reads every secret the run needs, its MCP servers' included: a `PANDRA_SECRET_<NAME>` override
/// first, then the stores, all at once, with the environment Pandra started with (a `command`
/// source never sees the layers). Every failure is reported in one error, with one issue per
/// secret.
///
/// # Errors
///
/// `secret_missing` when every failure is a missing value, else the first failure's code.
async fn read_run_secrets(
    cx: &Context,
    plan: &RunPlan,
) -> Result<BTreeMap<SecretName, SecretValue>, OpError> {
    let mut needed = plan.settings.secrets_needed.clone();
    needed.extend(plan.mcp.secret_names());
    needed.sort();
    needed.dedup();
    // The values given at the prompt were read when they were given.
    let mut values = plan.mcp.provided.take();
    needed.retain(|name| !values.contains_key(name));
    if needed.is_empty() {
        return Ok(values);
    }
    let config = plan.config.as_ref();
    let mut failures: Vec<(&SecretName, &ValueSource, SecretError)> = Vec::new();
    let mut pending: Vec<(&SecretName, &ValueSource)> = Vec::new();
    for name in &needed {
        let secret = config
            .and_then(|config| config.secret(name))
            .expect("validation refuses a reference to an undefined secret");
        let source = &secret.value.source;
        match secret_override(name, cx.env_vars()) {
            Ok(Some(value)) => {
                values.insert(name.clone(), value);
            }
            Ok(None) => pending.push((name, source)),
            Err(error) => failures.push((name, source, error)),
        }
    }
    if !pending.is_empty() {
        let secrets = secrets_for(cx, config)?;
        let sources: Vec<&ValueSource> = pending.iter().map(|(_, source)| *source).collect();
        let results = secrets.resolve_all(&sources).await;
        for ((name, source), result) in pending.into_iter().zip(results) {
            match result {
                Ok(value) => {
                    values.insert(name.clone(), value);
                }
                Err(error) => failures.push((name, source, error)),
            }
        }
    }
    if failures.is_empty() {
        return Ok(values);
    }
    Err(secret_failures(cx, plan, &failures))
}

/// One error for every secret that could not be read.
fn secret_failures(
    cx: &Context,
    plan: &RunPlan,
    failures: &[(&SecretName, &ValueSource, SecretError)],
) -> OpError {
    let nested = is_nested(cx);
    let all_missing = failures
        .iter()
        .all(|(_, _, error)| matches!(error, SecretError::Missing { .. }));
    let code = if all_missing {
        ErrorCode::SecretMissing
    } else {
        secret_error_code(&failures[0].2)
    };
    let mut issues = Vec::new();
    let mut steps = Vec::new();
    let mut any_nested = false;
    for (name, source, error) in failures {
        let (mut issue, issue_steps) = secret_error(name, source, error);
        if nested && let Some(message) = removed_source(plan, cx.env_vars(), name, source, error) {
            issue.message = message;
            if let Some(details) = issue.details.as_mut() {
                details["nested"] = json!(true);
            }
            steps.extend(nested_steps(cx, name));
            any_nested = true;
        } else {
            steps.extend(issue_steps);
        }
        issues.push(issue);
    }
    let message = match issues.as_slice() {
        [issue] => issue.message.clone(),
        _ => format!("{} secrets could not be read", issues.len()),
    };
    let mut error = OpError::new(code, message).with_issues(issues);
    if any_nested {
        error = error.with_details(json!({ "nested": true }));
    }
    error.with_remediations(steps)
}

/// What a nested run whose secret Pandra removed can do instead.
const REMEDY: &str = "give it a keychain or file source, or run it outside the agent";

/// Why a nested run cannot read `secret`, when the reason is a source its parent run removed: the
/// variable of an `env` source, the credentials of a 1Password or Bitwarden store, or the
/// `PANDRA_SECRET_<NAME>` override that could have given a missing value. `None` otherwise.
fn removed_source(
    plan: &RunPlan,
    env: &EnvVars,
    secret: &SecretName,
    source: &ValueSource,
    error: &SecretError,
) -> Option<String> {
    let name = secret.as_str();
    match (source, error) {
        (ValueSource::Env { var }, _) if removed_from_children(plan, var) => Some(format!(
            "secret \"{name}\" comes from {}, which a nested run does not receive; {REMEDY}",
            Untrusted(var)
        )),
        (
            _,
            SecretError::StoreUnavailable {
                state: StoreState::NeedsSignIn | StoreState::Locked,
                ..
            },
        ) if removed_store_credentials(env, source.kind()) => Some(format!(
            "secret \"{name}\" comes from {}, whose sign-in a nested run does not receive; \
             {REMEDY}",
            store_word(source.kind())
        )),
        (_, SecretError::Missing { .. }) => Some(format!(
            "secret \"{name}\" ({} {}) has no value, and {}, which would override it, does not \
             reach a nested run; {REMEDY}",
            store_word(source.kind()),
            Untrusted(source.reference()),
            secret.env_var()
        )),
        _ => None,
    }
}

/// The steps that give secret `name` a source a nested run reads itself, for the user to run
/// outside the agent, on the configuration file the run read.
///
/// A file source is another way to the same fix, which the issue's message names ([`REMEDY`]):
/// a step after the keychain would replace the source the keychain step set.
fn nested_steps(cx: &Context, name: &SecretName) -> Vec<Remediation> {
    vec![Remediation {
        command: config_command_elsewhere(cx, ["secret", "set", name.as_str(), "--keychain"]),
        needs_user: true,
        description: "keep it in the keychain, which nested runs read".to_owned(),
    }]
}

/// Whether `kind` is a store whose credentials a run removes from its children, and none of them
/// reached this nested run anyway, so the store's failure comes from that removal.
fn removed_store_credentials(env: &EnvVars, kind: StoreKind) -> bool {
    let vars = store_credential_vars(kind);
    !vars.is_empty()
        && vars
            .iter()
            .all(|var| env.get(var).is_none_or(std::ffi::OsStr::is_empty))
}

/// Whether a run removes `var`, which a logical secret's `env` source reads, from its children's
/// environment: Pandra's own names, a target credential's source, and its competitors, which a
/// parent with a credential removed. Agents inherit every other such variable, under a harness
/// namespace or a store's credential alike.
fn removed_from_children(plan: &RunPlan, var: &str) -> bool {
    pandra_config::pandra_reserved_env(var).is_some()
        || plan.env_remove.iter().any(|removed| removed == var)
        || plan
            .harness
            .adapter
            .rules()
            .credential_removals
            .contains(&var)
}

/// `url` as a message or a plan shows it: without the user information of its authority
/// (`https://user:pass@host` gives `https://host`), and `None` when it does not parse as a URL,
/// since a gateway's token can be anywhere in such a value.
pub(crate) fn shown_url(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    let shown = without_userinfo(url);
    if url::Url::parse(&shown)
        .is_ok_and(|cut| cut.username().is_empty() && cut.password().is_none())
    {
        return Some(shown);
    }
    // The cut of the text missed what the parser reads as user information, such as across a
    // line break the parser drops: the parsed URL without it, in the parser's spelling.
    if !parsed.username().is_empty() {
        parsed.set_username("").ok()?;
    }
    if parsed.password().is_some() {
        parsed.set_password(None).ok()?;
    }
    Some(parsed.into())
}

/// `url` without what reads as the user information of its authority in its text.
fn without_userinfo(url: &str) -> String {
    // URL parsers also take `https:user:pw@host` and backslashes, so the authority starts after
    // the scheme's colon and any slashes, not only after `://`.
    let Some(colon) = url.find(':') else {
        return url.to_owned();
    };
    let start = url[colon + 1..]
        .find(|c| c != '/' && c != '\\')
        .map_or(url.len(), |offset| colon + 1 + offset);
    let rest = &url[start..];
    let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{}{}", &url[..start], &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// The word for a store in a message, as `config secret list` names stores to people.
pub(crate) fn store_word(kind: StoreKind) -> &'static str {
    match kind {
        StoreKind::OnePassword => "1Password",
        StoreKind::Bitwarden => "Bitwarden",
        StoreKind::Keychain => "keychain",
        StoreKind::Env => "env",
        StoreKind::File => "file",
        StoreKind::AwsSecretsManager => "AWS Secrets Manager",
        StoreKind::Command => "command",
    }
}

/// The error code of a secret that could not be read or written.
pub(crate) fn secret_error_code(error: &SecretError) -> ErrorCode {
    match error {
        SecretError::Missing { .. } => ErrorCode::SecretMissing,
        SecretError::Unreadable { .. } => ErrorCode::SecretUnreadable,
        SecretError::StoreUnavailable { .. } | SecretError::Exists { .. } => {
            ErrorCode::SecretStoreUnavailable
        }
        SecretError::InvalidReference { .. } => ErrorCode::ConfigurationInvalid,
        SecretError::Offline { .. } => ErrorCode::OfflineUnavailable,
        SecretError::Cancelled => ErrorCode::Interrupted,
    }
}

/// The issue of one secret that could not be read or written, with the steps that fix it. The
/// message names the secret, its store, and its reference; text a command or a tool printed
/// reaches it only escaped.
pub(crate) fn secret_error(
    name: &SecretName,
    source: &ValueSource,
    error: &SecretError,
) -> (Issue, Vec<Remediation>) {
    let kind = source.kind();
    let store = store_word(kind);
    let prefix = format!(
        "secret \"{}\" ({store} {})",
        name.as_str(),
        Untrusted(source.reference())
    );
    let mut details = json!({ "secret": name.as_str(), "store": kind.as_str() });
    let mut steps = Vec::new();
    let (code, message) = match error {
        SecretError::Missing { .. } => (
            IssueCode::SecretMissing,
            format!("{prefix}: no value there"),
        ),
        SecretError::Unreadable {
            problem: Unreadable::CommandFailed { exit, stderr },
            ..
        } => {
            let how = match exit {
                Some(code) => format!("failed (exit {code})"),
                None => "was killed by a signal".to_owned(),
            };
            let mut lines = vec![format!(
                "`{}` {how}, so secret \"{}\" could not be read",
                Untrusted(source.reference()),
                name.as_str()
            )];
            // Indented under the first line, as the spec shows the command's own words.
            lines.extend(
                stderr
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    // Without its own indentation, no line lines up as a step of Pandra's.
                    .map(|line| Untrusted(line.trim_start()).to_string()),
            );
            details["stderr"] = json!(stderr);
            // Indented under the message, as the command's own words, not Pandra's.
            (IssueCode::SecretUnreadable, lines.join("\n  "))
        }
        SecretError::Unreadable { problem, .. } => (
            IssueCode::SecretUnreadable,
            format!("{prefix}: {}", Untrusted(problem)),
        ),
        SecretError::StoreUnavailable { state, .. } => {
            let (message, store_steps) = store_unavailable(name, source, state, &prefix);
            steps = store_steps;
            (IssueCode::SecretStoreUnavailable, message)
        }
        SecretError::InvalidReference { reason, .. } => (
            IssueCode::ValueInvalid,
            format!("{prefix}: the reference is not valid: {reason}"),
        ),
        SecretError::Exists { .. } => (
            IssueCode::SecretStoreUnavailable,
            format!("{prefix}: a value already exists; use --replace"),
        ),
        SecretError::Offline { what, .. } => (
            IssueCode::SecretStoreUnavailable,
            format!(
                "{prefix}: offline, and {} is not downloaded yet",
                Untrusted(what)
            ),
        ),
        SecretError::Cancelled => (IssueCode::SecretUnreadable, format!("{prefix}: cancelled")),
    };
    (
        Issue {
            code,
            message,
            details: Some(details),
        },
        steps,
    )
}

/// The message of a store that cannot be used, with the steps that make it usable.
pub(crate) fn store_unavailable(
    name: &SecretName,
    source: &ValueSource,
    state: &StoreState,
    prefix: &str,
) -> (String, Vec<Remediation>) {
    let kind = source.kind();
    let store = store_word(kind);
    let step = |command: &[&str], description: &str| Remediation {
        command: CommandLine::new(command.iter().copied()),
        needs_user: true,
        description: description.to_owned(),
    };
    let (problem, steps) = match state {
        StoreState::Locked if kind == StoreKind::Bitwarden => {
            return (
                format!(
                    "Bitwarden is locked, so secret \"{}\" could not be read",
                    name.as_str()
                ),
                // `bw unlock` prints the `export BW_SESSION=...` line for the user's shell; the
                // spec's one-line form cannot pass through `CommandLine`, which quotes `$(...)`.
                vec![step(
                    &["bw", "unlock"],
                    "unlock it, then run the export line it prints",
                )],
            );
        }
        StoreState::NeedsSignIn if kind == StoreKind::OnePassword => (
            format!("{store} is not signed in"),
            vec![step(&["op", "signin"], "sign in to 1Password")],
        ),
        StoreState::NeedsSignIn if kind == StoreKind::Bitwarden => (
            format!("{store} is not signed in"),
            vec![step(&["bw", "login"], "sign in to Bitwarden")],
        ),
        StoreState::NeedsSignIn => (format!("{store} is not signed in"), Vec::new()),
        // Pandra never unlocks a keychain itself, so that it never shows a password prompt.
        StoreState::Locked if kind == StoreKind::Keychain => (
            format!("{store} is locked"),
            vec![if cfg!(target_os = "macos") {
                step(&["security", "unlock-keychain"], "unlock it")
            } else {
                step(
                    &[],
                    "Unlock the login keyring with your desktop's keyring app, such as Seahorse for GNOME Keyring, then try again",
                )
            }],
        ),
        StoreState::Locked => (format!("{store} is locked"), Vec::new()),
        StoreState::NotInstalled { program } => {
            let steps = match *program {
                // Homebrew's `1password-cli` is a cask, which Homebrew installs only on macOS; other
                // systems install the CLI as 1Password's page says.
                "op" if cfg!(target_os = "macos") => {
                    vec![step(&["brew", "install", "1password-cli"], "install it")]
                }
                "op" => vec![step(
                    &[],
                    "Install the 1Password CLI as https://developer.1password.com/docs/cli/get-started/ shows for your system",
                )],
                "bw" => vec![step(
                    &["npm", "install", "-g", "@bitwarden/cli"],
                    "install it",
                )],
                _ => Vec::new(),
            };
            (format!("{program} is not on PATH"), steps)
        }
        StoreState::NoCredentials => {
            let profile = match source {
                ValueSource::AwsSecretsManager {
                    profile: Some(profile),
                    ..
                } => profile.as_str(),
                _ => "default",
            };
            (
                "no AWS credentials were found".to_owned(),
                vec![step(
                    &["aws", "sso", "login", "--profile", profile],
                    "sign in to AWS",
                )],
            )
        }
        StoreState::Unavailable { reason } => (Untrusted(reason).to_string(), Vec::new()),
    };
    (format!("{prefix}: {problem}"), steps)
}

/// The error of one secret that could not be read or written: [`secret_error`]'s issue, as the
/// message too, with its steps.
pub(crate) fn secret_failure(
    name: &SecretName,
    source: &ValueSource,
    error: &SecretError,
) -> OpError {
    let (issue, steps) = secret_error(name, source, error);
    OpError::new(secret_error_code(error), issue.message.clone())
        .with_remediations(steps)
        .with_issue(issue)
}

#[cfg(test)]
mod tests {
    use pandra_test_support::TempDir;

    use super::*;
    use crate::testing::ContextBuilder;

    #[test]
    fn a_url_is_shown_without_user_information_or_not_at_all() {
        for (url, shown) in [
            ("http://u:p@gw.example/v1", Some("http://gw.example/v1")),
            ("https:u:p@gw.example", Some("https:gw.example")),
            ("https:\\\\u:p@gw.example", Some("https:\\\\gw.example")),
            ("http://gw.example/a@b", Some("http://gw.example/a@b")),
            ("localhost:8080", Some("localhost:8080")),
            // The URL parser drops a line break, so it reads user information the cut misses.
            (
                "https:\n//u:p@gw.example/v1?key=q",
                Some("https://gw.example/v1?key=q"),
            ),
            ("gw.example/tok", None),
        ] {
            assert_eq!(shown_url(url).as_deref(), shown, "{url:?}");
        }
    }

    #[tokio::test]
    async fn an_empty_plan_starts_no_proxy() {
        let home = TempDir::new();
        // Only HOME, which a context needs; nothing a proxy would read.
        let cx = ContextBuilder::new(home.path())
            .var("HOME", home.path())
            .build()
            .expect("a context");
        let proxy = start_proxy(&cx, ProxyPlan::new(), cx.env_vars(), Vec::new())
            .await
            .expect("no error");
        assert!(proxy.is_none(), "a proxy started for an empty plan");
    }

    /// The steps' commands: `command` on macOS, and a step that only describes what to do
    /// elsewhere.
    fn on_macos(command: &'static str) -> Vec<&'static str> {
        vec![if cfg!(target_os = "macos") {
            command
        } else {
            ""
        }]
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one row per store failure")]
    fn unusable_stores_come_with_the_steps_that_fix_them() {
        use pandra_protocol::SecretName;
        use pandra_secrets::{
            AwsSecret, SecretError, StoreKind, StoreState, Unreadable, ValueSource,
        };

        let name = SecretName::try_new("s").expect("a name");
        let op = ValueSource::OnePassword {
            reference: "op://V/I/f".into(),
            account: None,
        };
        let bw = ValueSource::Bitwarden {
            item: "I".into(),
            field: None,
        };
        let keychain = ValueSource::Keychain {
            service: "pandra".into(),
            account: "s".into(),
        };
        let aws = |profile: Option<&str>| ValueSource::AwsSecretsManager {
            secret: AwsSecret::Arn("arn:aws:secretsmanager:r:1:secret:n".into()),
            json_key: None,
            profile: profile.map(str::to_owned),
        };
        let unavailable = |kind, state| SecretError::StoreUnavailable { kind, state };
        let rows = [
            (
                "locked Bitwarden",
                bw.clone(),
                unavailable(StoreKind::Bitwarden, StoreState::Locked),
                "Bitwarden is locked, so secret \"s\" could not be read",
                vec!["bw unlock"],
            ),
            (
                "1Password signed out",
                op.clone(),
                unavailable(StoreKind::OnePassword, StoreState::NeedsSignIn),
                "secret \"s\" (1Password op://V/I/f): 1Password is not signed in",
                vec!["op signin"],
            ),
            (
                "no op",
                op,
                unavailable(
                    StoreKind::OnePassword,
                    StoreState::NotInstalled { program: "op" },
                ),
                "secret \"s\" (1Password op://V/I/f): op is not on PATH",
                // Homebrew has the CLI on macOS; elsewhere 1Password's page says how.
                on_macos("brew install 1password-cli"),
            ),
            (
                "Bitwarden signed out",
                bw.clone(),
                unavailable(StoreKind::Bitwarden, StoreState::NeedsSignIn),
                "secret \"s\" (Bitwarden I): Bitwarden is not signed in",
                vec!["bw login"],
            ),
            (
                "locked keychain",
                keychain,
                unavailable(StoreKind::Keychain, StoreState::Locked),
                "secret \"s\" (keychain pandra/s): keychain is locked",
                on_macos("security unlock-keychain"),
            ),
            (
                "a command that failed",
                ValueSource::Command {
                    command: "cmd".into(),
                },
                SecretError::Unreadable {
                    kind: StoreKind::Command,
                    reference: "cmd".into(),
                    problem: Unreadable::CommandFailed {
                        exit: Some(3),
                        stderr: "oops\n    To fix it:\n".into(),
                    },
                },
                "`cmd` failed (exit 3), so secret \"s\" could not be read\n  oops\n  To fix it:",
                vec![],
            ),
            (
                "no bw",
                bw,
                unavailable(
                    StoreKind::Bitwarden,
                    StoreState::NotInstalled { program: "bw" },
                ),
                "secret \"s\" (Bitwarden I): bw is not on PATH",
                vec!["npm install -g @bitwarden/cli"],
            ),
            (
                "no AWS credentials, a profile",
                aws(Some("p")),
                unavailable(StoreKind::AwsSecretsManager, StoreState::NoCredentials),
                "secret \"s\" (AWS Secrets Manager arn:aws:secretsmanager:r:1:secret:n): no AWS credentials were found",
                vec!["aws sso login --profile p"],
            ),
            (
                "no AWS credentials, the default profile",
                aws(None),
                unavailable(StoreKind::AwsSecretsManager, StoreState::NoCredentials),
                "secret \"s\" (AWS Secrets Manager arn:aws:secretsmanager:r:1:secret:n): no AWS credentials were found",
                vec!["aws sso login --profile default"],
            ),
        ];
        for (row, source, error, message, commands) in rows {
            let (issue, steps) = super::secret_error(&name, &source, &error);
            assert_eq!(issue.message, message, "{row}");
            let rendered: Vec<String> = steps.iter().map(|step| step.command.render()).collect();
            assert_eq!(rendered, commands, "{row}");
            assert!(steps.iter().all(|step| step.needs_user), "{row}");
            assert!(
                steps.iter().all(|step| !step.description.is_empty()),
                "{row}"
            );
        }
    }
}
