//! The plan of a run on the VM backend: what the preflight checks without starting anything, the
//! Linux build of the harness the guest runs, and the VM's CPUs and memory.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use pandra_config::{HarnessDownloads, Resolved, RunSettings, SetBy, VmSettings};
use pandra_harness::managed::{
    ManagedHarnesses, Platform, ReleaseVersion, Selected, release_version,
};
use pandra_harness::{Adapter, GuestLogin};
use pandra_package::{Escaped, Execution, RegistryType};
use pandra_protocol::{
    CommandLine, Issue, IssueCode, MemorySize, NetworkPreset, OciReference, Reference,
};
use pandra_state::SessionRecord;
use pandra_vm::{HostLimits, UnsupportedReason, VmError};
use serde_json::json;

use crate::policy::session_approvals;
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};
use crate::remedy::pandra_command;
use crate::run::installation::{
    self, Chosen, HarnessPlan, Local, Selection, linux_entry, managed_version_check, read_version,
};
use crate::run::mcp::{McpPlan, PlannedExecution, PlannedServer};
use crate::run::plan::{PlannedHarness, PreflightMode};
use crate::run::vm::env::{FlagEnv, flag_env};
use crate::run::vm::login::{host_program, plan_login};
use crate::run::vm::network::{
    NetworkInputs, NetworkPlan, model_origin, network_plan, plan_network,
};
use crate::run::{PlannedWorkspace, VmOptions};
use crate::vm::{HarnessVersionBy, VmAssets, listed_assets_missing, vm_assets_missing};
use crate::{Context, OpError, Remediation};

use shares::check_shares;

/// The longest image reference a session records, which bounds the session record's `image`.
pub(crate) const MAX_IMAGE_REFERENCE_BYTES: usize = 512;

/// The most CPUs a VM gets by default.
const DEFAULT_CPUS: u32 = 4;

/// The most memory a VM gets by default, in MiB: 4 GiB.
const DEFAULT_MEMORY_MIB: u64 = 4 << 10;

/// What [`plan_vm`] plans from.
pub(crate) struct VmPlanInput<'a> {
    pub settings: &'a RunSettings,
    /// `--cpus` and `--memory`.
    pub options: &'a VmOptions,
    /// The harness, when the checks found one.
    pub harness: Option<&'a PlannedHarness>,
    /// The version the guest runs, when it is known: the flag's or the pin's, else the version
    /// [`plan_vm_harness`] read.
    pub harness_version: Option<(&'a ReleaseVersion, HarnessVersionBy)>,
    /// The workspace, when it was planned.
    pub workspace: Option<&'a PlannedWorkspace>,
    pub mcp: &'a McpPlan,
    /// The session a resume continues, whose disk exists.
    pub resumed: Option<&'a SessionRecord>,
    /// The `pandra sync ... --backend vm` that fetches what the run needs.
    pub sync: CommandLine,
}

/// A run's VM, as the preflight planned it.
#[derive(Debug, Clone)]
pub(crate) struct VmPlan {
    pub assets: VmAssets,
    pub resources: Resources,
    /// The repository's common Git directory of a workspace that is a linked worktree, which the
    /// guest needs to use the worktree.
    pub git_dir: Option<PathBuf>,
    /// The image the new session's disk is made from, as written, with where it was set; `None`
    /// on a resume.
    pub image: Option<Resolved<String>>,
    /// The network rules and the published ports.
    pub network: NetworkPlan,
    /// What the planning of the network found wrong with it, also among the run's problems.
    pub network_issues: Vec<Issue>,
    /// The network of each preset wider than the run's, or why it cannot be planned.
    pub wider: Vec<(NetworkPreset, Result<NetworkPlan, OpError>)>,
    /// The host's login the guest uses through a placeholder, as the adapter describes it;
    /// `None` with a target credential, or when the host has no login the guest can use.
    pub login: Option<GuestLogin>,
    /// The harness's program on the host, which reads the login's token and whose sign-in a
    /// step runs; the run itself starts the Linux build in the guest.
    pub host_program: PathBuf,
    /// The variables `--env` passes to the guest.
    pub env: FlagEnv,
}

/// The CPUs and memory of a VM, each with where it was set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resources {
    pub cpus: u32,
    pub memory: MemorySize,
    pub cpus_origin: SetBy,
    pub memory_origin: SetBy,
}

