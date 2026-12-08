//! What a run uses from the configuration and its flags: the target, the harness, the model, the
//! environment layers with what each variable's value came from, the variables removed from the
//! inherited environment, the credential, and the secrets the run needs.
//!
//! The one resolver behind preflight, the launch, dry runs, and `agent list`, so that what is shown
//! is what runs. It is a pure function: it reads no environment, store, or file.

pub(crate) mod added;
pub(crate) mod policy;
pub(crate) mod profile;
pub(crate) mod target;
pub(crate) mod vm;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;

use pandra_package::SkillRef;
use pandra_protocol::{
    AddedSource, Backend, DefaultModel, DefaultOrigin, Effort, HarnessKind, HarnessRules,
    InstructionsMode, PermissionMode, SecretName,
};
use pandra_secrets::store_credential_vars;

use added::MemberPreload;
use policy::PolicySettings;
use profile::MemberProfile;
use target::{DroppedTarget, Selected, select_target};
use vm::VmSettings;

use crate::{
    AgentSettings, Configuration, HarnessSettings, Located, Location, Target, TokenSettings,
    ValueSpec,
};

/// The deepest a run may nest when `[nested] max-depth` is not set.
const DEFAULT_MAX_DEPTH: u32 = 1;

/// What the run asked for (flags and the agent), the inputs of [`resolve_run`].
#[derive(Debug, Clone, Default)]
pub struct RunInputs<'a> {
    /// The agent's configuration identity (canonical path, local name, or remote).
    pub identity: &'a str,
    /// `--target`.
    pub target: Option<&'a str>,
    /// `--harness`.
    pub harness: Option<HarnessKind>,
    /// `--provider`.
    pub provider: Option<&'a str>,
    /// `--model`.
    pub model: Option<&'a str>,
    /// `--effort`.
    pub effort: Option<Effort>,
    /// `--permission-mode`.
    pub permission: Option<PermissionMode>,
    /// `--no-hooks`.
    pub no_hooks: bool,
    /// The arguments after `--`.
    pub harness_args: &'a [OsString],
    /// The session's recorded target and harness, when the run resumes one.
    pub resume: Option<Recorded<'a>>,
    /// The kind the caller would run when neither a target nor `--harness` selects one.
    pub implicit_harness: Option<HarnessKind>,
    /// The rules of each harness kind with an adapter.
    pub adapters: &'a [HarnessRules],
    /// The default provider and model of each harness that has them.
    pub defaults: &'a [DefaultModel],
    /// `--instruction-sources`.
    pub instruction_sources: Option<&'a [AddedSource]>,
    /// `--skill-sources`.
    pub skill_sources: Option<&'a [AddedSource]>,
    /// The guild profile's values for the member the run runs.
    pub profile: Option<&'a MemberProfile>,
    /// The `preload-skills` of the guild member the run runs.
    pub member_preload: Option<&'a MemberPreload>,
    /// `--backend`.
    pub backend: Option<Backend>,
    /// The backend a resumed session was created on, which wins over the flag and the
    /// configuration.
    pub recorded_backend: Option<Backend>,
}

/// What a resumed session recorded: its target, if it had one, and its harness.
#[derive(Debug, Clone, Copy)]
pub struct Recorded<'a> {
    /// The target's name.
    pub target: Option<&'a str>,
    /// The harness.
    pub harness: HarnessKind,
    /// The mode the session was created with.
    pub instructions_mode: InstructionsMode,
}

/// A resolved value and where it was set; the values it overrides are not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved<T> {
    /// The value that applies.
    pub value: T,
    /// Where it was set.
    pub origin: SetBy,
}

impl<T> Resolved<T> {
    fn new(value: T, origin: SetBy) -> Self {
        Self { value, origin }
    }
}

