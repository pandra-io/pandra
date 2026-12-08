//! The one environment plan of a run, which preflight's probe of the harness and the launch both
//! build their child environment through, so the two cannot drift apart.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use pandra_backend::{EnvPlan, Nested, child_env};
use pandra_config::{RunSettings, ValueSpec};
use pandra_fs::EnvVars;
use pandra_harness::Adapter;
use pandra_protocol::{RunId, SecretName};
use pandra_secrets::SecretValue;

use crate::Context;

/// The stand-in for a configured secret in the preflight's probe, which reads no store: the probe
/// only needs to see the variable as set.
pub(crate) const PROBE_VALUE: &str = "pandra-probe-value";

/// What a run's child environment is built from, apart from the inherited snapshot.
pub(crate) struct RunEnv<'a> {
    /// The adapter's allowlist of names under a removed prefix.
    pub(crate) keep: &'a [&'a str],
    /// The adapter's host variables; the host's value of each goes to nested invocations.
    pub(crate) host: &'a [&'a str],
    /// Exact names removed even when kept: the credentials of secret stores.
    pub(crate) remove: &'a [String],
    /// The configured layers' variables, with secrets resolved (or stood in for, in the probe).
    pub(crate) configured: Vec<(OsString, OsString)>,
    /// The variables that describe the run and let its agent run Pandra again; the preflight's
    /// probe, which runs no agent, has no parent and no agent.
    pub(crate) nested: Nested<'a>,
}

/// The names under a removed prefix that a run's child keeps: the adapter's allowlist and the
/// variables `env` sources read (configuration.md, "Inherited environment variables").
pub(crate) fn kept<'a>(adapter: &dyn Adapter, env_sources: &'a [String]) -> Vec<&'a str> {
    adapter
        .env_allowlist()
        .iter()
        .copied()
        .chain(env_sources.iter().map(String::as_str))
        .collect()
}

/// What the nested invocations of the run `run` see, with the configuration file `config_file`:
/// no parent run, no agent, and no guild profile, as the preflight's probe, which runs no agent,
/// has them.
pub(crate) fn nested<'a>(
    cx: &'a Context,
    run: &'a RunId,
    config_file: Option<&'a Path>,
) -> Nested<'a> {
    Nested {
        run,
        parent_run: None,
        agent: None,
        harness: None,
        pandra_bin: cx.pandra_bin(),
        config_file,
        no_config: cx.config_source().is_no_config(),
        guild_profile: None,
    }
}

/// What a run's child environment is built from: `adapter`'s host variables, the names in `keep`
/// and `remove`, the `configured` variables, and what its `nested` invocations see.
pub(crate) fn run_env<'a>(
    adapter: &dyn Adapter,
    keep: &'a [&'a str],
    remove: &'a [String],
    configured: Vec<(OsString, OsString)>,
    nested: Nested<'a>,
) -> RunEnv<'a> {
    RunEnv {
        keep,
        host: adapter.host_env(),
        remove,
        configured,
        nested,
    }
}

/// The child environment of `run` with the adapter's variables `adapter`.
pub(crate) fn child_env_of(
    inherited: &EnvVars,
    run: &RunEnv<'_>,
    adapter: Vec<(OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    child_env(&EnvPlan {
        inherited,
        keep: run.keep,
        remove: run.remove,
        configured: run.configured.clone(),
        adapter,
        nested: run.nested,
        host: run.host,
    })
}

/// The configured variables for the preflight's probe: literals as written, secrets as
/// [`PROBE_VALUE`].
pub(crate) fn configured_for_probe(settings: &RunSettings) -> Vec<(OsString, OsString)> {
    settings
        .configured_env()
        .map(|(name, value)| {
            let text = match value {
                ValueSpec::Literal(text) => text.as_str(),
                ValueSpec::Secret { .. } => PROBE_VALUE,
            };
            (OsString::from(name), OsString::from(text))
        })
        .collect()
}

/// The configured variables of the launch: literals as written, secrets with their values.
pub(crate) fn configured_resolved(
    settings: &RunSettings,
    values: &BTreeMap<SecretName, SecretValue>,
) -> Vec<(OsString, OsString)> {
    settings
        .configured_env()
        .filter_map(|(name, value)| {
            let text = match value {
                ValueSpec::Literal(text) => text.as_str(),
                // Every needed secret was read, or the run stopped before this.
                ValueSpec::Secret { name, .. } => values.get(name)?.expose(),
            };
            Some((OsString::from(name), OsString::from(text)))
        })
        .collect()
}

/// The environment a target credential's origin is read from (secret-proxy.md: "a base URL the
/// target changes"): only the selected target's own variables, a secret as `secret` gives it (one
/// the run did not read moves nothing). An inherited variable, or an agent's, a default's, or a
/// harness table's, never moves where the credential goes; a different base URL there gets the
/// placeholder and fails closed.
pub(crate) fn credential_origin_env<'v>(
    settings: &RunSettings,
    secret: impl Fn(&SecretName) -> Option<&'v str>,
) -> EnvVars {
    EnvVars::from_vars(settings.target_environment.iter().filter_map(|var| {
        let text = match &var.value.value {
            ValueSpec::Literal(text) => text.as_str(),
            ValueSpec::Secret { name, .. } => secret(name)?,
        };
        Some((OsString::from(&var.name), OsString::from(text)))
    }))
}

/// The environment the origin of a key the harness keeps is read from (configuration.md: "only to
/// the origin the shell or the target names"): the snapshot without the names the run removes,
/// with the target's variables of [`credential_origin_env`] over it. Only a run without a target
/// credential uses a kept key.
pub(crate) fn kept_key_origin_env<'v>(
    inherited: &EnvVars,
    settings: &RunSettings,
    secret: impl Fn(&SecretName) -> Option<&'v str>,
) -> EnvVars {
    let kept = EnvVars::from_vars(
        inherited
            .iter()
            .filter(|(name, _)| {
                !settings
                    .removals
                    .iter()
                    .any(|removed| *name == removed.as_str())
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    let target: Vec<(OsString, OsString)> = credential_origin_env(settings, secret)
        .iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    merged_snapshot(&kept, &target)
}

/// The environment the harness and the proxy's upstream see: the snapshot with the configured
/// layers over it.
pub(crate) fn merged_snapshot(inherited: &EnvVars, configured: &[(OsString, OsString)]) -> EnvVars {
    let mut merged: BTreeMap<OsString, OsString> = inherited
        .iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    merged.extend(configured.iter().cloned());
    EnvVars::from_vars(merged)
}

/// The environment the preflight's checks see for the harness: the snapshot with the configured
/// layers over it (secrets as [`PROBE_VALUE`]), without the names the run removes.
pub(crate) fn probe_env(inherited: &EnvVars, settings: &RunSettings) -> EnvVars {
    let merged = merged_snapshot(inherited, &configured_for_probe(settings));
    EnvVars::from_vars(
        merged
            .iter()
            .filter(|(name, _)| {
                !settings
                    .removals
                    .iter()
                    .any(|removed| *name == removed.as_str())
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    )
}
