//! Preparing a run's harness: the package's assets as a generation of its agent environment,
//! then, for one session, its harness home and the launch, up to a harness that reported it is
//! ready as the run asked.
//!
//! Package content reaches the disk only as a generation, which is complete or absent and
//! read-only, and as the entries the adapter generates in the session's home, which are checked
//! and replaced without following anything the agent planted there.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _};

use pandra_backend::BackendError;
use pandra_config::{RunSettings, SetBy};
use pandra_fs::{FsError, error_chain};
use pandra_harness::{
    Adapter, ConversationStart, FailureKind, HomeEntry, HostFile, PrepareError, PrepareInput,
    SignIn, prepare_skills,
};
use pandra_package::{Digest, Escaped, Package, PackagePath, Tree, Untrusted};
use pandra_protocol::{ErrorCode, Origin};
use pandra_state::{
    EffectiveConfig, EnvironmentRef, Environments, Generation, SessionRecord, environment_id,
};
use serde_json::{Value, json};

use super::Run;
use super::added::Added;
use super::driver::{DriveError, DriverLimits, FailureSteps};
use super::dry_run::origin;
use super::hooks::{hooks_off, mark_hooks_off, run_hooks};
use super::mcp::BUNDLES;
use super::plan::RunPlan;
use super::skill_report::SkillSet;
use crate::approval::SkillNamespaces;
use crate::skill::{PandraSkill, wants_pandra_skill};
use crate::{Context, OpError, Remediation};

mod launch;
mod setup;

use crate::vm::ReadyAssets;

pub(crate) use launch::{Started, launch_session, start_harness};

/// What a run launches its harness from: its plan, and the assets prepared for it.
#[derive(Debug)]
pub(crate) struct PreparedRun<'a> {
    /// The plan the assets were prepared from.
    pub(crate) plan: &'a RunPlan,
    /// The assets: their generation, home entries, and whether they hold Pandra's own skill,
    /// which the run records.
    pub(crate) assets: PreparedEnvironment,
    /// The skills installed for the run, which its end reports.
    pub(crate) skill_set: SkillSet,
    /// The parts of a VM run's VM, once they are there; `None` for a host run.
    pub(crate) vm: Option<ReadyAssets>,
}

impl PreparedRun<'_> {
    /// The environment and generation a session launching from these assets records.
    pub(crate) fn environment(&self) -> EnvironmentRef {
        EnvironmentRef {
            environment: self.assets.generation.environment.clone(),
            generation: self.assets.generation.digest,
        }
    }

    /// Records the effective configuration and added assets in one write, preserving the
    /// first launch's instructions when this harness keeps them on resume, and hands the run the
    /// skills installed for it.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    pub(crate) fn record(
        &self,
        run: &mut Run,
        resumed: Option<&SessionRecord>,
    ) -> Result<(), OpError> {
        let added = match resumed {
            Some(session) => self
                .plan
                .added
                .resumed_record(self.plan.harness.adapter, session),
            None => self.plan.added.record(Vec::new()),
        };
        run.set_skill_set(self.skill_set.clone());
        run.set_effective(self.effective(), self.assets.pandra_skill, added)
    }

    /// The effective configuration stored in this run's record.
    fn effective(&self) -> EffectiveConfig {
        let plan = self.plan;
        EffectiveConfig {
            harness: Some(plan.harness.adapter.kind()),
            harness_path: Some(plan.harness.path.to_string_lossy().into_owned()),
            harness_version: Some(plan.harness.version.to_string()),
            permission_mode: Some(plan.permission),
            model: plan.model.clone(),
            effort: plan.effort.map(|effort| effort.to_string()),
            provider: plan.provider.clone(),
            // The arguments themselves are never recorded, only how many were given after `--`;
            // the target's own are part of its configuration.
            harness_args: u32::try_from(
                plan.settings
                    .harness_args
                    .iter()
                    .filter(|arg| arg.origin == SetBy::Flag("--"))
                    .count(),
            )
            .unwrap_or(u32::MAX),
            output_schema_sha256: plan
                .output_schema
                .as_ref()
                .map(|planned| planned.schema.sha256.clone()),
            environment: Some(self.assets.generation.environment.to_string()),
            generation: Some(self.assets.generation.digest.to_string()),
            mcp_configurations: plan
                .mcp
                .servers
                .iter()
                .map(|server| (server.name.as_str().to_owned(), server.mcp_use()))
                .collect(),
        }
    }
}

