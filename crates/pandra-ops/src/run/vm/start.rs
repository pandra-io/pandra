//! Starting a run's VM and its harness, and stopping it.
//!
//! [`start_vm`] writes the boot file into the run's private directory, starts the machine, serves
//! the bridge to the guest's SSH server, and waits until the guest answers, all within one
//! deadline; [`guest_spec`] builds the ssh command that runs the harness through the guest's
//! channel; and [`stop_vm`] stops the machine at the run's end, keeping the disk's lock when the
//! machine did not confirm its stop.

use std::fmt;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use pandra_backend::{
    BackendError, ExitInfo, ExitStatus, FileLocations, Forward, GuestChannel, GuestSide,
    ProcessSpec, bind_bridge, serve_bridge,
};
use pandra_fs::{CancelToken, error_chain};
use pandra_git::GitIdentity;
use pandra_guest::boot::{
    BOOT_FILE, BootConfig, GUEST_CODEX_SOCKET, GUEST_CONTROL_SOCKET, GUEST_RUN_DIR, GUEST_SSH_PORT,
    GUEST_VARIABLE, GuestFile, GuestNetwork, GuestUser, MAX_BOOT_FILE_BYTES, RUN_SHARE, SHARE_TAG,
    STOP_USER, ShareMount,
};
use pandra_package::Untrusted;
use pandra_protocol::{ErrorCode, Event, InteractionMode, Issue, IssueCode, SessionId};
use pandra_state::{Sessions, VmStore};
use pandra_vm::{KERNEL_COMMAND_LINE, Machine, MachineConfig, Share, StopOutcome, VmError};
use serde_json::json;
use tokio::net::UnixStream;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use pandra_net::{Egress, NetConfig, Rules, Stack};
use pandra_proxy::StreamProxy;

use super::egress::{RunEgress, host_addrs, limits_for};
use super::env::{GUEST_HOME, GUEST_USER};
use super::git::guest_gitconfig;
use super::hooks::hook_socket_path;
use super::network::{NetworkPlan, guest_network_files};
use super::plan::VmPlan;
use super::publish::BoundPort;
use super::tokens::GuestToken;
use crate::context::failpoint::{self, Failpoint};
use crate::run::Run;
use crate::run::prepare::launch_failed;
use crate::vm::ReadyAssets;
use crate::{Context, OpError};

/// One deadline from the call of [`start_vm`] over every wait of the start on another program,
/// the framework, or the guest: the keys' `ssh-keygen` runs, the machine's build on its queue,
/// the framework's answer to the start, and the guest's SSH server; not the start's synchronous
/// file writes.
pub(crate) const BOOT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the guest has to stop by itself at the end of a run before the machine is stopped by
/// force.
pub(crate) const VM_STOP_GRACE: Duration = Duration::from_secs(10);

/// How long the bridge tries the guest's SSH port for one connection.
pub(crate) const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an ssh that ended with 255 waits for the machine's stop to be reported, since ssh can
/// exit before the framework says the machine stopped.
pub(crate) const GUEST_LOSS_WAIT: Duration = Duration::from_secs(1);

/// The most lines of the console an error carries.
pub(crate) const CONSOLE_LINES: usize = 50;

/// The guest's host name.
pub(crate) const GUEST_HOSTNAME: &str = "pandra";

/// The extension of the bridge's socket, which replaces the owner's control socket's `.sock`.
pub(crate) const BRIDGE_EXTENSION: &str = "ssh";

/// The mode of the run's private directory, which holds the boot file.
const RUN_DIR_MODE: u32 = 0o700;

/// The mode of the boot file.
const BOOT_FILE_MODE: u32 = 0o600;

/// A run's VM: the machine, the channel to its guest, the bridge's socket, and the harness home
/// whose lock guards the disk.
pub(crate) struct VmRun {
    /// `None` only for a test guest that runs no machine.
    machine: Option<Arc<Machine>>,
    channel: GuestChannel,
    bridge: PathBuf,
    home: SessionId,
    /// The bridge's task, once it serves.
    serving: OnceLock<JoinHandle<()>>,
    /// Set once the guest's SSH server answered.
    ready: OnceLock<()>,
    /// How the stop ended, once it did.
    stopped: OnceCell<StopOutcome>,
    /// The network, once its stack started; dropped once the machine's stop answered.
    network: std::sync::Mutex<Option<VmNetwork>>,
}

