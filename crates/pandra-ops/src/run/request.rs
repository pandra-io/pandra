//! The invocation settings shared by new runs, resumes, and endpoint sessions.

use std::ffi::OsString;

use pandra_config::{MemberPreload, MemberProfile, RunInputs};
use pandra_harness::managed::ReleaseVersion;
use pandra_protocol::{AddedSource, Backend, Effort, PermissionMode, RunGuildLabel};

use super::VmOptions;

/// Invocation settings that apply to both new and resumed sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// `--permission-mode`, when given.
    pub permission: Option<PermissionMode>,
    /// `--no-hooks`: none of the agent's hooks run.
    pub no_hooks: bool,
    /// The model to request (`--model`), in the harness's own naming, for this invocation only.
    pub model: Option<String>,
    /// The effort level to request (`--effort`), for this invocation only.
    pub effort: Option<Effort>,
    /// The harness's own arguments, those after `--`, for this invocation only.
    pub harness_args: Vec<OsString>,
    /// The managed harness version to run (`--harness-version`), over the configuration's pin.
    pub harness_version: Option<ReleaseVersion>,
    /// The sources of the added instructions (`--instruction-sources`), replacing the
    /// configured list for this invocation; `None` when the flag is not given.
    pub instruction_sources: Option<Vec<AddedSource>>,
    /// The sources of the added skills (`--skill-sources`), as `instruction_sources`.
    pub skill_sources: Option<Vec<AddedSource>>,
    /// The guild member and quest step this run carries out, which its record keeps;
    /// `None` for a run no guild started.
    pub guild: Option<RunGuildLabel>,
    /// The guild profile's values for the member this run runs, applied between the flags and the
    /// configuration.
    pub profile: Option<MemberProfile>,
    /// The `preload-skills` of the guild member this run runs, between the agent's and
    /// `[defaults]`.
    pub member_preload: Option<MemberPreload>,
    /// `--detach`, which a command that repeats the run repeats in place of `--headless`.
    pub detach: bool,
    /// The backend a new run asks for (`--backend`), over the configuration's; a resume keeps
    /// its session's.
    pub backend: Option<Backend>,
    /// The VM's resources (`--cpus`, `--memory`), which only a run on the VM backend takes.
    pub vm: VmOptions,
}

impl RunOptions {
    /// The common configuration inputs, before target and session selection.
    pub(crate) fn config_inputs<'a>(&'a self, identity: &'a str) -> RunInputs<'a> {
        RunInputs {
            identity,
            model: self.model.as_deref(),
            effort: self.effort,
            permission: self.permission,
            no_hooks: self.no_hooks,
            harness_args: &self.harness_args,
            instruction_sources: self.instruction_sources.as_deref(),
            skill_sources: self.skill_sources.as_deref(),
            profile: self.profile.as_ref(),
            member_preload: self.member_preload.as_ref(),
            backend: self.backend,
            ..RunInputs::default()
        }
    }
}