/// A CPU count or a memory size outside what the host allows; `given` says where it was set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResourceOutOfRange {
    Cpus {
        given: String,
        min: u32,
        max: u32,
    },
    Memory {
        given: String,
        min: MemorySize,
        max: MemorySize,
    },
}

impl fmt::Display for ResourceOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpus { given, min, max } => write!(
                f,
                "{given} is outside what this host allows ({min} to {max} CPUs)"
            ),
            Self::Memory { given, min, max } => {
                write!(
                    f,
                    "{given} is outside what this host allows ({min} to {max})"
                )
            }
        }
    }
}

/// The CPUs and memory of a VM on a host with `limits`: the flag's value, else the
/// configuration's, else `min(4, the host's cores)` and `min(4 GiB, half the host's memory)`.
///
/// # Errors
///
/// [`ResourceOutOfRange`] for a given value outside the host's range.
pub(crate) fn resources(
    options: &VmOptions,
    settings: &VmSettings,
    limits: &HostLimits,
) -> Result<Resources, ResourceOutOfRange> {
    const MIB: u64 = 1 << 20;
    let (default_cpus, default_memory) = limits.clamp(
        DEFAULT_CPUS.min(limits.host_cpus),
        (DEFAULT_MEMORY_MIB * MIB).min(limits.host_memory_bytes / 2),
    );
    let (cpus, cpus_origin) = match (options.cpus, &settings.cpus) {
        (Some(cpus), _) => (cpus, SetBy::Flag("--cpus")),
        (None, Some(set)) => (set.value, set.origin.clone()),
        (None, None) => (default_cpus, SetBy::Default),
    };
    if cpus_origin != SetBy::Default && !limits.cpus.contains(&cpus) {
        return Err(ResourceOutOfRange::Cpus {
            given: given(&cpus_origin, "cpus", &cpus.to_string()),
            min: *limits.cpus.start(),
            max: *limits.cpus.end(),
        });
    }
    // Every byte count is at most the largest size in MiB.
    let whole_mib =
        |mib: u64| MemorySize::try_from_mib(mib.max(1)).expect("a u64 of bytes is a size in MiB");
    let (memory, memory_origin) = match (options.memory, &settings.memory) {
        (Some(memory), _) => (memory, SetBy::Flag("--memory")),
        (None, Some(set)) => (set.value, set.origin.clone()),
        (None, None) => (whole_mib(default_memory / MIB), SetBy::Default),
    };
    if memory_origin != SetBy::Default && !limits.memory_bytes.contains(&memory.as_bytes()) {
        return Err(ResourceOutOfRange::Memory {
            given: given(&memory_origin, "memory", &format!("\"{memory}\"")),
            min: whole_mib(limits.memory_bytes.start().div_ceil(MIB)),
            max: whole_mib(limits.memory_bytes.end() / MIB),
        });
    }
    Ok(Resources {
        cpus,
        memory,
        cpus_origin,
        memory_origin,
    })
}

/// Where a resource's value was set, as a message names it: `--cpus 64` for the flag, `cpus = 64
/// (<file>:<line>)` for the configuration.
fn given(origin: &SetBy, key: &str, value: &str) -> String {
    match origin {
        SetBy::Flag(flag) => format!("{flag} {}", value.trim_matches('"')),
        SetBy::File(at) | SetBy::Agent { at, .. } | SetBy::Defaults(at) => format!(
            "{key} = {value} ({}:{})",
            Escaped(at.file.display()),
            at.line
        ),
        _ => format!("{key} = {value}"),
    }
}

/// Whether this host can run a VM, and the CPUs and memory it allows.
enum Support {
    Ready(HostLimits),
    /// It can, once the binary is signed with the entitlement.
    Unsigned(HostLimits, PathBuf),
    Unsupported(UnsupportedReason),
}

/// What [`Support`] this host gives; a test's guest stands for the machine.
fn support(cx: &Context) -> Support {
    #[cfg(feature = "failpoints")]
    if let Some(guest) = cx.test_guest() {
        return Support::Ready(guest.limits.clone());
    }
    let _ = cx;
    let unsigned = match pandra_vm::check_supported() {
        Ok(()) => None,
        Err(VmError::EntitlementMissing { binary }) => Some(binary),
        Err(error) => return Support::Unsupported(unsupported_reason(&error)),
    };
    match (pandra_vm::host_limits(), unsigned) {
        (Ok(limits), None) => Support::Ready(limits),
        (Ok(limits), Some(binary)) => Support::Unsigned(limits, binary),
        (Err(error), _) => Support::Unsupported(unsupported_reason(&error)),
    }
}