/// Where a resolved value was set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetBy {
    /// A command-line flag, such as `--model`.
    Flag(&'static str),
    /// The selected target.
    Target {
        /// The target's name.
        name: String,
        /// Where the target writes the value.
        at: Location,
    },
    /// The agent's settings.
    Agent {
        /// The agent's configuration identity.
        identity: String,
        /// Where the agent's table writes the value.
        at: Location,
    },
    /// `[harnesses.<kind>]`.
    Harness {
        /// The harness.
        kind: HarnessKind,
        /// Where the harness table writes the value.
        at: Location,
    },
    /// `[defaults]`.
    Defaults(Location),
    /// A key that belongs to no layer, such as `nested.max-depth`.
    File(Location),
    /// The session recorded the value when it was created.
    Session,
    /// The harness's default provider or model.
    HarnessDefault {
        /// The harness.
        kind: HarnessKind,
        /// The harness's own settings key, such as `defaultModel`.
        key: &'static str,
        /// Where the default is set.
        origin: DefaultOrigin,
    },
    /// A key of the guild profile the command applies.
    Profile {
        /// The profile's dotted key, `profiles.<name>.members.<member>.<key>`.
        key: String,
        /// Where the guild file writes it.
        at: Location,
    },
    /// A key of a guild member's table.
    Member {
        /// The member's dotted key, `members.<member>.<key>`.
        key: String,
        /// Where the guild file writes it.
        at: Location,
    },
    /// Pandra's default.
    Default,
}

impl SetBy {
    /// Where a file writes the value: the configuration, or the guild file for a profile or a
    /// member; `None` for a flag, a session, or a default.
    pub fn location(&self) -> Option<&Location> {
        match self {
            Self::Target { at, .. }
            | Self::Agent { at, .. }
            | Self::Harness { at, .. }
            | Self::Profile { at, .. }
            | Self::Member { at, .. }
            | Self::Defaults(at)
            | Self::File(at) => Some(at),
            Self::Flag(_) | Self::Session | Self::HarnessDefault { .. } | Self::Default => None,
        }
    }
}

/// A variable a configured layer sets, with its value as written and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredVar {
    /// The variable's name.
    pub name: String,
    /// A literal or a secret, and where it was set.
    pub value: Resolved<ValueSpec>,
}

/// The selected target's credential: a secret in one of its harness's credential variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// The variable the target's `env` holds it in, such as `ANTHROPIC_API_KEY`.
    pub variable: String,
    /// The secret that holds it.
    pub secret: SecretName,
    /// Where the target names it.
    pub at: Location,
}

/// The installation the harness table pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessPin {
    /// `version`.
    Version(Located<String>),
    /// `path`, as written.
    Path(Located<PathBuf>),
}

/// How the harness was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedBy {
    /// By the selected target.
    Target,
    /// By `--harness`.
    Flag,
    /// By nothing: the caller's implicit harness, or none.
    None,
}

/// The `[nested]` limits a root run records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedLimitsValue {
    /// `max-depth`.
    pub max_depth: Resolved<u32>,
}

/// A run's settings from the configuration and the flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSettings {
    /// The selected target's name.
    pub target: Option<Resolved<String>>,
    /// An implicit target a differing flag left out.
    pub dropped_target: Option<DroppedTarget>,
    harness: Option<Resolved<HarnessKind>>,
    /// The provider.
    pub provider: Option<Resolved<String>>,
    /// The model.
    pub model: Option<Resolved<String>>,
    /// The effort.
    pub effort: Option<Resolved<Effort>>,
    /// The permission mode.
    pub permission: Resolved<PermissionMode>,
    /// Whether the agent's hooks run.
    pub hooks: Resolved<bool>,
    /// How the agent's instructions reach the harness: for a new session the agent's key, else
    /// `append`; on a resume the mode the session was created with.
    pub instructions_mode: Resolved<InstructionsMode>,
    /// The merged layers minus `removals`, sorted by name.
    pub environment: Vec<ConfiguredVar>,
    /// The selected target's own variables minus `removals`, sorted by name: where a target's
    /// credential goes is read from these and the inherited environment only. A secret here that
    /// a narrower layer replaces is not read, so it moves nothing.
    pub target_environment: Vec<ConfiguredVar>,
    /// The variables removed from the inherited environment and from the layers, sorted.
    pub removals: Vec<String>,
    /// The variables the file's logical secrets read through `env` sources and the run does not
    /// remove, sorted: agents inherit them even under a harness namespace the run removes.
    pub env_sources: Vec<String>,
    /// The selected target's credential.
    pub credential: Option<Credential>,
    /// The target's arguments, then the command line's.
    pub harness_args: Vec<Resolved<OsString>>,
    /// The target's `harness-features`.
    pub harness_features: Vec<Resolved<String>>,
    /// `[harnesses.<kind>.settings]`.
    pub harness_settings: BTreeMap<String, Located<serde_json::Value>>,
    /// Whether the proxy replaces the target's credential.
    pub secret_proxy: Resolved<bool>,
    /// The version or path `[harnesses.<kind>]` pins.
    pub harness_pin: Option<HarnessPin>,
    /// The secrets the run reads, sorted: the credential's and the environment's.
    pub secrets_needed: Vec<SecretName>,
    /// The `[nested]` limits.
    pub nested: NestedLimitsValue,
    /// The sources of the Pandra-level instructions the run gets.
    pub instruction_sources: Resolved<Vec<AddedSource>>,
    /// The sources of the Pandra-level skills the run gets.
    pub skill_sources: Resolved<Vec<AddedSource>>,
    /// The skills whose whole `SKILL.md` the run puts into the agent's instructions.
    pub preload_skills: Resolved<Vec<SkillRef>>,
    /// Where the harness runs.
    pub backend: Resolved<Backend>,
    /// The VM's settings, which only a run on the VM backend uses.
    pub vm: VmSettings,
    /// The network policy the configuration sets, which only a run on the VM backend enforces.
    pub policy: PolicySettings,
}

