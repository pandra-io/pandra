//! The options that `pandra run` and `pandra resume` share, read from either form.

use std::ffi::OsString;
use std::path::PathBuf;

use pandra_ops::ReleaseVersion;
use pandra_protocol::{Backend, Effort, PermissionMode};

use super::sources::SourceArgs;
use super::{EventsChoice, HarnessArgs, VmArgs};

/// The options both forms of [`HarnessArgs`] have, borrowed from them; the flags that name an
/// interaction mode are left to [`super::mode::mode_flag`].
pub(crate) struct SharedArgs<'a> {
    pub(super) prompt: Option<&'a str>,
    pub(super) model: &'a Option<String>,
    pub(super) effort: Option<Effort>,
    pub(super) output_schema: &'a Option<PathBuf>,
    pub(super) harness_version: &'a Option<ReleaseVersion>,
    pub(super) sources: &'a SourceArgs,
    pub(super) harness_args: &'a [OsString],
    pub(super) events: Option<EventsChoice>,
    pub(crate) dry_run: bool,
    pub(crate) detach: bool,
    pub(super) permission: Option<PermissionMode>,
    pub(super) no_hooks: bool,
    /// `--backend`, which only `run` takes.
    pub(super) backend: Option<Backend>,
    pub(super) vm: &'a VmArgs,
}

impl<'a> HarnessArgs<'a> {
    /// The options both forms have.
    pub(crate) fn shared(&self) -> SharedArgs<'a> {
        match *self {
            HarnessArgs::Run(args) => SharedArgs {
                prompt: args.prompt.as_deref(),
                model: &args.model,
                effort: args.effort,
                output_schema: &args.output_schema,
                harness_version: &args.harness_version,
                sources: &args.sources,
                harness_args: &args.harness_args,
                events: args.events,
                dry_run: args.dry_run,
                detach: args.detach,
                permission: args.permission_mode,
                no_hooks: args.no_hooks,
                backend: args.backend,
                vm: &args.vm,
            },
            HarnessArgs::Resume(args) => SharedArgs {
                prompt: args.prompt.as_deref(),
                model: &args.model,
                effort: args.effort,
                output_schema: &args.output_schema,
                harness_version: &args.harness_version,
                sources: &args.sources,
                harness_args: &args.harness_args,
                events: args.events,
                dry_run: args.dry_run,
                detach: args.detach,
                permission: args.permission_mode,
                no_hooks: args.no_hooks,
                backend: None,
                vm: &args.vm,
            },
        }
    }
}
