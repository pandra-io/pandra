//! The backend a run uses, and the settings of its VM from `[vm]` and the agent's `vm` table.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pandra_protocol::{Backend, MemorySize, PublishSpec};

use super::{Resolved, RunInputs, SetBy, agent_origin};
use crate::{Configuration, Located, TokenSettings, VmTable};

/// The settings of a run's VM, each scalar key the agent's table's over `[vm]`'s.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmSettings {
    /// `image`, as written.
    pub image: Option<Resolved<String>>,
    /// `cpus`.
    pub cpus: Option<Resolved<u32>>,
    /// `memory`.
    pub memory: Option<Resolved<MemorySize>>,
    /// `[vm] kernel`.
    pub kernel: Option<Located<PathBuf>>,
    /// `[vm] guest`.
    pub guest: Option<Located<PathBuf>>,
    /// The `ports` of `[vm]`, then of the agent's table.
    pub ports: Vec<Located<PublishSpec>>,
    /// The tokens of `[vm]` and of the agent's table, by name; the agent's of a name in both.
    pub tokens: BTreeMap<String, TokenSettings>,
}

impl VmSettings {
    /// Merges `[vm]` and the agent's table, given with the agent's identity, key by key.
    #[must_use]
    pub fn merged(defaults: &VmTable, agent: Option<(&str, &VmTable)>) -> Self {
        fn pick<'a, T: Clone + 'a>(
            defaults: &'a VmTable,
            agent: Option<(&str, &'a VmTable)>,
            field: impl Fn(&'a VmTable) -> Option<&'a Located<T>>,
        ) -> Option<Resolved<T>> {
            if let Some((identity, value)) =
                agent.and_then(|(identity, vm)| Some((identity, field(vm)?)))
            {
                return Some(Resolved::new(
                    value.value.clone(),
                    agent_origin(identity, &value.at),
                ));
            }
            field(defaults)
                .map(|value| Resolved::new(value.value.clone(), SetBy::File(value.at.clone())))
        }
        Self {
            image: pick(defaults, agent, |vm| vm.image.as_ref()),
            cpus: pick(defaults, agent, |vm| vm.cpus.as_ref()),
            memory: pick(defaults, agent, |vm| vm.memory.as_ref()),
            kernel: defaults.kernel.clone(),
            guest: defaults.guest.clone(),
            ports: defaults
                .ports
                .iter()
                .chain(agent.into_iter().flat_map(|(_, vm)| &vm.ports))
                .cloned()
                .collect(),
            tokens: defaults
                .tokens
                .iter()
                .chain(agent.into_iter().flat_map(|(_, vm)| &vm.tokens))
                .map(|(name, token)| (name.clone(), token.clone()))
                .collect(),
        }
    }
}

/// The backend of a new run of the agent `identity`: `flag` (`--backend`), else the agent's
/// `backend`, else `defaults.backend`, else the host.
pub fn resolve_backend(
    config: Option<&Configuration>,
    identity: &str,
    flag: Option<Backend>,
) -> Resolved<Backend> {
    if let Some(backend) = flag {
        return Resolved::new(backend, SetBy::Flag("--backend"));
    }
    let Some(config) = config else {
        return Resolved::new(Backend::Host, SetBy::Default);
    };
    if let Some(backend) = config
        .agent(identity)
        .and_then(|agent| agent.value.backend.as_ref())
    {
        return Resolved::new(backend.value, agent_origin(identity, &backend.at));
    }
    config
        .defaults
        .backend
        .as_ref()
        .map_or(Resolved::new(Backend::Host, SetBy::Default), |backend| {
            Resolved::new(backend.value, SetBy::Defaults(backend.at.clone()))
        })
}

/// The backend of a run: a resume keeps the session's.
pub(super) fn run_backend(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
) -> Resolved<Backend> {
    request.recorded_backend.map_or_else(
        || resolve_backend(config, request.identity, request.backend),
        |backend| Resolved::new(backend, SetBy::Session),
    )
}

/// The VM settings of a run of the agent `identity`: `[vm]` merged with the agent's table.
#[must_use]
pub fn vm_settings(config: Option<&Configuration>, identity: &str) -> VmSettings {
    config.map_or_default(|config| {
        let agent = config
            .agent(identity)
            .map(|agent| (identity, &agent.value.vm));
        VmSettings::merged(&config.vm, agent)
    })
}
