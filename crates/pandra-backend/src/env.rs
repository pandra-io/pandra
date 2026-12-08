//! The child environment: what a harness process inherits from Pandra's own environment.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_harness::{host_value, host_var_name};
// The removal lists live with the reserved-name check, so that a name an agent may declare is one
// that survives into the child environment.
use pandra_protocol::{HarnessKind, REMOVED_NAMES, REMOVED_PREFIXES, RunId};

/// The prefix of Pandra-held secrets; no allowlist can keep a name under it.
const SECRET_PREFIX: &str = "PANDRA_SECRET_";

/// Everything that decides a child's environment.
#[derive(Debug)]
pub struct EnvPlan<'a> {
    /// Pandra's own environment, as snapshotted by the frontend.
    pub inherited: &'a EnvVars,
    /// Names under a removed prefix that stay, the union of the harness allowlists.
    pub keep: &'a [&'a str],
    /// Exact names dropped from the inherited variables even when `keep` lists them, such as a
    /// secret store's credentials.
    pub remove: &'a [String],
    /// The variables the configuration's layers set, with secrets resolved; they replace
    /// inherited ones and may set a removed name, since the configuration names it explicitly.
    pub configured: Vec<(OsString, OsString)>,
    /// The variables the harness adapter sets; they replace inherited ones.
    pub adapter: Vec<(OsString, OsString)>,
    /// The variables that let an agent run Pandra again.
    pub nested: Nested<'a>,
    /// The variables of the host environment the adapter replaces (its
    /// [`host_env`](pandra_harness::Adapter::host_env)); the host's value of each goes to nested
    /// invocations as `PANDRA_HOST_<NAME>`, empty when the host has none.
    pub host: &'a [&'a str],
}

/// The variables that describe the run, and those that let its agent run Pandra again.
#[derive(Debug, Clone, Copy)]
pub struct Nested<'a> {
    /// The run the harness belongs to: `PANDRA_RUN_ID`, which a nested invocation takes as the
    /// run that started it.
    pub run: &'a RunId,
    /// The run whose agent started this one: `PANDRA_PARENT_RUN_ID`, absent at the root of a tree.
    pub parent_run: Option<&'a RunId>,
    /// The agent the run runs, absent where no agent is known yet, as for the probe that plans the
    /// harness installation.
    pub agent: Option<RunAgent<'a>>,
    /// The run's harness: `PANDRA_HARNESS`, absent where none runs yet, as for the probe that plans
    /// the harness installation.
    pub harness: Option<HarnessKind>,
    /// The running Pandra binary.
    pub pandra_bin: &'a Path,
    /// The configuration file in use; `None` when it was not named and does not exist.
    pub config_file: Option<&'a Path>,
    /// Whether the run uses no configuration (`--no-config`): the child then gets
    /// `PANDRA_NO_CONFIG=1` and no `PANDRA_CONFIG_FILE`.
    pub no_config: bool,
    /// The guild profile the run applied: `PANDRA_GUILD_PROFILE`, absent for a run no profile
    /// applied to.
    pub guild_profile: Option<&'a str>,
}

/// The agent of a run, as its harness receives it.
#[derive(Debug, Clone, Copy)]
pub struct RunAgent<'a> {
    /// `PANDRA_AGENT`: the agent's identity as Pandra shows it.
    pub identity: &'a str,
    /// `PANDRA_AGENT_DIGEST`: the digest of the package the run runs.
    pub digest: &'a str,
}

/// Builds the environment of a harness process, sorted by name: the inherited variables minus
/// `REMOVED_NAMES`, `PANDRA_SECRET_*`, the removed prefixes unless kept, and `remove`; then the
/// configured variables; then the adapter's variables, which the configuration cannot override;
/// then the nested ones and the host's values. `PATH`, `HOME`, and every
/// other ordinary variable pass unchanged, byte for byte.
#[must_use]
pub fn child_env(plan: &EnvPlan<'_>) -> Vec<(OsString, OsString)> {
    let mut env: BTreeMap<OsString, OsString> = plan
        .inherited
        .iter()
        .filter(|(name, _)| !is_removed(name, plan.keep, plan.remove))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    env.extend(plan.configured.iter().cloned());
    env.extend(plan.adapter.iter().cloned());
    let nested = &plan.nested;
    env.insert("PANDRA_RUN_ID".into(), nested.run.to_string().into());
    if let Some(parent) = nested.parent_run {
        env.insert("PANDRA_PARENT_RUN_ID".into(), parent.to_string().into());
    }
    if let Some(agent) = nested.agent {
        env.insert("PANDRA_AGENT".into(), agent.identity.into());
        env.insert("PANDRA_AGENT_DIGEST".into(), agent.digest.into());
    }
    if let Some(harness) = nested.harness {
        env.insert("PANDRA_HARNESS".into(), harness.as_str().into());
    }
    env.insert(
        "PANDRA_BIN".into(),
        nested.pandra_bin.as_os_str().to_owned(),
    );
    // Exactly one of the two, so that a child's selection never sees both.
    if nested.no_config {
        env.insert("PANDRA_NO_CONFIG".into(), "1".into());
    } else if let Some(config_file) = nested.config_file {
        env.insert(
            "PANDRA_CONFIG_FILE".into(),
            config_file.as_os_str().to_owned(),
        );
    }
    if let Some(profile) = nested.guild_profile {
        env.insert("PANDRA_GUILD_PROFILE".into(), profile.into());
    }
    // Read through `host_value`, so that a nested run passes its grandchildren the same host.
    for name in plan.host {
        let value = host_value(plan.inherited, name).unwrap_or_default();
        env.insert(host_var_name(name).into(), value.to_owned());
    }
    env.into_iter().collect()
}

/// Whether an inherited variable is dropped. Names are compared as bytes, so a name that is not
/// UTF-8 is still removed by its prefix.
fn is_removed(name: &OsStr, keep: &[&str], remove: &[String]) -> bool {
    let name = name.as_encoded_bytes();
    let is = |other: &str| name == other.as_bytes();
    let starts = |prefix: &str| name.starts_with(prefix.as_bytes());
    if REMOVED_NAMES.iter().any(|removed| is(removed))
        || remove.iter().any(|removed| is(removed))
        || starts(SECRET_PREFIX)
    {
        return true;
    }
    REMOVED_PREFIXES.iter().any(|prefix| starts(prefix)) && !keep.iter().any(|kept| is(kept))
}