/// What of the host a VM run's network needs, made before its VM starts: the run's secret proxy,
/// its egress, and the listeners of its published ports.
pub(crate) struct VmHostParts {
    pub proxy: Arc<StreamProxy>,
    pub egress: Arc<RunEgress>,
    pub listeners: Vec<BoundPort>,
    /// The run's tokens for named hosts, which Git in the guest offers to their hosts.
    pub tokens: Vec<GuestToken>,
}

/// A running VM's network: the stack, which stops when dropped, the rules it enforces, and its
/// egress.
pub(crate) struct VmNetwork {
    #[expect(
        dead_code,
        reason = "held until the machine stops; dropping it stops the stack"
    )]
    stack: Stack,
    rules: Arc<Rules>,
    egress: Arc<RunEgress>,
}

impl fmt::Debug for VmRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VmRun")
            .field("machine", &self.machine.is_some())
            .field("bridge", &self.bridge)
            .field("home", &self.home)
            .field("ready", &self.ready.get().is_some())
            .finish_non_exhaustive()
    }
}

impl VmRun {
    /// The channel to the guest.
    pub(crate) fn channel(&self) -> &GuestChannel {
        &self.channel
    }

    /// The harness home whose lock guards the disk.
    pub(crate) fn home(&self) -> &SessionId {
        &self.home
    }

    /// The rules of the VM's network, which a running VM's approvals change, and its egress,
    /// which keeps them for the report; `None` without a network, and after the stop.
    pub(crate) fn network(&self) -> Option<(Arc<Rules>, Arc<RunEgress>)> {
        self.network
            .lock()
            .expect("the network's lock is not poisoned")
            .as_ref()
            .map(|network| (Arc::clone(&network.rules), Arc::clone(&network.egress)))
    }

    /// The console's last [`CONSOLE_LINES`] lines once the machine stopped, waiting up to
    /// [`GUEST_LOSS_WAIT`] for its stop to be reported; `None` while it runs, and without a
    /// machine.
    pub(crate) async fn lost(&self) -> Option<Vec<String>> {
        let machine = self.machine.as_ref()?;
        timeout(GUEST_LOSS_WAIT, machine.stopped()).await.ok()?;
        Some(console_lines(Some(machine)))
    }

    /// Stops the VM: with a grace above zero and a guest that answered, asks the guest to stop
    /// through its stop key and waits for the machine to stop within the grace, then stops the
    /// machine by force, whose outcome is the answer, at once when `hard` is cancelled during the
    /// wait; then ends the bridge. Without a machine, the guest's stop stands for the machine's.
    /// Only the first call stops; later ones give its outcome.
    pub(crate) async fn stop(&self, grace: Duration, hard: &CancelToken) -> StopOutcome {
        *self
            .stopped
            .get_or_init(|| self.stop_once(grace, hard))
            .await
    }

    async fn stop_once(&self, grace: Duration, hard: &CancelToken) -> StopOutcome {
        let outcome = match &self.machine {
            Some(machine) => {
                if !grace.is_zero() && self.ready.get().is_some() {
                    let deadline = Instant::now() + grace;
                    // The forced stop follows whatever the guest answers, at once when the stop
                    // becomes hard meanwhile.
                    let graceful = async {
                        let _ = self.channel.stop_guest(grace).await;
                        let _ = timeout_at(deadline, machine.stopped()).await;
                    };
                    tokio::select! {
                        () = graceful => {}
                        () = hard.cancelled() => {}
                    }
                }
                machine.stop(Duration::ZERO).await
            }
            None if grace.is_zero() => StopOutcome::Stopped,
            // A test guest has no forced stop: a hard stop ends the wait as a zero grace does.
            None => tokio::select! {
                stopped = self.channel.stop_guest(grace) => match stopped {
                    Ok(()) => StopOutcome::Stopped,
                    Err(_) => StopOutcome::Unconfirmed,
                },
                () = hard.cancelled() => StopOutcome::Stopped,
            },
        };
        // The stack goes with the machine, whether or not its stop was confirmed.
        drop(
            self.network
                .lock()
                .expect("the network's lock is not poisoned")
                .take(),
        );
        if let Some(task) = self.serving.get() {
            task.abort();
        }
        // Best effort: the next owner of the session removes a socket file left behind.
        let _ = std::fs::remove_file(&self.bridge);
        outcome
    }
}