fn unsupported_reason(error: &VmError) -> UnsupportedReason {
    match error {
        VmError::Unsupported { reason } => *reason,
        _ => UnsupportedReason::VirtualizationUnavailable,
    }
}

/// What stops every VM run of this machine and binary, before anything is read for it: a
/// machine that cannot run a VM (`backend_unsupported`, with `host`'s step, or none on the resume
/// of `resumed`), and a binary without the entitlement; empty when none applies.
pub(crate) fn vm_start_problems(
    cx: &Context,
    resumed: Option<&SessionRecord>,
    host: impl FnOnce() -> Option<Remediation>,
) -> Problems {
    let mut problems = Problems::default();
    match support(cx) {
        Support::Unsupported(reason) => {
            problems.add(backend_unsupported(reason, resumed), host());
            return problems;
        }
        Support::Unsigned(_, binary) => problems.add(entitlement_missing(&binary), []),
        Support::Ready(_) => {}
    }
    problems
}

/// What a listing reports of an agent whose `settings` select the VM, by the run's own checks:
/// what [`vm_start_problems`] finds, else an image that is not one and each VM part a run in the
/// current network mode and under `downloads` cannot have, the harness's Linux build at
/// `version`, the one the configuration pins or the host's managed installation has; a version
/// only a program's start prints is left to the run; and what the run's network plan refuses of
/// `settings` and `servers`, the package's servers as the listing planned them.
pub(crate) fn listed_vm_problems(
    cx: &Context,
    (settings, downloads): (&RunSettings, HarnessDownloads),
    version: Option<ReleaseVersion>,
    servers: &[PlannedServer],
) -> Vec<Issue> {
    let start = vm_start_problems(cx, None, || None);
    if !start.is_empty() {
        return start.into_issues();
    }
    if settings.harness().is_none() {
        return Vec::new();
    }
    let mut problems = Problems::default();
    let image = run_image(settings);
    let assets = vm_assets(
        settings,
        Some(&image),
        (version, HarnessVersionBy::Selection),
        // The listing shows no steps.
        pandra_command(cx, ["sync".to_owned()]),
        &mut problems,
    );
    // The run's own network planning, with the servers the listing planned and no flags.
    let preset = settings
        .policy
        .network
        .as_ref()
        .map_or_else(NetworkPreset::default, |network| network.value);
    let model = model_origin(settings);
    let host = crate::run::vm::egress::planned_host_addrs(cx, &mut problems);
    // The run's own planning of the login, which reads only bounded host files; a file that
    // cannot be read is reported as the run would refuse it.
    let adapter = settings.harness().and_then(crate::harness::adapter_for);
    let login = match adapter
        .map(|adapter| plan_login(cx, adapter, settings, provider(settings), &mut problems))
    {
        Some(Ok(login)) => login,
        Some(Err(error)) => {
            problems.add(
                issue(IssueCode::IoError, error.message().to_owned(), json!({})),
                [],
            );
            None
        }
        None => None,
    };
    network_plan(
        &NetworkInputs {
            preset,
            settings,
            model_origin: model.as_deref(),
            login: login.as_ref(),
            servers,
            flag_hosts: &[],
            flag_ports: &[],
            approved_hosts: &[],
            host_addrs: &host,
        },
        &mut problems,
    );
    let mut issues = problems.into_issues();
    issues.extend(listed_assets_missing(cx, &assets, downloads));
    issues
}

/// The `backend_unsupported` issue for `reason`; `resumed` names the session a resume continues.
pub(crate) fn backend_unsupported(
    reason: UnsupportedReason,
    resumed: Option<&SessionRecord>,
) -> Issue {
    let session = resumed.map_or_else(String::new, |record| {
        format!(
            "; session {} was created on the vm backend",
            record.id.short()
        )
    });
    issue(
        IssueCode::BackendUnsupported,
        format!("the vm backend needs macOS 13 or later on Apple Silicon: {reason}{session}"),
        json!({ "reason": reason.as_str() }),
    )
}

/// The step that runs a run on the host instead; a resume keeps its session's backend.
pub(crate) fn host_step() -> PinnedStep {
    PinnedStep {
        change: PinnedChange::Host,
        needs_user: false,
        description: "run on the host".to_owned(),
    }
}