impl RunSettings {
    /// The harness the run starts, when anything selects one.
    pub fn harness(&self) -> Option<HarnessKind> {
        self.harness.as_ref().map(|harness| harness.value)
    }

    /// Where the harness was set.
    pub fn harness_origin(&self) -> Option<&SetBy> {
        self.harness.as_ref().map(|harness| &harness.origin)
    }

    /// Sets where the harness was set, for a caller that resolved with a made-up record of a
    /// session, whose harness is otherwise kept from the session.
    pub fn set_harness_origin(&mut self, origin: SetBy) {
        if let Some(harness) = &mut self.harness {
            harness.origin = origin;
        }
    }

    /// How the harness was chosen.
    pub fn harness_selected_by(&self) -> SelectedBy {
        match self.harness_origin() {
            Some(SetBy::Target { .. }) => SelectedBy::Target,
            Some(SetBy::Flag("--harness")) => SelectedBy::Flag,
            _ => SelectedBy::None,
        }
    }

    /// The configured variables, by name.
    pub fn configured_env(&self) -> impl Iterator<Item = (&str, &ValueSpec)> {
        self.environment
            .iter()
            .map(|var| (var.name.as_str(), &var.value.value))
    }

    /// Drops the configured variables of `names`, which a run sets itself, such as with `--env`,
    /// and the secrets that only they needed.
    pub fn replace_variables(&mut self, names: &[&str]) {
        self.environment
            .retain(|var| !names.contains(&var.name.as_str()));
        let tokens = (self.backend.value == Backend::Vm).then_some(&self.vm.tokens);
        self.secrets_needed = secrets_needed(self.credential.as_ref(), &self.environment, tokens);
    }
}

/// Why a run's settings cannot be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// `--target` names no target.
    #[error("--target names no target")]
    TargetNotFound {
        /// The name given.
        name: String,
    },
    /// The resumed session's target is gone.
    #[error("the recorded target no longer exists")]
    RecordedTargetMissing {
        /// The recorded name.
        name: String,
    },
    /// `--harness` or `--provider` differs from what `--target` selects.
    #[error("--harness or --provider differs from the explicit target")]
    TargetConflict {
        /// The target.
        target: String,
        /// `--harness` or `--provider`.
        flag: &'static str,
        /// The flag's value.
        flag_value: String,
        /// The target's value for the same key.
        target_value: String,
    },
    /// The resumed session's target now names another harness.
    #[error("the recorded target now names another harness")]
    RecordedHarnessMismatch {
        /// The target.
        name: String,
        /// The session's harness.
        recorded: HarnessKind,
        /// The harness the target names now.
        now: HarnessKind,
    },
    /// `--provider` names a provider of a harness that needs a model with it, no model is named,
    /// and the harness's default model is not of that provider.
    #[error("{harness} needs a model with a provider")]
    ModelRequired {
        /// The harness.
        harness: HarnessKind,
        /// The provider.
        provider: String,
        /// The harness's settings keys of its default provider and model, if it has them.
        keys: Option<(&'static str, &'static str)>,
    },
}

