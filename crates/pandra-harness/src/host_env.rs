//! The host's value of a variable that every run replaces, which a nested invocation cannot read
//! from its own environment.
//!
//! An adapter replaces the variables that place its harness's configuration (`CLAUDE_CONFIG_DIR`
//! for Claude Code) with the run's harness home, and reads the same variables from the host to
//! find the user's login. An agent that runs Pandra again starts it with the parent run's values,
//! so a run passes the host's values on as `PANDRA_HOST_<NAME>`, and every Pandra reads the host
//! through [`host_value`].

use std::ffi::OsStr;

use pandra_fs::EnvVars;
use pandra_protocol::HOST_PREFIX;

/// The variable that carries the host's value of `name` into nested invocations:
/// `PANDRA_HOST_<name>`.
#[must_use]
pub fn host_var_name(name: &str) -> String {
    format!("{HOST_PREFIX}{name}")
}

/// The host's value of `name` in the environment snapshot `env`: what `PANDRA_HOST_<name>` holds
/// when the snapshot has it, which a nested invocation's does (an empty value says the host had
/// none), and `name` itself otherwise.
#[must_use]
pub fn host_value<'a>(env: &'a EnvVars, name: &str) -> Option<&'a OsStr> {
    match env.get(&host_var_name(name)) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env.get(name),
    }
}

/// The host's value of `name`, as [`host_value`] reads it, when it is not empty: for a variable
/// whose harness reads an empty value as unset.
#[must_use]
pub fn non_empty_host_value<'a>(env: &'a EnvVars, name: &str) -> Option<&'a OsStr> {
    host_value(env, name).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    /// A nested invocation's own `CLAUDE_CONFIG_DIR` is the parent run's harness home, so the
    /// host variable wins whenever it is present, an empty one included.
    #[test]
    fn the_host_variable_wins_when_present() {
        let rows = [
            (vec![("CLAUDE_CONFIG_DIR", "/h/c")], Some("/h/c")),
            (vec![], None),
            (
                vec![
                    ("CLAUDE_CONFIG_DIR", "/data/homes/parent"),
                    ("PANDRA_HOST_CLAUDE_CONFIG_DIR", "/h/c"),
                ],
                Some("/h/c"),
            ),
            (
                vec![
                    ("CLAUDE_CONFIG_DIR", "/data/homes/parent"),
                    ("PANDRA_HOST_CLAUDE_CONFIG_DIR", ""),
                ],
                None,
            ),
        ];
        for (vars, want) in rows {
            let env = EnvVars::from_vars(
                vars.iter()
                    .map(|&(name, value)| (OsString::from(name), OsString::from(value))),
            );
            assert_eq!(
                host_value(&env, "CLAUDE_CONFIG_DIR").map(OsStr::to_os_string),
                want.map(OsString::from),
                "{vars:?}"
            );
        }
    }
}