/// What a share of a run is to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShareRole {
    Workspace,
    Home,
    Assets,
    Harness,
    Run,
    Git,
}

/// Whether the guest may write a share; the host's side of the device enforces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShareAccess {
    ReadOnly,
    ReadWrite,
}

/// A host directory a run shares with its guest, at its host path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharePlan {
    pub role: ShareRole,
    pub path: PathBuf,
    pub access: ShareAccess,
}

impl SharePlan {
    /// The share's name on the device: its role's, the run's private directory being
    /// [`RUN_SHARE`].
    pub(crate) fn name(&self) -> &'static str {
        match self.role {
            ShareRole::Workspace => "workspace",
            ShareRole::Home => "home",
            ShareRole::Assets => "assets",
            ShareRole::Harness => "harness",
            ShareRole::Run => RUN_SHARE,
            ShareRole::Git => "git",
        }
    }
}

/// The shares of a run whose files `locations` places, whose harness's Linux build is in
/// `harness_dir`, and whose workspace's Git directory is `git_dir` when it is a linked worktree:
/// the workspace and the harness home read and write, the generation of the agent's assets, the
/// harness's directory, and the run's private directory read only, and the Git directory read and
/// write.
pub(crate) fn shares(
    locations: &FileLocations,
    harness_dir: &Path,
    git_dir: Option<&Path>,
) -> Vec<SharePlan> {
    let share = |role, path: &Path, access| SharePlan {
        role,
        path: path.to_path_buf(),
        access,
    };
    let mut shares = vec![
        share(
            ShareRole::Workspace,
            &locations.workspace,
            ShareAccess::ReadWrite,
        ),
        share(ShareRole::Home, &locations.home, ShareAccess::ReadWrite),
    ];
    if let Some(generation) = &locations.generation {
        shares.push(share(ShareRole::Assets, generation, ShareAccess::ReadOnly));
    }
    shares.push(share(
        ShareRole::Harness,
        harness_dir,
        ShareAccess::ReadOnly,
    ));
    shares.push(share(ShareRole::Run, &locations.run, ShareAccess::ReadOnly));
    if let Some(git_dir) = git_dir {
        shares.push(share(ShareRole::Git, git_dir, ShareAccess::ReadWrite));
    }
    shares
}

/// The paths of the [`shares`] the boot of `plan` with `ready`'s parts gives the machine, past
/// which the guest finds what its own disk holds.
pub(crate) fn share_paths(
    locations: &FileLocations,
    (plan, ready): (&VmPlan, &ReadyAssets),
) -> Vec<PathBuf> {
    shares(locations, &ready.harness.dir, plan.git_dir.as_deref())
        .into_iter()
        .map(|share| share.path)
        .collect()
}

/// The deadline of a start: [`BOOT_TIMEOUT`], or a test's.
fn boot_timeout(cx: &Context) -> Duration {
    #[cfg(feature = "failpoints")]
    if let Some(limit) = cx.vm_boot_timeout() {
        return limit;
    }
    let _ = cx;
    BOOT_TIMEOUT
}

/// A span as a message names it, in seconds.
fn seconds(span: Duration) -> String {
    format!("{} seconds", span.as_secs_f64())
}

/// The `vm_start_failed` error for `cause`, with the console's last lines.
fn start_failed(cause: &str, console: &[String]) -> OpError {
    OpError::new(
        ErrorCode::VmStartFailed,
        format!("the VM did not start: {cause}"),
    )
    .with_details(json!({ "console": console }))
}