/// Resolves a run's settings: the target, then the harness, provider, model, effort,
/// permission, the environment layers narrowest last, the removals, the credential, the harness's
/// arguments, features, settings, and pin, the secrets needed, and the nested limits.
///
/// # Errors
///
/// An unknown `--target`, a flag that conflicts with it, a resumed session's target that is
/// gone or names another harness now, and `--provider` without a model on a harness that needs
/// one ([`ResolveError::ModelRequired`]).
pub fn resolve_run(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
) -> Result<RunSettings, ResolveError> {
    let agent = config.and_then(|config| config.agent(request.identity));
    let (selected, dropped_target) = select_target(config, request)?;
    let harness = select_harness(selected.as_ref(), request)?;
    let kind = harness.as_ref().map(|harness| harness.value);
    let harness_table = kind.and_then(|kind| config?.harness_settings(kind).map(|t| (kind, t)));
    let target = selected.as_ref();

    let flag = |value: Option<&str>, name: &'static str| {
        value.map(|value| Resolved::new(value.to_owned(), SetBy::Flag(name)))
    };
    let from_target = |field: fn(&Target) -> Option<&Located<String>>| {
        target.and_then(|t| field(t.target).map(|value| t.resolved(value)))
    };
    let provider =
        flag(request.provider, "--provider").or_else(|| from_target(|t| t.provider.as_ref()));
    let model = flag(request.model, "--model")
        .or_else(|| profile::model(request, kind))
        .or_else(|| from_target(|t| t.model.as_ref()));
    let effort = request
        .effort
        .map(|e| Resolved::new(e, SetBy::Flag("--effort")))
        .or_else(|| profile::effort(request))
        .or_else(|| target.and_then(|t| t.target.effort.as_ref().map(|e| t.resolved(e))));
    let permission = permission(config, kind, request);
    let hooks = hooks(config, agent, request);
    let instructions_mode = match &request.resume {
        // A session keeps the mode it was created with, whatever the configuration says now.
        Some(recorded) => Resolved::new(recorded.instructions_mode, SetBy::Session),
        None => agent_instructions_mode(config, request.identity),
    };

    let credential = target.and_then(|t| target_credential(t.target, request));
    let (provider, model) = default_model(kind, provider, model, credential.as_ref(), request)?;
    let layers = merge_layers(config, harness_table, target, agent, request.identity);
    let removals = removals(config, request, kind.zip(credential.as_ref()), &layers);
    // The credential reaches the harness through its binding, never as a configured variable,
    // and a variable that would hold one is never set from the configuration.
    let mut excluded = removals.clone();
    excluded.extend(
        request
            .adapters
            .iter()
            .filter(|rules| Some(rules.kind) == kind)
            .flat_map(|rules| rules.credential_methods)
            .map(|method| method.variable.to_owned()),
    );
    let environment: Vec<ConfiguredVar> = layers
        .into_iter()
        .filter(|(name, _)| !excluded.contains(name))
        .map(|(name, value)| ConfiguredVar { name, value })
        .collect();
    let target_environment = target_env(target, &excluded);

    let harness_args = harness_args(target, request);
    let harness_features = harness_features(target);
    let secret_proxy = harness_table
        .and_then(|(kind, table)| {
            let proxy = table.secret_proxy.as_ref()?;
            Some(Resolved::new(proxy.value, harness_origin(kind, &proxy.at)))
        })
        .unwrap_or_else(|| Resolved::new(true, SetBy::Default));
    let harness_pin = harness_table.and_then(|(_, table)| {
        table
            .version
            .clone()
            .map(HarnessPin::Version)
            .or_else(|| table.path.clone().map(HarnessPin::Path))
    });
    let backend = vm::run_backend(config, request);
    let vm = vm::vm_settings(config, request.identity);
    // A token goes only into a VM, so only a VM run reads it.
    let tokens = (backend.value == Backend::Vm).then_some(&vm.tokens);
    let secrets_needed = secrets_needed(credential.as_ref(), &environment, tokens);

    Ok(RunSettings {
        target: selected.map(|selected| Resolved::new(selected.name.to_owned(), selected.origin)),
        dropped_target,
        harness,
        provider,
        model,
        effort,
        permission,
        hooks,
        instructions_mode,
        environment,
        target_environment,
        env_sources: kept_sources(config, &removals),
        removals: removals.into_iter().collect(),
        credential,
        harness_args,
        harness_features,
        harness_settings: harness_table.map_or_default(|(_, table)| table.settings.clone()),
        secret_proxy,
        harness_pin,
        secrets_needed,
        nested: nested_limits(config),
        instruction_sources: added::instruction_sources(config, request),
        skill_sources: added::skill_sources(config, request),
        preload_skills: added::preload_skills(config, request),
        backend,
        vm,
        policy: policy::policy_settings(config, request.identity),
    })
}