/// Adds `issue` with the step that runs a run on the host, or with none on the resume of
/// `resumed`; a rerun on the VM meets it again.
fn add_host_problem(
    problems: &mut Problems,
    issue: Issue,
    resumed: Option<&SessionRecord>,
    step: PinnedStep,
) {
    problems.omit_rerun();
    if resumed.is_some() {
        problems.add(issue, []);
    } else {
        problems.add_pinned(issue, vec![step]);
    }
}

/// Plans the VM of a run whose backend is `vm`, adding what stops it to `problems` in the order
/// the preflight lists them, and what its start would fetch to `at_start`; writes nothing, takes
/// no lock, and starts nothing. `None` when this host cannot run a VM, after its one problem.
///
/// # Errors
///
/// `usage_error` for a CPU count or a memory size outside the host's range, and for a resume the
/// errors of reading the approvals of its disk: `record_invalid` for a policy that is not a record
/// or an entry that is not a destination, and `io_error`.
pub(crate) fn plan_vm(
    cx: &Context,
    input: &VmPlanInput<'_>,
    problems: &mut Problems,
    at_start: &mut Vec<String>,
) -> Result<Option<VmPlan>, OpError> {
    let resumed = input.resumed;
    let limits = match support(cx) {
        Support::Ready(limits) => limits,
        Support::Unsigned(limits, binary) => {
            problems.add(entitlement_missing(&binary), []);
            problems.omit_rerun();
            limits
        }
        Support::Unsupported(reason) => {
            add_host_problem(
                problems,
                backend_unsupported(reason, resumed),
                resumed,
                host_step(),
            );
            return Ok(None);
        }
    };
    let git_dir = check_shares(cx, input, problems);
    for server in &input.mcp.servers {
        if let PlannedExecution::Method(Execution::Package(package)) = &server.execution
            && *package.registry_type() == RegistryType::Oci
        {
            let issue = issue(
                IssueCode::VmServerUnsupported,
                format!(
                    "MCP server {} is distributed as an OCI image, which needs a container runtime the VM does not have",
                    server.name
                ),
                json!({ "server": server.name.as_str() }),
            );
            // The package chose the server that leaves the VM, so leaving it is the user's call.
            let step = PinnedStep {
                needs_user: true,
                ..host_step()
            };
            add_host_problem(problems, issue, resumed, step);
        }
    }
    // A resume keeps the image its session's disk was made from.
    let image = resumed.is_none().then(|| run_image(input.settings));
    let version = match input.harness_version {
        Some((version, by)) => (Some(version.clone()), by),
        None => (None, HarnessVersionBy::Selection),
    };
    let assets = vm_assets(
        input.settings,
        image.as_ref(),
        version,
        input.sync.clone(),
        problems,
    );
    let kind = assets.harness;
    if let Some(harness) = input.harness {
        let missing = vm_assets_missing(cx, &assets);
        for (issue, steps) in missing.blocking {
            problems.add(issue, steps);
        }
        at_start.extend(missing.at_start);
        if assets.harness_version.is_none() {
            at_start.push(format!(
                "the Linux build of {} at the version of the host's {}",
                kind.as_str(),
                harness.adapter.program_name()
            ));
        }
    }
    let resources = resources(input.options, &input.settings.vm, &limits)
        .map_err(|error| OpError::usage(error.to_string()))?;
    let adapter = input.harness.map(|planned| planned.adapter).or_else(|| {
        input
            .settings
            .harness()
            .and_then(crate::harness::adapter_for)
    });
    let login = match adapter {
        Some(adapter) => plan_login(
            cx,
            adapter,
            input.settings,
            provider(input.settings),
            problems,
        )?,
        None => None,
    };
    let env = flag_env(&input.options.env, cx.env_vars(), adapter, problems);
    let approvals = session_approvals(cx, resumed)?;
    let networks = plan_network(cx, input, (login.as_ref(), &approvals), problems);
    Ok(Some(VmPlan {
        assets,
        resources,
        git_dir,
        image,
        network: networks.plan,
        network_issues: networks.issues,
        wider: networks.wider,
        login,
        host_program: adapter.map_or_else(PathBuf::new, |adapter| host_program(cx, adapter)),
        env,
    }))
}