/// The last [`CONSOLE_LINES`] non-empty lines of `machine`'s console, invalid UTF-8 replaced;
/// none without a machine. The guest wrote them, so they go only into an error's details.
fn console_lines(machine: Option<&Arc<Machine>>) -> Vec<String> {
    let Some(machine) = machine else {
        return Vec::new();
    };
    let tail = machine.console_tail();
    let text = String::from_utf8_lossy(&tail);
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(CONSOLE_LINES)..]
        .iter()
        .map(|&line| line.to_owned())
        .collect()
}

/// Starts the VM of `plan` with `ready`'s parts for the owned `session` of `run`, whose files
/// `locations` places, and holds it on the run as soon as the framework was asked to start it.
///
/// # Errors
///
/// `vm_start_failed` when the session has no disk, the SSH keys are not made, the machine is not
/// built, started, or reached within the deadline, or the bridge cannot be bound; `io_error`
/// and the store's errors for the files.
///
/// # Panics
///
/// When the run does not own `session`, or names no control socket.
pub(crate) async fn start_vm(
    cx: &Context,
    plan: &VmPlan,
    ready: &ReadyAssets,
    run: &mut Run,
    session: &SessionId,
    locations: &FileLocations,
    host: VmHostParts,
) -> Result<Arc<VmRun>, OpError> {
    let limit = boot_timeout(cx);
    let deadline = Instant::now() + limit;
    let record = run.session(session);
    let home = *record.home_id();
    let no_disk = || start_failed(&format!("session {session} has no VM disk"), &[]);
    let disk_id = record.vm_disk().cloned().ok_or_else(no_disk)?;
    let disk = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION)
        .disk(&disk_id)?
        .ok_or_else(no_disk)?;

    let (user, stop_user, guest_run) = guest_side(cx);
    let control = run
        .record()
        .socket
        .as_deref()
        .expect("a run names its owner's control socket");
    // Its path fits a socket's, so the same path with another extension does too.
    let bridge = Path::new(control).with_extension(BRIDGE_EXTENSION);
    let ssh_dir = Sessions::open(cx.dirs())?.ssh_dir(session, run.id())?;
    let side = GuestSide {
        user: &user,
        stop_user: &stop_user,
        run_dir: &guest_run,
    };
    let (channel, ssh) = GuestChannel::create(&ssh_dir, &bridge, &side, deadline)
        .await
        .map_err(|error| match error {
            BackendError::Timeout { .. } => start_failed(
                &format!("the SSH keys were not made within {}", seconds(limit)),
                &[],
            ),
            other => start_failed(&error_chain(&other), &[]),
        })?;

    let shares = shares(locations, &ready.harness.dir, plan.git_dir.as_deref());
    let boot_file = locations.run.join(BOOT_FILE);
    // Read before the machine starts: without them the stack would reach the host's addresses.
    let host_addrs = host_addrs(cx)?;
    let certificate = host.proxy.certificate_pem();
    let repositories: Vec<&Path> = shares
        .iter()
        .filter(|share| matches!(share.role, ShareRole::Workspace | ShareRole::Git))
        .map(|share| share.path.as_path())
        .collect();
    let gitconfig = guest_gitconfig(&host_identity(cx), &host.tokens, &repositories);
    write_boot_file(
        cx,
        &locations.run,
        &boot_file,
        &shares,
        (ssh, certificate, gitconfig),
    )?;
    if Instant::now() >= deadline {
        return Err(start_failed(
            &format!("the VM did not start within {}", seconds(limit)),
            &[],
        ));
    }

    // Kept before the machine starts, so a report of the policy never lacks it.
    host.egress
        .keep_plan(plan.network.clone(), plan.wider.clone(), host_addrs.clone());
    let config = machine_config(plan, ready, disk, &shares);
    let (machine, device) = match timeout_at(deadline, start_machine(cx, config)).await {
        Err(_) => {
            return Err(start_failed(
                &format!(
                    "Virtualization.framework did not build the machine within {}",
                    seconds(limit)
                ),
                &[],
            ));
        }
        Ok(Err(error)) => return Err(start_failed(&error.to_string(), &[])),
        Ok(Ok((machine, device))) => (machine.map(Arc::new), device),
    };

    // From here the run owns the machine, and every failure reaches the entry point's stop.
    let vm = Arc::new(VmRun {
        machine,
        channel,
        bridge,
        home,
        serving: OnceLock::new(),
        ready: OnceLock::new(),
        stopped: OnceCell::new(),
        network: std::sync::Mutex::new(None),
    });
    run.hold_vm(Arc::clone(&vm));
    if let Some(device) = device {
        let network = start_network(device, &plan.network, host_addrs, host)?;
        *vm.network
            .lock()
            .expect("the network's lock is not poisoned") = Some(network);
    }
    answer(cx, &vm, boot_file, (deadline, limit)).await?;
    Ok(vm)
}