/// The secrets a run reads, sorted, each once: the credential's, the environment's, and those of
/// `tokens`, which only a VM run has.
fn secrets_needed(
    credential: Option<&Credential>,
    environment: &[ConfiguredVar],
    tokens: Option<&BTreeMap<String, TokenSettings>>,
) -> Vec<SecretName> {
    let needed: BTreeSet<SecretName> = credential
        .map(|credential| credential.secret.clone())
        .into_iter()
        .chain(environment.iter().filter_map(|var| match &var.value.value {
            ValueSpec::Secret { name, .. } => Some(name.clone()),
            ValueSpec::Literal(_) => None,
        }))
        .chain(
            tokens
                .into_iter()
                .flat_map(|tokens| tokens.values().map(|token| token.secret.value.clone())),
        )
        .collect();
    needed.into_iter().collect()
}

/// The selected target's own variables, without `removals`.
fn target_env(target: Option<&Selected<'_>>, removals: &BTreeSet<String>) -> Vec<ConfiguredVar> {
    target.map_or_default(|selected| {
        selected
            .target
            .env
            .iter()
            .filter(|(name, _)| !removals.contains(*name))
            .map(|(name, value)| ConfiguredVar {
                name: name.clone(),
                value: Resolved::new(value.value.clone(), selected.origin_at(&value.at)),
            })
            .collect()
    })
}

/// The target's harness, else the resumed session's, else `--harness`, else the profile's, else
/// the caller's implicit one. The kind is fixed before the layers, so an implicitly chosen harness gets its own
/// table.
fn select_harness(
    selected: Option<&Selected<'_>>,
    request: &RunInputs<'_>,
) -> Result<Option<Resolved<HarnessKind>>, ResolveError> {
    let Some(selected) = selected else {
        return Ok(match (request.resume, request.harness) {
            (Some(recorded), _) => Some(Resolved::new(recorded.harness, SetBy::Session)),
            (None, Some(kind)) => Some(Resolved::new(kind, SetBy::Flag("--harness"))),
            (None, None) => profile::harness(request).or_else(|| {
                request
                    .implicit_harness
                    .map(|kind| Resolved::new(kind, SetBy::Default))
            }),
        });
    };
    let kind = selected.target.harness.value;
    if let Some(recorded) = request.resume
        && kind != recorded.harness
    {
        return Err(ResolveError::RecordedHarnessMismatch {
            name: selected.name.to_owned(),
            recorded: recorded.harness,
            now: kind,
        });
    }
    if request.resume.is_some() {
        // A resume keeps the harness the session was created with.
        return Ok(Some(Resolved::new(kind, SetBy::Session)));
    }
    // A profile's harness that the target kept is the profile's choice.
    Ok(Some(profile::harness(request).unwrap_or_else(|| {
        selected.resolved(&selected.target.harness)
    })))
}

/// `--permission-mode`, else [`configured_permission`].
fn permission(
    config: Option<&Configuration>,
    kind: Option<HarnessKind>,
    request: &RunInputs<'_>,
) -> Resolved<PermissionMode> {
    match request.permission {
        Some(mode) => Resolved::new(mode, SetBy::Flag("--permission-mode")),
        None => configured_permission(config, request.identity, kind),
    }
}

