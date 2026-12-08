//! The adapters this build has, and what the commands derive from all of them: the adapter of a
//! harness kind, the configuration's rules, and the reserved variable names. A new adapter is one
//! more element of [`ADAPTERS`].

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use pandra_config::{Configuration, HarnessRules};
use pandra_fs::EnvVars;
use pandra_harness::Adapter;
use pandra_harness_antigravity::Antigravity;
use pandra_harness_claude::ClaudeCode;
use pandra_harness_codex::Codex;
use pandra_harness_pi::Pi;
use pandra_protocol::{CredentialMethod, DefaultModel, HarnessKind, ReservedEnv};
use serde_json::Value;

use crate::run::prepare::read_host_files;

/// Every adapter in this build.
static ADAPTERS: LazyLock<[Box<dyn Adapter>; 4]> = LazyLock::new(|| {
    [
        Box::new(ClaudeCode::new()),
        Box::new(Codex),
        Box::new(Pi::new()),
        Box::new(Antigravity::new()),
    ]
});

/// The adapters, as the lookups fold over them.
fn adapters() -> impl Iterator<Item = &'static dyn Adapter> {
    ADAPTERS.iter().map(|adapter| &**adapter)
}

/// The environment variable names an agent cannot declare: Pandra's own and every adapter's, so
/// that a definition is refused the same way whichever harness runs it. `pandra build` and the
/// preflight check against this one list.
pub(crate) static RESERVED_ENV: LazyLock<ReservedEnv> = LazyLock::new(|| {
    adapters().fold(ReservedEnv::pandra(), |reserved, adapter| {
        reserved.with_adapter_names(adapter.env_reserved())
    })
});

/// The credential method of any adapter in this build whose credential is held in `variable`.
pub(crate) fn credential_method(variable: &str) -> Option<&'static CredentialMethod> {
    adapters()
        .flat_map(|adapter| adapter.rules().credential_methods)
        .find(|method| method.variable == variable)
}

/// The adapter of `kind`, when this build has one.
pub(crate) fn adapter_for(kind: HarnessKind) -> Option<&'static dyn Adapter> {
    adapters().find(|adapter| adapter.kind() == kind)
}

/// The first adapter in this build that expands `${` in the values it is handed, for a check of
/// values that any harness may receive later.
pub(crate) fn expanding_adapter() -> Option<&'static dyn Adapter> {
    adapters().find(|adapter| adapter.expands_dollar_brace())
}

/// The harnesses this build has an adapter for, as `--harness` spells them.
pub fn adapter_names() -> Vec<&'static str> {
    adapters().map(|adapter| adapter.kind().as_str()).collect()
}

/// The rules of every harness with an adapter in this build.
pub(crate) fn harness_rules() -> Vec<HarnessRules> {
    adapters().map(Adapter::rules).collect()
}

/// The default provider and model of each adapter whose harness needs a model with a provider,
/// from `config`'s `[harnesses.<kind>.settings]` or the host's own settings, read as a launch
/// reads them. A host file that cannot be read gives no default.
pub(crate) fn harness_defaults(
    env: &EnvVars,
    home: &Path,
    config: Option<&Configuration>,
) -> Vec<DefaultModel> {
    adapters()
        .filter(|adapter| adapter.rules().provider_requires_model)
        .filter_map(|adapter| {
            let settings: BTreeMap<String, Value> = config
                .and_then(|config| config.harness_settings(adapter.kind()))
                .map_or_default(|table| {
                    table
                        .settings
                        .iter()
                        .map(|(key, value)| (key.clone(), value.value.clone()))
                        .collect()
                });
            let files = read_host_files(&adapter.host_files(env, home)).unwrap_or_default();
            adapter.default_model(&settings, env, home, &files)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The operations look a harness's adapter and releases up without a fallback.
    #[test]
    fn every_harness_has_an_adapter_that_installs_it() {
        for kind in HarnessKind::ALL {
            let adapter = adapter_for(kind).unwrap_or_else(|| panic!("{kind} has no adapter"));
            assert!(adapter.releases().is_some(), "{kind} cannot be installed");
        }
    }
}
