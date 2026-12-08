//! The guest's process 1: it leaves the RAM disk for the root disk, reads the boot file, runs the
//! boot steps, starts the SSH server under socat, reaps every child, and stops the machine when
//! the host asks or the server ends. It never exits.

use std::ffi::CStr;
use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pandra_fs::error_chain;
use rustix::io::Errno;
use rustix::mount::{MountFlags, mount, mount_bind, mount_move, mount_remount};
use rustix::process::{Pid, Signal, WaitOptions, WaitStatus, chdir, chroot, getpid, kill_process};
use rustix::system::{RebootCommand, reboot};
use tokio::signal::unix::{SignalKind, signal};

use crate::boot::{
    BOOT_FILE, BootStep, GUEST_CA_BUNDLE, GUEST_PANDRA_BIN, GUEST_SSH_PORT, GUEST_SSHD_CONFIG,
    IMAGE_CA_BUNDLE, RUN_SHARE, SHARE_ROOT, SHARE_TAG, read_boot_file,
};
use crate::steps::{BootError, StepError, configure_system, prepare_root};

/// Where the root disk is mounted before process 1 moves into it.
const NEW_ROOT: &str = "/newroot";
/// How long the stop waits for the guest's processes to end before it kills them.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long the stop waits for killed processes to be reaped before it remounts the root disk.
const KILL_GRACE: Duration = Duration::from_secs(1);
/// How often the stop reaps while it waits.
const STOP_POLL: Duration = Duration::from_millis(50);
const SOCAT_PROGRAM: &str = "/usr/bin/socat";
const SERVER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The file systems mounted under the root disk, in order: the target, the type, the flags, and
/// the options.
const KERNEL_MOUNTS: [(&str, &str, MountFlags, &CStr); 8] = [
    (
        "proc",
        "proc",
        MountFlags::NOSUID
            .union(MountFlags::NODEV)
            .union(MountFlags::NOEXEC),
        c"",
    ),
    (
        "sys",
        "sysfs",
        MountFlags::NOSUID
            .union(MountFlags::NODEV)
            .union(MountFlags::NOEXEC),
        c"",
    ),
    ("dev", "devtmpfs", MountFlags::NOSUID, c"mode=0755"),
    (
        "dev/pts",
        "devpts",
        MountFlags::NOSUID.union(MountFlags::NOEXEC),
        c"ptmxmode=0666,mode=0620,gid=5",
    ),
    (
        "dev/shm",
        "tmpfs",
        MountFlags::NOSUID.union(MountFlags::NODEV),
        c"mode=1777",
    ),
    (
        "run",
        "tmpfs",
        MountFlags::NOSUID.union(MountFlags::NODEV),
        c"mode=0755",
    ),
    (
        "tmp",
        "tmpfs",
        MountFlags::NOSUID.union(MountFlags::NODEV),
        c"mode=1777",
    ),
    (
        "sys/fs/cgroup",
        "cgroup2",
        MountFlags::NOSUID
            .union(MountFlags::NODEV)
            .union(MountFlags::NOEXEC),
        c"",
    ),
];

/// Runs process 1: what `pandra __guest init` runs.
pub fn run() -> ! {
    if getpid() != Pid::INIT {
        console("error: __guest init runs only as process 1 of a Pandra VM");
        std::process::exit(2);
    }
    if let Err(error) = boot() {
        boot_failed(&error);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => fail(BootStep::Ssh, "start the signal runtime", error),
    };
    let (mut terminate, mut child) = match runtime.block_on(async {
        Ok::<_, io::Error>((
            signal(SignalKind::terminate())?,
            signal(SignalKind::child())?,
        ))
    }) {
        Ok(signals) => signals,
        Err(error) => fail(BootStep::Ssh, "watch the signals", error),
    };
    let socat = match start_server() {
        Ok(pid) => pid,
        Err(error) => fail(BootStep::Ssh, "start socat", error),
    };
    runtime.block_on(async {
        let mut reaped = reap();
        loop {
            if let Some(status) = reaped
                .iter()
                .find_map(|(pid, status)| (*pid == socat).then_some(status))
            {
                console(&format!("pandra: socat exited: {}", describe(*status)));
                return;
            }
            tokio::select! {
                _ = terminate.recv() => return,
                _ = child.recv() => reaped = reap(),
            }
        }
    });
    drop(runtime);
    stop();
    power_off()
}

/// Writes a boot failure to the console and powers off.
fn fail(step: BootStep, operation: &'static str, source: io::Error) -> ! {
    boot_failed(&BootError {
        step,
        source: StepError::System { operation, source },
    })
}

fn boot_failed(error: &BootError) -> ! {
    console(&format!(
        "pandra: boot failed at {}: {}",
        error.step,
        error_chain(&error.source)
    ));
    power_off()
}

fn console(line: &str) {
    // The console is the only place to tell; nothing is left to do if it fails.
    let _ = writeln!(io::stderr(), "{line}");
}

/// The boot up to the server's start: the mounts, the boot file, and the boot steps.
fn boot() -> Result<(), BootError> {
    mount_root().map_err(|source| BootError {
        step: BootStep::Mounts,
        source,
    })?;
    let path = Path::new(SHARE_ROOT).join(RUN_SHARE).join(BOOT_FILE);
    let config = read_boot_file(&path).map_err(|error| BootError {
        step: BootStep::BootFile,
        source: StepError::BootFile(error),
    })?;
    configure_system(&config)?;
    prepare_root(Path::new("/"), &config)?;
    // The bundle on tmpfs over the image's, so clients of the system store trust the run's
    // certificate authority and the session's disk keeps none.
    if config.ca_certificate.is_some() {
        mount_bind(GUEST_CA_BUNDLE, IMAGE_CA_BUNDLE).map_err(|error| BootError {
            step: BootStep::Trust,
            source: StepError::Io {
                operation: "bind the trust bundle over",
                path: IMAGE_CA_BUNDLE.into(),
                source: error.into(),
            },
        })?;
    }
    Ok(())
}