/// The permission mode a run of the agent `identity` on the harness `kind` takes without
/// `--permission-mode`: the agent's, else the harness's, else `defaults.permission-mode`, else
/// `auto`.
#[must_use]
pub fn configured_permission(
    config: Option<&Configuration>,
    identity: &str,
    kind: Option<HarnessKind>,
) -> Resolved<PermissionMode> {
    let agent = config.and_then(|config| config.agent(identity));
    if let Some(permission) = agent.and_then(|agent| agent.value.permission.as_ref()) {
        return Resolved::new(permission.value, agent_origin(identity, &permission.at));
    }
    if let Some((kind, permission)) = kind.and_then(|kind| {
        let table = config?.harness_settings(kind)?;
        Some((kind, table.permission.as_ref()?))
    }) {
        return Resolved::new(permission.value, harness_origin(kind, &permission.at));
    }
    config
        .and_then(|config| config.defaults.permission.as_ref())
        .map_or(Resolved::new(PermissionMode::Auto, SetBy::Default), |p| {
            Resolved::new(p.value, SetBy::Defaults(p.at.clone()))
        })
}

/// `--no-hooks`, else [`configured_hooks`].
fn hooks(
    config: Option<&Configuration>,
    agent: Option<&Located<AgentSettings>>,
    request: &RunInputs<'_>,
) -> Resolved<bool> {
    if request.no_hooks {
        return Resolved::new(false, SetBy::Flag("--no-hooks"));
    }
    configured_hooks(config, agent, request.identity)
}

/// Whether the configuration runs the hooks of the agent `identity`: its `hooks`, else
/// `defaults.hooks`, else `true`.
pub fn agent_hooks(config: Option<&Configuration>, identity: &str) -> Resolved<bool> {
    let agent = config.and_then(|config| config.agent(identity));
    configured_hooks(config, agent, identity)
}

/// The agent's `hooks`, else `defaults.hooks`, else `true`.
fn configured_hooks(
    config: Option<&Configuration>,
    agent: Option<&Located<AgentSettings>>,
    identity: &str,
) -> Resolved<bool> {
    if let Some(hooks) = agent.and_then(|agent| agent.value.hooks.as_ref()) {
        return Resolved::new(hooks.value, agent_origin(identity, &hooks.at));
    }
    config
        .and_then(|config| config.defaults.hooks.as_ref())
        .map_or(Resolved::new(true, SetBy::Default), |hooks| {
            Resolved::new(hooks.value, SetBy::Defaults(hooks.at.clone()))
        })
}

/// A run's provider and model.
type ProviderModel = (Option<Resolved<String>>, Option<Resolved<String>>);

/// The provider and model of a run on `kind` once its default model applies. On a harness that
/// needs a model with a provider, a provider (named, or the credential's) without a model takes
/// the harness's default model when the default's provider is that one, and fails otherwise; a
/// run that names neither, and has no credential, takes the default pair. A named model is
/// never replaced.
fn default_model(
    kind: Option<HarnessKind>,
    provider: Option<Resolved<String>>,
    model: Option<Resolved<String>>,
    credential: Option<&Credential>,
    request: &RunInputs<'_>,
) -> Result<ProviderModel, ResolveError> {
    let Some(rules) = kind.and_then(|kind| {
        request
            .adapters
            .iter()
            .find(|rules| rules.kind == kind && rules.provider_requires_model)
    }) else {
        return Ok((provider, model));
    };
    if model.is_some() {
        return Ok((provider, model));
    }
    let kind = rules.kind;
    let default = request.defaults.iter().find(|default| default.kind == kind);
    let (provider_key, model_key) = rules.default_model_keys.unwrap_or_default();
    let from_default = |value: &str, key: &'static str, default: &DefaultModel| {
        let origin = SetBy::HarnessDefault {
            kind,
            key,
            origin: default.origin.clone(),
        };
        Resolved::new(value.to_owned(), origin)
    };
    let credential_provider = credential.and_then(|credential| {
        rules
            .credential_methods
            .iter()
            .find(|method| method.variable == credential.variable)
            .map(|method| method.provider)
    });
    // The credential's variable decides the provider, as at the launch.
    let wanted = credential_provider.or(provider.as_ref().map(|provider| provider.value.as_str()));
    match (wanted, default) {
        (Some(wanted), Some(default)) if default.provider == wanted => {
            let model = from_default(&default.model, model_key, default);
            Ok((provider, Some(model)))
        }
        // A provider the configuration names is refused by its checks, which run before the
        // harness starts and name the key; only `--provider` is refused here.
        (Some(wanted), _) => match provider {
            Some(Resolved {
                origin: SetBy::Flag(_),
                ..
            }) => Err(ResolveError::ModelRequired {
                harness: kind,
                provider: wanted.to_owned(),
                keys: rules.default_model_keys,
            }),
            _ => Ok((provider, None)),
        },
        // A resumed conversation keeps its own model, which the harness restores.
        (None, Some(_)) if request.resume.is_some() => Ok((None, None)),
        (None, Some(default)) => Ok((
            Some(from_default(&default.provider, provider_key, default)),
            Some(from_default(&default.model, model_key, default)),
        )),
        (None, None) => Ok((None, None)),
    }
}