/// The run's model provider, as the run plans it: the one `settings` resolved.
fn provider(settings: &RunSettings) -> Option<&str> {
    settings
        .provider
        .as_ref()
        .map(|provider| provider.value.as_str())
}

/// The image a new VM disk of `settings` is made from: the configured one, else the pinned base.
fn run_image(settings: &RunSettings) -> Resolved<String> {
    settings.vm.image.clone().unwrap_or_else(|| Resolved {
        value: pandra_vm::pins().base_image.to_owned(),
        origin: SetBy::Default,
    })
}

/// The VM parts a run of `settings` needs, made from `image` (none on a resume) with the harness
/// at `version`; the problem of an image that is not a reference goes to `problems`. A run and a
/// listing both build them here, so the listing reports by the parts the run uses.
fn vm_assets(
    settings: &RunSettings,
    image: Option<&Resolved<String>>,
    (harness_version, harness_version_by): (Option<ReleaseVersion>, HarnessVersionBy),
    sync: CommandLine,
    problems: &mut Problems,
) -> VmAssets {
    VmAssets {
        image: image.and_then(|image| image_reference(image, problems)),
        harness: settings.harness().expect("the caller checked the harness"),
        harness_version,
        harness_version_by,
        kernel_override: settings.vm.kernel.as_ref().map(|k| k.value.clone()),
        guest_override: settings.vm.guest.as_ref().map(|g| g.value.clone()),
        sync,
    }
}

/// The `vm_entitlement_missing` issue of `binary`.
fn entitlement_missing(binary: &Path) -> Issue {
    let shown = Escaped(binary.display());
    issue(
        IssueCode::VmEntitlementMissing,
        format!(
            "{shown} is not signed with the com.apple.security.virtualization entitlement, which a release of Pandra has: install a release, or sign a binary built from a checkout with `cargo xtask sign {shown}`, run in the checkout"
        ),
        json!({ "binary": binary.to_string_lossy() }),
    )
}

/// The image `image` names as an OCI reference with a tag or a digest; `None` after adding the
/// problem of one that is longer than [`MAX_IMAGE_REFERENCE_BYTES`] or not such a reference.
fn image_reference(image: &Resolved<String>, problems: &mut Problems) -> Option<OciReference> {
    let refused = |problems: &mut Problems, what: &str| {
        let key = image_key(&image.origin);
        let (message, details) = match &image.origin {
            SetBy::File(at) | SetBy::Agent { at, .. } => (
                format!("{key} {what} ({}:{})", Escaped(at.file.display()), at.line),
                json!({ "key": key, "file": at.file.to_string_lossy(), "line": at.line }),
            ),
            _ => (format!("{key} {what}"), json!({ "key": key })),
        };
        problems.add(issue(IssueCode::ValueInvalid, message, details), []);
        problems.omit_rerun();
        None
    };
    if image.value.len() > MAX_IMAGE_REFERENCE_BYTES {
        return refused(
            problems,
            &format!("is longer than {MAX_IMAGE_REFERENCE_BYTES} bytes"),
        );
    }
    match Reference::parse(&image.value) {
        Ok(Reference::Oci(oci)) if oci.tag.is_some() || oci.digest.is_some() => Some(oci),
        _ => refused(problems, "must be an OCI reference with a tag or a digest"),
    }
}

/// The key that set the image, as messages name it.
fn image_key(origin: &SetBy) -> String {
    match origin {
        SetBy::Agent { identity, .. } => format!("agents.\"{identity}\".vm.image"),
        _ => "vm.image".to_owned(),
    }
}

/// The harness a VM run's guest runs, in place of the host's plan: with `version`, the Linux
/// installation of that version, and nothing of the host is a problem or installed; without it,
/// the version of the host's installation as a run reads it, which a dry run reads only for a
/// managed one. A harness the host has no version of is `harness_not_found`. Never installs
/// anything on the host.
///
/// # Errors
///
/// `interrupted` while the host's program prints its version.
pub(crate) async fn plan_vm_harness(
    cx: &Context,
    adapter: &'static dyn Adapter,
    selection: Option<Selection>,
    version: Option<(ReleaseVersion, HarnessVersionBy)>,
    mode: PreflightMode,
    env_base: &[(OsString, OsString)],
) -> Result<(HarnessPlan, Option<(ReleaseVersion, HarnessVersionBy)>), OpError> {
    if let Some((version, by)) = version {
        return Ok((linux_plan(cx, adapter, &version), Some((version, by))));
    }
    let read = match host_version(cx, adapter, selection) {
        HostVersion::Known(version) => Some(version),
        HostVersion::Program(path) => {
            if mode == PreflightMode::DryRun {
                // A dry run starts no program: the version is read at start.
                return Ok((unknown_version(adapter, path), None));
            }
            match read_version(cx, adapter, &path, env_base).await? {
                Ok(read) => release_version(read.as_str()).ok(),
                Err(_) => None,
            }
        }
        HostVersion::None => None,
    };
    Ok(match read {
        Some(version) => (
            linux_plan(cx, adapter, &version),
            Some((version, HarnessVersionBy::Selection)),
        ),
        None => (not_found(cx, adapter), None),
    })
}