/// Prepares the assets of `plan`'s package for its harness, with Pandra's skill when the run's
/// place among nested runs allows it, as [`prepare_environment`] does.
///
/// # Errors
///
/// As [`prepare_environment`].
pub(crate) fn prepare_assets<'a>(
    cx: &Context,
    plan: &'a RunPlan,
) -> Result<PreparedRun<'a>, OpError> {
    let package = plan.agent.package();
    hooks_off(cx, plan);
    let skill = wants_pandra_skill(&package.manifest().skills);
    let assets = prepare_environment(
        cx,
        package,
        plan.agent.digest(),
        plan.harness.adapter,
        &plan.settings,
        skill,
        &plan.added,
    )?;
    let skill_set = SkillSet::of_run(cx, plan, skill);
    Ok(PreparedRun {
        plan,
        assets,
        skill_set,
        vm: None,
    })
}

/// What preparing a package's assets made: the generation of its agent environment and the
/// home entries, the same for a run and for `sync`.
#[derive(Debug)]
pub(crate) struct PreparedEnvironment {
    /// The generation of the agent environment that holds the assets.
    pub(crate) generation: Generation,
    /// The entries the adapter generates in each harness home of the environment.
    pub(crate) home: Vec<HomeEntry>,
    /// Whether the assets hold Pandra's own skill.
    pub(crate) pandra_skill: PandraSkill,
}

/// Prepares the assets of `package` (whose digest is `digest`) for `adapter`'s harness under
/// `settings`: the skills without what would run commands or add servers the definition does not
/// declare, the Pandra-level skills of `added` in place of the package's skills of their names,
/// Pandra's skill when `skill` says so, the instructions with `added`'s text, the adapter's files,
/// each bundled server's files, and the generation of the agent environment that holds them,
/// written unless it exists. A run and `sync` both prepare through this, so a run finds the
/// environment `sync` prepared.
///
/// # Errors
///
/// `package_invalid` when the package's content cannot be prepared for the harness, such as a
/// skill whose hooks cannot be removed safely, and `io_error` when the generation cannot be
/// written.
pub(crate) fn prepare_environment(
    cx: &Context,
    package: &Package,
    digest: Digest,
    adapter: &dyn Adapter,
    settings: &RunSettings,
    skill: PandraSkill,
    added: &Added,
) -> Result<PreparedEnvironment, OpError> {
    let namespaces = SkillNamespaces::from_manifest(package.manifest());
    let mut skills =
        prepare_skills(package).map_err(|error| preparation_failed(&error, &namespaces))?;
    for skill in &added.skills {
        skills.add_skill(skill);
    }
    skill.add_to(&mut skills);
    let harness_settings: BTreeMap<String, Value> = settings
        .harness_settings
        .iter()
        .map(|(key, value)| (key.clone(), value.value.clone()))
        .collect();
    let features = feature_names(settings);
    let mut preparation = adapter
        .prepare(&PrepareInput {
            package,
            skills: &skills,
            harness_settings: &harness_settings,
            features: &features,
            instructions: added.instructions(package, settings.instructions_mode.value),
            hooks: run_hooks(package, settings),
        })
        .map_err(|error| preparation_failed(&error, &namespaces))?;
    add_bundles(package, &mut preparation.generation);
    let mut identity = preparation.settings;
    skill.mark(&mut identity);
    added.mark(&mut identity);
    mark_hooks_off(package, settings, &mut identity);
    let id = environment_id(&digest, adapter.kind(), &identity);
    // What the identity hashes, for people looking into the environment's directory.
    let inputs = json!({
        "harness": adapter.kind().as_str(),
        "package": digest.to_string(),
        "settings": identity,
    });
    let generation =
        Environments::open(cx.dirs())?.ensure_generation(&id, &inputs, &preparation.generation)?;
    Ok(PreparedEnvironment {
        generation,
        home: preparation.home,
        pandra_skill: skill,
    })
}