/// The target's credential: the secret in one of its harness's credential variables. A literal
/// there, or a second one, is refused by the configuration's checks before a run resolves.
fn target_credential(target: &Target, request: &RunInputs<'_>) -> Option<Credential> {
    let rules = request
        .adapters
        .iter()
        .find(|rules| rules.kind == target.harness.value)?;
    target.env.iter().find_map(|(name, value)| {
        let ValueSpec::Secret { name: secret, .. } = &value.value else {
            return None;
        };
        rules.is_credential_variable(name).then(|| Credential {
            variable: name.clone(),
            secret: secret.clone(),
            at: value.at.clone(),
        })
    })
}

/// The stores' own credentials go unless an `env` source reads them; with a target credential on its harness, every
/// competing credential too, from the inherited environment and from the layers alike, and the
/// variable an `env` source of its secret reads, so that only the placeholder reaches the harness,
/// and its base URL variable when no layer sets it ([`inherited_base_url`]).
fn removals(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
    credential: Option<(HarnessKind, &Credential)>,
    layers: &BTreeMap<String, Resolved<ValueSpec>>,
) -> BTreeSet<String> {
    // A store's credential that an `env` source reads stays, as agents inherit it.
    let read: BTreeSet<String> = env_sources(config).collect();
    let mut removals: BTreeSet<String> = config
        .map_or_default(Configuration::store_kinds)
        .into_iter()
        .flat_map(store_credential_vars)
        .map(|name| (*name).to_owned())
        .filter(|name| !read.contains(name))
        .collect();
    let Some((harness, credential)) = credential else {
        return removals;
    };
    removals.extend(inherited_base_url(request, harness, credential, layers));
    removals.extend(
        config
            .and_then(|config| config.secret(&credential.secret))
            .and_then(|secret| secret.value.env.clone()),
    );
    if let Some(rules) = request.adapters.iter().find(|rules| rules.kind == harness) {
        removals.extend(
            rules
                .credential_removals
                .iter()
                .map(|name| (*name).to_owned()),
        );
    }
    removals
}

/// The variables the file's logical secrets read through `env` sources, sorted, each once.
fn env_sources(config: Option<&Configuration>) -> impl Iterator<Item = String> + '_ {
    config
        .into_iter()
        .flat_map(|config| config.secrets.values())
        .filter_map(|secret| secret.value.env.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
}

/// The variable that moves where a target's credential goes, such as `ANTHROPIC_BASE_URL`, when
/// no layer of the configuration sets it: then only the inherited environment could, as a parent
/// run's gateway does for a nested run, so it is removed and the credential goes to its
/// provider's API.
fn inherited_base_url(
    request: &RunInputs<'_>,
    harness: HarnessKind,
    credential: &Credential,
    layers: &BTreeMap<String, Resolved<ValueSpec>>,
) -> Option<String> {
    request
        .adapters
        .iter()
        .find(|rules| rules.kind == harness)?
        .credential_methods
        .iter()
        .filter(|method| method.variable == credential.variable)
        .find_map(|method| method.base_url_variable)
        .filter(|variable| !layers.contains_key(*variable))
        .map(str::to_owned)
}

/// The variables of [`env_sources`] that `removals` leaves, which the run's children inherit;
/// Pandra's own names are never kept.
fn kept_sources(config: Option<&Configuration>, removals: &BTreeSet<String>) -> Vec<String> {
    env_sources(config)
        .filter(|name| !removals.contains(name) && crate::pandra_reserved_env(name).is_none())
        .collect()
}