/// What the host's harness tells of the version a VM run's guest runs, without starting a
/// program.
pub(crate) enum HostVersion {
    /// A managed installation's version, or the one a run downloads at its start.
    Known(ReleaseVersion),
    /// A program whose version only its start prints.
    Program(PathBuf),
    /// No installation.
    None,
}

/// The [`HostVersion`] of `adapter`'s harness as `selection` found it, as a run reads it.
pub(crate) fn host_version(
    cx: &Context,
    adapter: &dyn Adapter,
    selection: Option<Selection>,
) -> HostVersion {
    let Some(selection) = selection else {
        return HostVersion::None;
    };
    let downloads = installation::downloads_of(None);
    match installation::local_outcome(cx, adapter, selection, downloads) {
        Local::Ready(Selected::Managed { installation, .. }) => {
            HostVersion::Known(installation.version)
        }
        Local::DownloadsAtStart(version) => HostVersion::Known(version),
        Local::Ready(Selected::PinnedPath { path } | Selected::SearchPath { path }) => {
            HostVersion::Program(path)
        }
        Local::Problem(..) => HostVersion::None,
    }
}

/// The Linux installation of `version` as the guest runs it.
fn linux_plan(
    cx: &Context,
    adapter: &'static dyn Adapter,
    version: &ReleaseVersion,
) -> HarnessPlan {
    if let Err(problem) = managed_version_check(cx, adapter, version.as_ref(), Chosen::ByPin) {
        return HarnessPlan {
            problem: Some(problem),
            ..HarnessPlan::default()
        };
    }
    let entry = ManagedHarnesses::new(cx.dirs())
        .dir(adapter.kind(), version, Some(Platform::LINUX_ARM64))
        .join(linux_entry(adapter));
    let extra_env = adapter
        .releases()
        .and_then(|releases| releases.build(Platform::LINUX_ARM64))
        .map_or_default(|build| {
            build
                .env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        });
    HarnessPlan {
        installation: Some(pandra_protocol::PlannedInstallation {
            source: pandra_protocol::InstallationSource::Managed,
            path: entry.to_string_lossy().into_owned(),
            version: Some(version.as_str().to_owned()),
        }),
        harness: Some(PlannedHarness::new(
            adapter,
            entry,
            version.as_ref().clone(),
            extra_env,
        )),
        ..HarnessPlan::default()
    }
}

/// A dry run's harness of a host program it does not start: its options are checked against
/// the adapter's oldest supported version, as a host dry run checks them.
fn unknown_version(adapter: &'static dyn Adapter, path: PathBuf) -> HarnessPlan {
    let version = adapter.version_policy().lower_bound.clone();
    HarnessPlan {
        harness: Some(PlannedHarness::new(adapter, path, version, Vec::new())),
        ..HarnessPlan::default()
    }
}

/// The `harness_not_found` problem of a VM run that knows no version of the harness.
fn not_found(cx: &Context, adapter: &dyn Adapter) -> HarnessPlan {
    let name = adapter.kind().as_str();
    HarnessPlan {
        problem: Some((
            issue(
                IssueCode::HarnessNotFound,
                format!(
                    "no version of {name} is known for the VM: set one, or install {name} on the host"
                ),
                json!({ "harness": name }),
            ),
            vec![Remediation {
                command: pandra_command(
                    cx,
                    [
                        "harness".to_owned(),
                        "use".to_owned(),
                        format!("{name}@VERSION"),
                    ],
                ),
                needs_user: false,
                description: "use a version in every run".to_owned(),
            }],
        )),
        ..HarnessPlan::default()
    }
}

mod shares;

#[cfg(test)]
mod tests;
