//! The variables only builds with failure points read: the failure points a test names and the
//! stand-ins of the release bucket, the keychain, the MCP Registry, the VM, and harness programs.

use std::collections::HashSet;

use pandra_fs::EnvVars;
use pandra_ops::{ContextOptions, Failpoint, OpError};

/// The variable that names the failure points of a test build, separated by commas.
const FAILPOINTS: &str = "PANDRA_FAILPOINTS";

/// The release bucket harness downloads come from in tests; only builds with failure points read
/// it, so a release always downloads from the vendor.
const TEST_HARNESS_RELEASES: &str = "PANDRA_TEST_HARNESS_RELEASES";

/// The MCP Registry that stands in for the default one in tests; only builds with failure points
/// read it, so a release always uses the real registry.
const TEST_MCP_REGISTRY: &str = "PANDRA_TEST_MCP_REGISTRY";

/// The program that stands in for macOS's `security` as the keychain in tests; only builds with
/// failure points read it, and without it they have no keychain, so a test never reaches the real
/// one.
const TEST_KEYCHAIN_PROGRAM: &str = "PANDRA_TEST_KEYCHAIN_PROGRAM";

/// The directory of the test guest that stands in for a run's VM in tests; only builds with
/// failure points read it, so a release never runs a test guest.
const TEST_GUEST: &str = "PANDRA_TEST_GUEST";

/// The flag that has a harness's `--version` probe read its program as a test's version fixture
/// instead of running it; only builds with failure points read it, so a release always runs the
/// program.
const TEST_HARNESS_VERSION_PROBE_FILES: &str = "PANDRA_TEST_HARNESS_VERSION_PROBE_FILES";

/// The URL a test variable of builds with failure points names.
fn test_url(env_vars: &EnvVars, name: &str) -> Option<String> {
    env_vars
        .get(name)
        .map(|base| base.to_string_lossy().into_owned())
}

/// Sets the stand-ins that the test variables of builds with failure points name: the release
/// bucket, the keychain's program, the MCP Registry, the test guest, and the version fixtures of
/// harness programs.
///
/// # Errors
///
/// `usage_error` when the flag of the version fixtures is not a boolean.
pub(super) fn stand_ins(env_vars: &EnvVars, options: &mut ContextOptions) -> Result<(), OpError> {
    options.harness_releases_base = test_url(env_vars, TEST_HARNESS_RELEASES);
    options.keychain_program = env_vars
        .get(TEST_KEYCHAIN_PROGRAM)
        .map(std::path::PathBuf::from);
    options.mcp_registry_base = test_url(env_vars, TEST_MCP_REGISTRY);
    options.test_guest = env_vars
        .get(TEST_GUEST)
        .map(|dir| pandra_ops::testing::test_guest(std::path::Path::new(dir)));
    options.harness_version_probe_files =
        env_vars.flag(TEST_HARNESS_VERSION_PROBE_FILES)? == Some(true);
    Ok(())
}

/// The failure points `PANDRA_FAILPOINTS` names in `env_vars`, separated by commas.
///
/// # Errors
///
/// A usage error for a name that names no failure point, so that a test that misspells one fails
/// instead of passing without the crash it means to cause.
pub(super) fn failpoints(env_vars: &EnvVars) -> Result<HashSet<Failpoint>, OpError> {
    let Some(names) = env_vars.get(FAILPOINTS) else {
        return Ok(HashSet::new());
    };
    names
        .to_str()
        .ok_or_else(|| OpError::usage(format!("{FAILPOINTS} is not UTF-8")))?
        .split(',')
        .filter(|name| !name.is_empty())
        .map(|name| {
            name.parse()
                .map_err(|error| OpError::usage(format!("{FAILPOINTS}: {error}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pandra_protocol::ErrorCode;

    use super::*;

    #[test]
    fn failpoints_are_read_by_name() {
        let env = |value: &str| EnvVars::from_vars([(FAILPOINTS.into(), value.into())]);
        assert_eq!(
            failpoints(&EnvVars::from_vars([])).expect("none named"),
            HashSet::new()
        );
        assert_eq!(
            failpoints(&env("after_session_record,,after_removal_intent")).expect("known names"),
            HashSet::from([Failpoint::AfterSessionRecord, Failpoint::AfterRemovalIntent])
        );
        let error =
            failpoints(&env("after_removal_intent,after_lunch")).expect_err("a misspelled name");
        assert_eq!(error.code(), ErrorCode::UsageError);
    }
}