/// The target's `harness-features`, each with its origin.
fn harness_features(target: Option<&Selected<'_>>) -> Vec<Resolved<String>> {
    target
        .and_then(|t| {
            let features = t.target.harness_features.as_ref()?;
            let origin = t.origin_at(&features.at);
            Some(
                features
                    .value
                    .iter()
                    .map(|f| Resolved::new(f.clone(), origin.clone()))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// The target's `args`, then the command line's, each with its origin.
fn harness_args(target: Option<&Selected<'_>>, request: &RunInputs<'_>) -> Vec<Resolved<OsString>> {
    let mut harness_args: Vec<Resolved<OsString>> = Vec::new();
    if let Some(t) = target
        && let Some(args) = &t.target.args
    {
        let origin = t.origin_at(&args.at);
        harness_args.extend(
            args.value
                .iter()
                .map(|arg| Resolved::new(OsString::from(arg), origin.clone())),
        );
    }
    harness_args.extend(
        request
            .harness_args
            .iter()
            .map(|arg| Resolved::new(arg.clone(), SetBy::Flag("--"))),
    );
    harness_args
}

fn target_origin(name: &str, at: &Location) -> SetBy {
    SetBy::Target {
        name: name.to_owned(),
        at: at.clone(),
    }
}

/// How the instructions of the agent `identity` reach the harness in a new session: its
/// `instructions-mode` key with where it stands, else `append` as the default.
pub fn agent_instructions_mode(
    config: Option<&Configuration>,
    identity: &str,
) -> Resolved<InstructionsMode> {
    config
        .and_then(|config| config.agent(identity))
        .and_then(|agent| agent.value.instructions_mode.as_ref())
        .map_or(
            Resolved::new(InstructionsMode::Append, SetBy::Default),
            |mode| Resolved::new(mode.value, agent_origin(identity, &mode.at)),
        )
}

fn agent_origin(identity: &str, at: &Location) -> SetBy {
    SetBy::Agent {
        identity: identity.to_owned(),
        at: at.clone(),
    }
}

fn harness_origin(kind: HarnessKind, at: &Location) -> SetBy {
    SetBy::Harness {
        kind,
        at: at.clone(),
    }
}

/// `[defaults.env]`, the harness's `env`, the target's, then the agent's; a later layer
/// replaces an earlier one's variable of the same name.
fn merge_layers(
    config: Option<&Configuration>,
    harness_table: Option<(HarnessKind, &HarnessSettings)>,
    selected: Option<&Selected<'_>>,
    agent: Option<&Located<AgentSettings>>,
    identity: &str,
) -> BTreeMap<String, Resolved<ValueSpec>> {
    let mut layers: BTreeMap<String, Resolved<ValueSpec>> = BTreeMap::new();
    if let Some(config) = config {
        for (name, value) in &config.defaults.env {
            layers.insert(
                name.clone(),
                Resolved::new(
                    ValueSpec::Literal(value.value.clone()),
                    SetBy::Defaults(value.at.clone()),
                ),
            );
        }
    }
    if let Some((kind, table)) = harness_table {
        for (name, value) in &table.env {
            layers.insert(
                name.clone(),
                Resolved::new(
                    ValueSpec::Literal(value.value.clone()),
                    harness_origin(kind, &value.at),
                ),
            );
        }
    }
    if let Some(selected) = selected {
        for (name, value) in &selected.target.env {
            layers.insert(
                name.clone(),
                Resolved::new(value.value.clone(), selected.origin_at(&value.at)),
            );
        }
    }
    if let Some(agent) = agent {
        for (name, value) in &agent.value.env {
            layers.insert(
                name.clone(),
                Resolved::new(value.value.clone(), agent_origin(identity, &value.at)),
            );
        }
    }
    layers
}

/// The file's `[nested]` values, or the defaults.
fn nested_limits(config: Option<&Configuration>) -> NestedLimitsValue {
    let nested = config.map(|config| &config.nested);
    let max_depth = nested
        .and_then(|nested| nested.max_depth.as_ref())
        .map_or(Resolved::new(DEFAULT_MAX_DEPTH, SetBy::Default), |depth| {
            Resolved::new(depth.value, SetBy::File(depth.at.clone()))
        });
    NestedLimitsValue { max_depth }
}