/// Mounts the kernel's file systems and the root disk, copies this program onto the root disk,
/// moves into it, and mounts the shares' device.
fn mount_root() -> Result<(), StepError> {
    match mount(
        "devtmpfs",
        "/dev",
        "devtmpfs",
        MountFlags::NOSUID,
        c"mode=0755",
    ) {
        Ok(()) | Err(Errno::BUSY) => {}
        Err(error) => return Err(mount_error("/dev", error)),
    }
    make_dir(Path::new(NEW_ROOT))?;
    mount("/dev/vda", NEW_ROOT, "ext4", MountFlags::empty(), None)
        .map_err(|error| mount_error(NEW_ROOT, error))?;
    for (target, kind, flags, options) in KERNEL_MOUNTS {
        let target = Path::new(NEW_ROOT).join(target);
        make_dir(&target)?;
        mount(kind, &target, kind, flags, options).map_err(|error| mount_error(&target, error))?;
    }
    for dir in ["run/pandra", "run/pandra/shares"] {
        make_dir(&Path::new(NEW_ROOT).join(dir))?;
    }
    let bin = Path::new(NEW_ROOT).join(GUEST_PANDRA_BIN.trim_start_matches('/'));
    fs::copy("/init", &bin)
        .and_then(|_| fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)))
        .map_err(|source| StepError::Io {
            operation: "copy the program to",
            path: bin,
            source,
        })?;
    chdir(NEW_ROOT)
        .and_then(|()| mount_move(".", "/"))
        .and_then(|()| chroot("."))
        .and_then(|()| chdir("/"))
        .map_err(|error| StepError::Io {
            operation: "move into the root disk at",
            path: PathBuf::from(NEW_ROOT),
            source: error.into(),
        })?;
    mount(
        SHARE_TAG,
        SHARE_ROOT,
        "virtiofs",
        MountFlags::NOSUID | MountFlags::NODEV,
        None,
    )
    .map_err(|error| mount_error(SHARE_ROOT, error))
}

fn mount_error(target: impl AsRef<Path>, error: Errno) -> StepError {
    StepError::Io {
        operation: "mount",
        path: target.as_ref().to_owned(),
        source: error.into(),
    }
}

/// Makes `path` with mode 0755 when it is missing.
fn make_dir(path: &Path) -> Result<(), StepError> {
    match DirBuilder::new().mode(0o755).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(StepError::Io {
            operation: "create the directory",
            path: path.to_owned(),
            source: error,
        }),
        _ => Ok(()),
    }
}

/// Starts socat, which runs one `sshd -i` per vsock connection; gives its process ID.
fn start_server() -> io::Result<Pid> {
    let child = Command::new(SOCAT_PROGRAM)
        .arg(format!("VSOCK-LISTEN:{GUEST_SSH_PORT},fork"))
        .arg(format!("EXEC:/usr/sbin/sshd -i -f {GUEST_SSHD_CONFIG}"))
        .env_clear()
        .env("PATH", SERVER_PATH)
        .stdin(Stdio::null())
        .spawn()?;
    let pid = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    // Process 1 reaps every child itself, socat included.
    drop(child);
    pid.ok_or_else(|| io::Error::other("socat has no process ID"))
}

/// Reaps every child that has ended, and gives each with its status.
fn reap() -> Vec<(Pid, WaitStatus)> {
    let mut reaped = Vec::new();
    while let Ok(Some((pid, status))) = rustix::process::waitpid(None, WaitOptions::NOHANG) {
        reaped.push((pid, status));
    }
    reaped
}

fn describe(status: WaitStatus) -> String {
    match (status.exit_status(), status.terminating_signal()) {
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => "unknown status".to_owned(),
    }
}

/// Ends every process: SIGTERM, up to [`STOP_GRACE`] for them to end, SIGKILL to the rest and up
/// to [`KILL_GRACE`] for them to be reaped; then syncs and remounts the root disk read only.
fn stop() {
    signal_all(Signal::TERM);
    reap_until(Instant::now() + STOP_GRACE);
    signal_all(Signal::KILL);
    // A killed writer can still hold a file of the root disk open until it is reaped.
    reap_until(Instant::now() + KILL_GRACE);
    rustix::fs::sync();
    if let Err(error) = mount_remount("/", MountFlags::RDONLY, "") {
        console(&format!(
            "pandra: cannot remount the root disk read only: {}",
            io::Error::from(error)
        ));
    }
}

/// Reaps every 50 ms until no child is left or `deadline` passes.
fn reap_until(deadline: Instant) {
    loop {
        match rustix::process::waitpid(None, WaitOptions::NOHANG) {
            Ok(Some(_)) => {}
            Err(Errno::CHILD) => return,
            _ if Instant::now() >= deadline => return,
            _ => thread::sleep(STOP_POLL),
        }
    }
}

/// Sends `signal` to every process `/proc` lists but this one; kernel threads ignore it.
fn signal_all(signal: Signal) {
    let Ok(entries) = fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let pid = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok());
        if let Some(pid) = pid.and_then(Pid::from_raw).filter(|&pid| pid != Pid::INIT) {
            // A process that ended since the listing is no error.
            let _ = kill_process(pid, signal);
        }
    }
}

/// Syncs and powers the machine off; if the kernel returns, waits forever, since process 1 never
/// exits.
fn power_off() -> ! {
    rustix::fs::sync();
    if let Err(error) = reboot(RebootCommand::PowerOff) {
        console(&format!(
            "pandra: cannot power off: {}",
            io::Error::from(error)
        ));
    }
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}