/// The host's Git identity for the guest, none when it cannot be read, which is a warning.
fn host_identity(cx: &Context) -> GitIdentity {
    pandra_git::global_identity(cx.env_vars()).unwrap_or_else(|error| {
        cx.emit(Event::Warning(Issue {
            code: IssueCode::IoError,
            message: format!("the Git identity could not be read: {error}"),
            details: None,
        }));
        GitIdentity::default()
    })
}

/// Starts the stack of `plan` on the guest's network `device`, with the host's addresses refused
/// as local, and publishes each of the host's listeners.
///
/// # Errors
///
/// `vm_start_failed` when the stack does not start or a listener cannot be published.
fn start_network(
    device: OwnedFd,
    plan: &NetworkPlan,
    host_addrs: Vec<std::net::Ipv4Addr>,
    host: VmHostParts,
) -> Result<VmNetwork, OpError> {
    let failed =
        |error: io::Error| start_failed(&format!("the VM's network did not start: {error}"), &[]);
    let rules = Arc::new(plan.to_rules(&host_addrs));
    let limits = limits_for(
        rustix::process::getrlimit(rustix::process::Resource::Nofile).current,
        host.listeners.len(),
    );
    let kept = Arc::clone(&host.egress);
    let egress: Arc<dyn Egress> = host.egress;
    let stack = Stack::start(
        device,
        NetConfig {
            host_addrs,
            ..NetConfig::default()
        },
        limits,
        Arc::clone(&rules),
        egress,
        tokio::runtime::Handle::current(),
    )
    .map_err(failed)?;
    for port in host.listeners {
        stack
            .publish_listener(port.listener, port.guest_port)
            .map_err(failed)?;
    }
    Ok(VmNetwork {
        stack,
        rules,
        egress: kept,
    })
}

/// The machine of `plan` with `ready`'s parts, `disk`, and `shares`.
fn machine_config(
    plan: &VmPlan,
    ready: &ReadyAssets,
    disk: PathBuf,
    shares: &[SharePlan],
) -> MachineConfig {
    MachineConfig {
        kernel: ready.kernel.clone(),
        initrd: ready.initrd.clone(),
        command_line: KERNEL_COMMAND_LINE.to_owned(),
        cpus: plan.resources.cpus,
        memory_bytes: plan.resources.memory.as_bytes(),
        disk,
        share_tag: SHARE_TAG.to_owned(),
        shares: shares
            .iter()
            .map(|share| Share {
                name: share.name().to_owned(),
                path: share.path.clone(),
                read_only: share.access == ShareAccess::ReadOnly,
            })
            .collect(),
        network: true,
    }
}