/// Adds the files of each bundled server of `package` to `generation` under `mcp/<name>/`, where
/// the launch runs them from, sharing their bytes with the package.
fn add_bundles(package: &Package, generation: &mut Tree) {
    for (name, server) in &package.manifest().mcp_servers {
        if server.bundle.is_none() {
            continue;
        }
        let dir = format!("{BUNDLES}/{name}");
        for (path, node) in package.tree().subtree(&dir).iter() {
            let path = PackagePath::try_new(&format!("{dir}/{path}"))
                .expect("a package path below a server's directory is one");
            generation
                .insert_node(path, node)
                .expect("no adapter writes below mcp/ in a generation");
        }
    }
}

/// The driver's limits of a run: the production ones, with the limit and the settle of the wait
/// for background work a test asked for.
pub(super) fn driver_limits(cx: &Context) -> DriverLimits {
    let limits = DriverLimits::PRODUCTION;
    #[cfg(feature = "failpoints")]
    let limits = DriverLimits {
        background_idle: cx.background_wait().unwrap_or(limits.background_idle),
        follow_settle: cx.background_settle().unwrap_or(limits.follow_settle),
        ..limits
    };
    let _ = cx;
    limits
}

/// The error a run of `plan` reports for `failure` while `conversation` runs: a conversation
/// the harness no longer has, on a resume, is `session_unavailable` with the step that starts a
/// new session of the agent; anything else is the failure's own error.
pub(super) fn harness_error(
    failure: DriveError,
    plan: &RunPlan,
    conversation: &ConversationStart,
    sign_in: Option<SignIn>,
) -> OpError {
    if let (Some(FailureKind::ConversationNotFound), ConversationStart::Resume { session, .. }) =
        (failure.failure_kind(), conversation)
    {
        return OpError::new(
            ErrorCode::SessionUnavailable,
            format!(
                "the harness no longer has the conversation of session {session}, so the session cannot be resumed"
            ),
        )
        .with_origin(Origin::Harness)
        .with_details(json!({ "session_id": session }))
        .with_remediation(new_session_step(plan));
    }
    let provider_mismatch = failure.failure_kind() == Some(FailureKind::ProviderMismatch);
    let error = failure.into_op_error(&failure_steps(plan, sign_in));
    if provider_mismatch {
        error.with_remediation(new_session_step(plan))
    } else {
        error
    }
}

/// What the steps of a failed run of `plan` are built from, with `sign_in` as the way to sign in,
/// the adapter's when the harness said none.
pub(super) fn failure_steps(plan: &RunPlan, sign_in: Option<SignIn>) -> FailureSteps<'_> {
    FailureSteps {
        pinned: &plan.pinned,
        permission: plan.permission,
        sign_in: sign_in.unwrap_or_else(|| plan.harness.adapter.sign_in()),
        login: &plan.login_steps,
        model_origin: plan
            .settings
            .model
            .as_ref()
            .map(|model| origin(&model.origin)),
        auto_needs: plan.harness.adapter.auto_mode_needs(),
    }
}

/// The step that starts a new session of the plan's agent, for a session that cannot go on.
fn new_session_step(plan: &RunPlan) -> Remediation {
    Remediation {
        command: plan
            .pinned
            .new_session(&plan.agent.run_reference(), plan.backend.kind()),
        needs_user: false,
        description: "start a new session of the same agent".to_owned(),
    }
}

/// The contents of the host files an adapter asked for, by their ID, each read up to its limit;
/// a file that does not exist is absent.
pub(crate) fn read_host_files(
    files: &[HostFile],
) -> Result<BTreeMap<&'static str, Vec<u8>>, OpError> {
    let mut contents = BTreeMap::new();
    for file in files {
        let failed = |source| FsError::Io {
            operation: "read the host file",
            path: file.path.clone(),
            source,
        };
        let opened = match File::open(&file.path) {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error).into()),
        };
        let mut bytes = Vec::new();
        opened
            .take(file.max_bytes)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        contents.insert(file.id, bytes);
    }
    Ok(contents)
}

