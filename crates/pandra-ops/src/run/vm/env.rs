//! The environment a guest's harness inherits in place of the host's: the image's variables,
//! the guest user's, and the few the specification lets through from the host, and the ones
//! `--env` passes.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::Path;

use pandra_config::{RunSettings, pandra_reserved_env};
use pandra_fs::EnvVars;
use pandra_harness::Adapter;
use pandra_http::NETWORK_ENV;
use pandra_package::Untrusted;
use pandra_protocol::{InteractionMode, IssueCode};
use pandra_proxy::CA_VARIABLES;
use serde_json::json;

use crate::problems::{Problems, issue};
use crate::run::EnvFlag;
use crate::run::plan::PlannedBackend;

/// The guest user's home directory, on the VM's disk.
pub(crate) const GUEST_HOME: &str = "/home/agent";
/// The guest user, whose IDs are the host user's.
pub(crate) const GUEST_USER: &str = "agent";
/// The guest user's shell.
pub(crate) const GUEST_SHELL: &str = "/bin/bash";
/// The locale a host's locale becomes when an image is not taken to have it.
pub(crate) const GUEST_LOCALE: &str = "C.UTF-8";
/// The `PATH` of an image that sets none, as Docker gives a container.
pub(crate) const DEFAULT_GUEST_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The environment a guest process inherits before the configuration's layers, the adapter's
/// variables, and the run's own, a later entry replacing an earlier one of the same name: the
/// image's variables that have a name; `HOME`, `USER`, `LOGNAME`, and `SHELL` of the guest user;
/// `PATH`, the harness's directory before the image's (or Docker's default); `TERM` from `host` in
/// a TUI run; and `LANG` and each `LC_*` that `host` sets to a value, kept when an image is taken
/// to have the locale and [`GUEST_LOCALE`] otherwise. Nothing else of `host` is read.
pub(crate) fn guest_base(
    image_env: &[(String, String)],
    host: &EnvVars,
    harness_dir: &Path,
    interaction: InteractionMode,
) -> EnvVars {
    let mut vars: Vec<(OsString, OsString)> = image_env
        .iter()
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
    let image_path = image_env
        .iter()
        .rev()
        .find(|(name, _)| name == "PATH")
        .map(|(_, value)| value.as_str())
        .filter(|path| !path.is_empty())
        .unwrap_or(DEFAULT_GUEST_PATH);
    let mut path = harness_dir.as_os_str().to_owned();
    path.push(":");
    path.push(image_path);
    vars.extend([
        ("HOME".into(), GUEST_HOME.into()),
        ("USER".into(), GUEST_USER.into()),
        ("LOGNAME".into(), GUEST_USER.into()),
        ("SHELL".into(), GUEST_SHELL.into()),
        ("PATH".into(), path),
    ]);
    if interaction == InteractionMode::Tui
        && let Some(term) = host.get("TERM")
    {
        vars.push(("TERM".into(), term.to_owned()));
    }
    // An empty value sets no locale, as the C library reads it, so it does not become one.
    let locales = host.iter().filter(|(name, value)| {
        let name = name.as_encoded_bytes();
        !value.is_empty() && (name == b"LANG" || name.starts_with(b"LC_"))
    });
    for (name, value) in locales {
        let kept = IMAGE_LOCALES
            .iter()
            .any(|locale| value.as_encoded_bytes() == locale.as_bytes());
        let value = if kept {
            value
        } else {
            OsStr::new(GUEST_LOCALE)
        };
        vars.push((name.to_owned(), value.to_owned()));
    }
    EnvVars::from_vars(vars)
}

/// The locales an image is taken to have.
const IMAGE_LOCALES: [&str; 3] = ["C", "POSIX", GUEST_LOCALE];

/// The variables `--env` passes to the guest, each name once, in the order of its last flag.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct FlagEnv(pub Vec<(String, OsString)>);

/// Shows the names only: a value can be a credential.
impl fmt::Debug for FlagEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

/// The variables of `flags`, the last flag of each name deciding: the value written after `=`,
/// else the one `host` has, and nothing for a name `host` does not set. A name the run reserves,
/// as it reserves a name the configuration sets for an agent, that the adapter sets in a guest,
/// or that names the guest's certificate bundle, goes to `problems` instead.
pub(crate) fn flag_env(
    flags: &[EnvFlag],
    host: &EnvVars,
    adapter: Option<&dyn Adapter>,
    problems: &mut Problems,
) -> FlagEnv {
    let mut last: Vec<&EnvFlag> = Vec::new();
    for flag in flags.iter().rev() {
        if !last.iter().any(|kept| kept.name == flag.name) {
            last.push(flag);
        }
    }
    last.reverse();
    let mut passed = Vec::new();
    for flag in last {
        let name = flag.name.as_str();
        if let Some(why) = reserved(name, adapter) {
            problems.add(
                issue(
                    IssueCode::EnvReserved,
                    format!("--env {} is a reserved name: {why}", Untrusted(name)),
                    json!({ "name": name }),
                ),
                [],
            );
            continue;
        }
        let value = match &flag.value {
            Some(value) => OsString::from(value),
            None => match host.get(name) {
                Some(value) => value.to_owned(),
                None => continue,
            },
        };
        passed.push((name.to_owned(), value));
    }
    FlagEnv(passed)
}

/// `settings` without the configured variables a VM run of `backend` replaces with `--env`, and
/// without the secrets only they needed, so the run reads no secret it replaced.
pub(crate) fn with_flag_env(mut settings: RunSettings, backend: &PlannedBackend) -> RunSettings {
    if let Some(vm) = backend.vm() {
        settings.replace_variables(&vm.env.replaced());
    }
    settings
}

impl FlagEnv {
    /// The names passed.
    pub(crate) fn names(&self) -> Vec<&str> {
        self.0.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// The names whose configured variables the flags replace for the whole run: every name passed
    /// but one the host's side of the VM's network reads, such as a proxy, whose configured value
    /// it keeps while the guest gets the flag's.
    pub(crate) fn replaced(&self) -> Vec<&str> {
        self.names()
            .into_iter()
            .filter(|name| !NETWORK_ENV.contains(name))
            .collect()
    }
}

/// Why the run reserves `name` for itself, for the guest's certificate bundle, or for `adapter`'s
/// harness, if it does.
fn reserved(name: &str, adapter: Option<&dyn Adapter>) -> Option<String> {
    if CA_VARIABLES.contains(&name) {
        return Some("set by Pandra to the VM's certificate bundle".to_owned());
    }
    pandra_reserved_env(name).or_else(|| {
        let adapter = adapter?;
        if adapter.env_reserved().contains(&name) || adapter.guest_env().contains(&name) {
            return Some(format!("set by Pandra for {}", adapter.kind()));
        }
        adapter.rules().is_credential_variable(name).then(|| {
            "a target's credential; set it with `pandra config target set --login`".to_owned()
        })
    })
}

#[cfg(test)]
mod tests;