/// Waits, until `deadline` of the start's `limit`, for the framework's answer to the start of
/// `vm`'s machine, then serves the bridge to the guest's SSH server and waits until the guest
/// answers, its boot file at `boot_file`.
///
/// # Errors
///
/// `vm_start_failed` with the console's last lines.
async fn answer(
    cx: &Context,
    vm: &VmRun,
    boot_file: PathBuf,
    (deadline, limit): (Instant, Duration),
) -> Result<(), OpError> {
    let machine = vm.machine.as_ref();
    if let Some(machine) = machine {
        let failed = |cause: &str| start_failed(cause, &console_lines(Some(machine)));
        match timeout_at(deadline, machine.started()).await {
            Err(_) => {
                return Err(failed(&format!(
                    "Virtualization.framework did not answer the start within {}",
                    seconds(limit)
                )));
            }
            Ok(Err(error)) => return Err(failed(&error.to_string())),
            Ok(Ok(())) => {}
        }
    }
    let listener = bind_bridge(&vm.bridge).map_err(|error| {
        start_failed(
            &format!("cannot listen on {}: {error}", vm.bridge.display()),
            &console_lines(machine),
        )
    })?;
    let connect = connector(cx, machine.cloned(), boot_file);
    let serving = tokio::spawn(serve_bridge(listener, move || connect()));
    let _ = vm.serving.set(serving);
    let answered = match machine {
        Some(machine) => tokio::select! {
            answered = vm.channel.wait_ready(deadline) => answered.map_err(|error| ssh_cause(&error)),
            reason = machine.stopped() => Err(format!("the VM stopped: {reason}")),
        },
        None => vm
            .channel
            .wait_ready(deadline)
            .await
            .map_err(|error| ssh_cause(&error)),
    };
    match answered {
        Ok(()) => {
            let _ = vm.ready.set(());
            Ok(())
        }
        Err(cause) => Err(start_failed(
            &format!("the guest did not answer: {cause}"),
            &console_lines(machine),
        )),
    }
}

/// Who the channel logs in as, and the guest's run directory: the guest user and root in a VM, a
/// test guest's user twice and its directory in tests.
fn guest_side(cx: &Context) -> (String, String, PathBuf) {
    #[cfg(feature = "failpoints")]
    if let Some(test) = cx.test_guest() {
        return (test.user.clone(), test.user.clone(), test.run_dir.clone());
    }
    let _ = cx;
    (
        GUEST_USER.to_owned(),
        STOP_USER.to_owned(),
        PathBuf::from(GUEST_RUN_DIR),
    )
}

/// Builds and starts the machine of `config`, returning once the framework was asked to start
/// it; a test guest's machine in place of the framework's.
async fn start_machine(
    cx: &Context,
    config: MachineConfig,
) -> Result<(Option<Machine>, Option<OwnedFd>), VmError> {
    #[cfg(feature = "failpoints")]
    if let Some(test) = cx.test_guest() {
        let device = test.network.as_ref().map(|device| device());
        return Ok(match test.machine.clone() {
            Some(script) => (Some(Machine::scripted(script).await.machine), device),
            None => (None, device),
        });
    }
    let _ = cx;
    let started = Machine::start(config).await?;
    Ok((Some(started.machine), started.network))
}

/// How the bridge reaches the guest's SSH server for each client: through the machine's vsock
/// port, or a test guest's own connection.
fn connector(
    cx: &Context,
    machine: Option<Arc<Machine>>,
    boot_file: PathBuf,
) -> Arc<dyn Fn() -> BoxFuture<'static, io::Result<UnixStream>> + Send + Sync> {
    #[cfg(feature = "failpoints")]
    if let Some(test) = cx.test_guest() {
        let connect = Arc::clone(&test.connect);
        return Arc::new(move || connect(&boot_file));
    }
    let _ = (cx, boot_file);
    Arc::new(move || {
        let machine = machine.clone();
        Box::pin(async move {
            let machine = machine.ok_or_else(|| io::Error::other("the VM has no machine"))?;
            let fd = machine
                .connect(GUEST_SSH_PORT, BRIDGE_CONNECT_TIMEOUT)
                .await
                .map_err(io::Error::other)?;
            let stream = std::os::unix::net::UnixStream::from(fd);
            stream.set_nonblocking(true)?;
            UnixStream::from_std(stream)
        })
    })
}

/// The cause of a guest that did not answer: ssh's text, which can quote the guest, escaped.
fn ssh_cause(error: &BackendError) -> String {
    match error {
        BackendError::Ssh { message } => Untrusted(message).to_string(),
        other => error_chain(other),
    }
}