/// The error for package content that cannot be prepared for the harness.
pub(crate) fn preparation_failed(error: &PrepareError, namespaces: &SkillNamespaces) -> OpError {
    let (skill, reason) = match error {
        PrepareError::Skill { skill, source } => (skill, error_chain(source)),
        PrepareError::Path { skill, source } => (skill, error_chain(source)),
    };
    OpError::new(
        ErrorCode::PackageInvalid,
        format!(
            "skill {} cannot be prepared for the harness: {reason}",
            Untrusted(namespaces.shown(skill.as_str())),
        ),
    )
}

/// The error for a harness, or a quest's script, that cannot be launched, with the file or
/// program involved.
pub(crate) fn launch_failed(error: &BackendError) -> OpError {
    let text = error_chain(error);
    let message = match error {
        BackendError::LaunchFile { path, .. }
        | BackendError::Spawn { program: path, .. }
        | BackendError::HomeJson { path, .. } => {
            format!("{}: {text}", Escaped(path.display()))
        }
        _ => text,
    };
    OpError::new(ErrorCode::LaunchFailed, message)
}

/// The target's `harness-features`, Pandra's names.
fn feature_names(settings: &RunSettings) -> Vec<String> {
    settings
        .harness_features
        .iter()
        .map(|feature| feature.value.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pandra_test_support::TempDir;

    use super::*;

    /// The driver's limits of a run, which a test's context can change.
    #[cfg(feature = "failpoints")]
    mod limits {
        use std::path::PathBuf;
        use std::sync::Arc;
        use std::time::{Duration, SystemTime};

        use pandra_fs::{Clock, EnvVars};
        use pandra_test_support::TempDir;

        use super::super::*;
        use crate::{ContextOptions, ContextParts};

        #[derive(Debug)]
        struct FixedClock;

        impl Clock for FixedClock {
            fn now(&self) -> SystemTime {
                SystemTime::UNIX_EPOCH
            }
        }

        /// A run's driver takes the production limits, and in a test's context the limit and the
        /// settle of the wait for background work that the test asked for, each in its own field.
        #[test]
        fn the_driver_s_limits_take_the_wait_s_limit_and_settle_a_test_asks_for() {
            let asked = ContextOptions {
                background_wait: Some(Duration::from_secs(7)),
                background_settle: Some(Duration::from_millis(3)),
                ..ContextOptions::default()
            };
            let both = DriverLimits {
                background_idle: Duration::from_secs(7),
                follow_settle: Duration::from_millis(3),
                ..DriverLimits::PRODUCTION
            };
            for (name, options, limits) in [
                (
                    "none asked for",
                    ContextOptions::default(),
                    DriverLimits::PRODUCTION,
                ),
                ("both asked for", asked, both),
            ] {
                let home = TempDir::new();
                let cx = Context::new(ContextParts {
                    env_vars: EnvVars::from_vars([("HOME".into(), home.path().into())]),
                    current_dir: home.path().to_owned(),
                    pandra_bin: PathBuf::from("/usr/bin/pandra"),
                    clock: Arc::new(FixedClock),
                    options,
                })
                .expect("a context");

                assert_eq!(driver_limits(&cx), limits, "{name}");
            }
        }
    }

    #[test]
    fn host_files_are_bounded() {
        let temp = TempDir::new();
        let settings = temp.path().join("settings.json");
        fs::write(&settings, "0123456789").expect("write the host file");
        let files = [
            HostFile {
                id: "settings",
                path: settings,
                max_bytes: 4,
            },
            HostFile {
                id: "absent",
                path: temp.path().join("absent.json"),
                max_bytes: 4,
            },
        ];

        let contents = read_host_files(&files).expect("read");

        assert_eq!(
            contents,
            BTreeMap::from([("settings", b"0123".to_vec())]),
            "cut at its limit, and the missing file absent"
        );
    }
}