/// Creates the run's private directory, new and only the user's, and writes the boot file of
/// `shares` and `ssh` into it, before the machine that reads it starts.
fn write_boot_file(
    cx: &Context,
    dir: &Path,
    path: &Path,
    shares: &[SharePlan],
    (ssh, certificate, gitconfig): (pandra_guest::boot::GuestSsh, String, GuestFile),
) -> Result<(), OpError> {
    let io_error = |path: &Path| {
        let path = path.to_path_buf();
        move |error: io::Error| {
            OpError::new(
                ErrorCode::IoError,
                format!("cannot write {}: {error}", path.display()),
            )
        }
    };
    DirBuilder::new()
        .mode(RUN_DIR_MODE)
        .create(dir)
        .map_err(io_error(dir))?;
    let net = NetConfig::default();
    let boot = BootConfig {
        hostname: GUEST_HOSTNAME.to_owned(),
        time: cx.clock().now(),
        // The guest's network is static: the address and route here, its resolver in the files.
        network: Some(GuestNetwork {
            address: net.guest,
            prefix_len: 24,
            gateway: net.gateway,
        }),
        user: GuestUser {
            name: GUEST_USER.to_owned(),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            home: PathBuf::from(GUEST_HOME),
        },
        mounts: shares
            .iter()
            .map(|share| ShareMount {
                name: share.name().to_owned(),
                path: share.path.clone(),
                read_only: share.access == ShareAccess::ReadOnly,
            })
            .collect(),
        files: guest_network_files(&net, GUEST_HOSTNAME)
            .into_iter()
            .chain([gitconfig])
            .collect(),
        ssh,
        ca_certificate: Some(certificate),
    };
    let bytes = serde_json::to_vec(&boot).map_err(|error| io_error(path)(error.into()))?;
    // The guest reads no more, so a longer file is refused before it is written.
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_BOOT_FILE_BYTES {
        return Err(start_failed(
            &format!(
                "the boot file would be {} bytes, more than the {MAX_BOOT_FILE_BYTES} the guest reads; the hosts of the tokens for named hosts and the Git identity add to it",
                bytes.len()
            ),
            &[],
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(BOOT_FILE_MODE)
        .open(path)
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(io_error(path))
}

/// Starts the VM of `plan` for the owned `session` of `run` and returns it; the run holds it.
///
/// # Errors
///
/// The errors of [`start_vm`].
///
/// # Panics
///
/// When the run does not own `session`.
pub(crate) async fn boot(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    (plan, ready, host): (&VmPlan, &ReadyAssets, VmHostParts),
    locations: &FileLocations,
) -> Result<Arc<VmRun>, OpError> {
    let vm = start_vm(cx, plan, ready, run, session, locations, host).await?;
    if failpoint::fails(cx, Failpoint::AfterVmStarted) {
        return Err(OpError::new(
            ErrorCode::LaunchFailed,
            "a failure point stopped the launch",
        ));
    }
    Ok(vm)
}

/// The spec of the ssh that runs `spec` in `vm` as the guest process `index`, with the guest's
/// last variables appended: the TUI's socket for a TUI launch, and `PANDRA_GUEST=1`, after every
/// other, so no layer replaces it. A TUI launch's ssh forwards the guest's control socket to the
/// run's hook socket.
///
/// # Errors
///
/// `launch_failed` when the guest's launch cannot be written.
///
/// # Panics
///
/// When a TUI run names no control socket.
pub(crate) fn guest_spec(
    vm: &VmRun,
    run: &Run,
    mut spec: ProcessSpec,
    index: u32,
) -> Result<ProcessSpec, OpError> {
    // A TUI's hooks reach the run through this forward: from the guest's control socket to the
    // run's hook socket, which serves only their reports.
    let mut forwards = Vec::new();
    if run.record().interaction == InteractionMode::Tui {
        let guest = vm.channel().guest_path(GUEST_CONTROL_SOCKET);
        spec.push_env("PANDRA_TUI_SOCKET", &guest);
        let control = run
            .record()
            .socket
            .as_deref()
            .expect("a run names its owner's control socket");
        forwards.push(Forward {
            guest,
            host: hook_socket_path(Path::new(control)),
        });
    }
    spec.push_env(GUEST_VARIABLE, "1");
    vm.channel()
        .spec(&spec, index, &forwards)
        .map_err(|error| launch_failed(&error))
}

/// The spec of the ssh that runs an attached launch's `client` in `vm` as the guest process 1,
/// with `PANDRA_GUEST=1` last and the one forward it needs: from the guest's Codex socket, which
/// the client connects to, to the relay's `socket` on the host.
///
/// # Errors
///
/// `launch_failed` when the guest's launch cannot be written.
pub(crate) fn guest_client_spec(
    vm: &VmRun,
    mut client: ProcessSpec,
    socket: &Path,
) -> Result<ProcessSpec, OpError> {
    client.push_env(GUEST_VARIABLE, "1");
    let forward = Forward {
        guest: vm.channel().guest_path(GUEST_CODEX_SOCKET),
        host: socket.to_owned(),
    };
    vm.channel()
        .spec(&client, 1, &[forward])
        .map_err(|error| launch_failed(&error))
}

/// The spec of the ssh that runs an attached launch's `setup` in `vm` as the guest process 2,
/// with `PANDRA_GUEST=1` last and no forward: the setup runs no hook of the terminal interface,
/// and a forward to the guest's control socket would leave the socket's file behind, where the
/// server's own forward could not bind it.
///
/// # Errors
///
/// `launch_failed` when the guest's launch cannot be written.
pub(crate) fn guest_setup_spec(vm: &VmRun, mut setup: ProcessSpec) -> Result<ProcessSpec, OpError> {
    setup.push_env(GUEST_VARIABLE, "1");
    vm.channel()
        .spec(&setup, 2, &[])
        .map_err(|error| launch_failed(&error))
}

/// Takes the run's VM and stops it, with [`VM_STOP_GRACE`] for the guest to stop by itself, cut
/// short once the context's hard token is cancelled, also during the wait; after a stop the machine did not confirm, the
/// disk's lock stays until the process exits. Nothing for a run without a VM.
pub(crate) async fn stop_vm(cx: &Context, run: &mut Run) {
    let Some(vm) = run.take_vm() else {
        return;
    };
    let grace = if cx.hard_cancel().is_cancelled() {
        Duration::ZERO
    } else {
        VM_STOP_GRACE
    };
    if vm.stop(grace, cx.hard_cancel()).await == StopOutcome::Unconfirmed {
        run.keep_home_lock(vm.home());
    }
}

/// How a guest process's end tells that the guest was lost, not the harness's own exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GuestLoss {
    /// The connection to the guest ended while the machine ran, with ssh's text.
    Connection(String),
    /// The machine stopped, with the console's last lines.
    VmStopped(Vec<String>),
}

impl fmt::Display for GuestLoss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(message) => {
                write!(f, "the connection to the VM ended: {}", Untrusted(message))
            }
            Self::VmStopped(_) => f.write_str("the VM stopped"),
        }
    }
}

impl GuestLoss {
    /// The `harness_exited` error of the loss, the console's lines in `details.console`.
    pub(crate) fn into_op_error(self) -> OpError {
        let error = OpError::new(ErrorCode::HarnessExited, self.to_string());
        match self {
            Self::VmStopped(lines) => error.with_details(json!({ "console": lines })),
            Self::Connection(_) => error,
        }
    }
}

/// How the guest process of `vm` that ended as `end` was lost, if it was: the VM stopped when the
/// machine's stop was reported after an exit of 255 or ssh's own failure, the connection
/// otherwise for ssh's own failure; `None` for the harness's own exit.
pub(crate) async fn guest_loss(
    vm: &VmRun,
    end: Result<&ExitInfo, &BackendError>,
) -> Option<GuestLoss> {
    let ssh = match end {
        Err(BackendError::Ssh { message }) => Some(message.clone()),
        Ok(exit) if exit.status == ExitStatus::Code(255) => None,
        _ => return None,
    };
    if let Some(lines) = vm.lost().await {
        return Some(GuestLoss::VmStopped(lines));
    }
    ssh.map(GuestLoss::Connection)
}

#[cfg(test)]
mod tests;
