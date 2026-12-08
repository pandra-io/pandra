//! The machine on macOS, through Virtualization.framework.
//!
//! Every call on a machine, its devices, or its configuration objects runs on the machine's own
//! serial queue; class-level queries that touch no machine run where they are asked. Completion
//! handlers and the delegate send their answers over channels.

use std::collections::HashSet;
use std::future::Future;
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, BorrowedFd, IntoRawFd as _, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSFileHandle, NSOperatingSystemVersion, NSProcessInfo,
    NSString, NSURL,
};
use objc2_virtualization::{
    VZDiskImageCachingMode, VZDiskImageStorageDeviceAttachment, VZDiskImageSynchronizationMode,
    VZFileHandleNetworkDeviceAttachment, VZFileHandleSerialPortAttachment,
    VZGenericPlatformConfiguration, VZLinuxBootLoader, VZMACAddress, VZMultipleDirectoryShare,
    VZSharedDirectory, VZVirtioBlockDeviceConfiguration,
    VZVirtioConsoleDeviceSerialPortConfiguration, VZVirtioEntropyDeviceConfiguration,
    VZVirtioFileSystemDevice, VZVirtioFileSystemDeviceConfiguration,
    VZVirtioNetworkDeviceConfiguration, VZVirtioSocketConnection, VZVirtioSocketDevice,
    VZVirtioSocketDeviceConfiguration, VZVirtualMachine, VZVirtualMachineConfiguration,
    VZVirtualMachineState,
};
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use crate::config::{HostLimits, MachineConfig, Share, check_kernel_image, entitlement_granted};
use crate::console::ConsoleTail;
use crate::delegate::{StopRecord, VmDelegate, error_message, record_stop};
use crate::error::{ConfigPart, StopOutcome, StopReason, UnsupportedReason, VmError};
use crate::queue::{OnQueue, VmQueue};
use crate::stop::{ForcedStop, FrameworkState, stop_outcome};

/// How long `connect` waits between attempts.
const CONNECT_RETRY: Duration = Duration::from_millis(20);
/// How long `stop` waits for the forced stop: for the queue to run its calls and for the
/// framework's completion handler to answer.
const FORCE_STOP_WAIT: Duration = Duration::from_secs(5);
/// The network pair's buffers: the framework reads whole frames, so the receiving side holds
/// several.
const NET_SEND_BUFFER: usize = 1 << 20;
const NET_RECEIVE_BUFFER: usize = 4 << 20;
/// The largest Ethernet frame without its check sequence, which each buffer must hold.
const ETHERNET_FRAME_BYTES: usize = 1514;
/// The program that shows a binary's entitlements, never looked up on `PATH`.
const CODESIGN: &str = "/usr/bin/codesign";
/// How much of the console one read takes.
const CONSOLE_READ_BYTES: usize = 4096;

/// Whether this host and this binary can run a machine: an Apple Silicon Mac with macOS 13 or
/// later where the framework supports virtualization, and a binary signed with the virtualization
/// entitlement. The entitlement is read once per process.
///
/// # Errors
///
/// [`VmError::Unsupported`] and [`VmError::EntitlementMissing`].
pub fn check_supported() -> Result<(), VmError> {
    static ENTITLED: OnceLock<Result<(), PathBuf>> = OnceLock::new();
    if !cfg!(target_arch = "aarch64") {
        return Err(VmError::Unsupported {
            reason: UnsupportedReason::NotAppleSilicon,
        });
    }
    let thirteen = NSOperatingSystemVersion {
        majorVersion: 13,
        minorVersion: 0,
        patchVersion: 0,
    };
    if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(thirteen) {
        return Err(VmError::Unsupported {
            reason: UnsupportedReason::OsTooOld,
        });
    }
    if !virtualization_supported() {
        return Err(VmError::Unsupported {
            reason: UnsupportedReason::VirtualizationUnavailable,
        });
    }
    ENTITLED
        .get_or_init(entitlement)
        .clone()
        .map_err(|binary| VmError::EntitlementMissing { binary })
}

#[expect(unsafe_code, reason = "a class-level query of the framework")]
fn virtualization_supported() -> bool {
    // SAFETY: `isSupported` is a class property that touches no machine.
    unsafe { VZVirtualMachine::isSupported() }
}

/// Whether the running binary has the entitlement, as `codesign` shows it; the binary's path
/// otherwise.
fn entitlement() -> Result<(), PathBuf> {
    let binary = std::env::current_exe().unwrap_or_default();
    let shown = Command::new(CODESIGN)
        .args(["-d", "--entitlements", "-", "--xml"])
        .arg(&binary)
        .output();
    match shown {
        Ok(output) if entitlement_granted(&output.stdout) => Ok(()),
        _ => Err(binary),
    }
}

/// The CPUs and memory a machine may have on this host.
///
/// # Errors
///
/// None on macOS; the stub's [`VmError::Unsupported`] elsewhere.
#[expect(unsafe_code, reason = "class-level queries of the framework")]
pub fn host_limits() -> Result<HostLimits, VmError> {
    let to_u32 = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
    // SAFETY: the allowed ranges are class properties that touch no machine.
    let (cpus, memory) = unsafe {
        (
            VZVirtualMachineConfiguration::minimumAllowedCPUCount()
                ..=VZVirtualMachineConfiguration::maximumAllowedCPUCount(),
            VZVirtualMachineConfiguration::minimumAllowedMemorySize()
                ..=VZVirtualMachineConfiguration::maximumAllowedMemorySize(),
        )
    };
    let info = NSProcessInfo::processInfo();
    Ok(HostLimits {
        cpus: to_u32(*cpus.start())..=to_u32(*cpus.end()),
        memory_bytes: memory,
        host_cpus: to_u32(info.processorCount()),
        host_memory_bytes: info.physicalMemory(),
    })
}

/// What the machine is made of, used and released only on its queue.
struct Parts {
    machine: Retained<VZVirtualMachine>,
    /// The framework holds its delegate weakly, so the machine keeps it.
    _delegate: Retained<VmDelegate>,
    socket: Retained<VZVirtioSocketDevice>,
    file_system: Retained<VZVirtioFileSystemDevice>,
}

/// A machine of the framework.
pub(crate) struct Framework {
    queue: VmQueue,
    /// Taken only by `Drop`, which hands it to the queue.
    parts: Option<Arc<OnQueue<Parts>>>,
    started: watch::Receiver<Option<Result<(), String>>>,
    stop_record: StopRecord,
    console: Arc<Mutex<ConsoleTail>>,
    /// Serializes stops.
    stopping: tokio::sync::Mutex<()>,
}

/// The stop's reason, once one is recorded; `Requested` when the record is gone with its machine.
fn stopped(record: &StopRecord) -> Pin<Box<dyn Future<Output = StopReason> + Send>> {
    let mut record = record.subscribe();
    Box::pin(async move {
        match record.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or(StopReason::Requested),
            Err(_) => StopReason::Requested,
        }
    })
}

impl Framework {
    pub(crate) async fn start(config: MachineConfig) -> Result<(Self, Option<OwnedFd>), VmError> {
        check_supported()?;
        check_kernel_image(&config.kernel)?;
        let (cpus, memory_bytes) = host_limits()?.clamp(config.cpus, config.memory_bytes);
        let console = Arc::new(Mutex::new(ConsoleTail::default()));
        let console_writer = drain_console(Arc::clone(&console))?;
        let (host_network, guest_network) = if config.network {
            let (host, guest) = network_pair()?;
            (Some(host), Some(guest))
        } else {
            (None, None)
        };
        let queue = VmQueue::new();
        let stop_record: StopRecord = Arc::new(watch::Sender::new(None));
        let build = Build {
            config,
            cpus,
            memory_bytes,
            console: console_writer,
            network: guest_network,
            queue: queue.clone(),
            stop_record: Arc::clone(&stop_record),
        };
        let parts = Arc::new(queue.run(move || build.run().map(OnQueue::new)).await?);
        let (answer, started) = watch::channel(None);
        let starting = Arc::clone(&parts);
        queue.post(move || start_on_queue(&starting, answer));
        Ok((
            Self {
                queue,
                parts: Some(parts),
                started,
                stop_record,
                console,
                stopping: tokio::sync::Mutex::new(()),
            },
            host_network,
        ))
    }

    fn parts(&self) -> Arc<OnQueue<Parts>> {
        Arc::clone(self.parts.as_ref().expect("parts are taken only by Drop"))
    }

    fn recorded(&self) -> Option<StopReason> {
        self.stop_record.borrow().clone()
    }

    pub(crate) fn started(&self) -> impl Future<Output = Result<(), VmError>> + Send + 'static {
        let mut started = self.started.clone();
        async move {
            match started.wait_for(Option::is_some).await {
                // `wait_for` returned only once an answer is there.
                Ok(answer) => answer
                    .clone()
                    .unwrap_or(Ok(()))
                    .map_err(|message| VmError::StartFailed { message }),
                Err(_) => Err(VmError::StartFailed {
                    message: "the framework dropped the start's handler".to_owned(),
                }),
            }
        }
    }

    pub(crate) async fn connect(&self, port: u32, deadline: Duration) -> Result<OwnedFd, VmError> {
        let until = Instant::now() + deadline;
        let unreachable = VmError::GuestUnreachable {
            port,
            waited: deadline,
        };
        loop {
            if let Some(reason) = self.recorded() {
                return Err(VmError::Stopped { reason });
            }
            let (answer, connected) = oneshot::channel();
            let parts = self.parts();
            self.queue
                .post(move || connect_on_queue(&parts, port, answer));
            tokio::select! {
                connected = connected => {
                    if let Ok(Ok(fd)) = connected {
                        return Ok(fd);
                    }
                }
                reason = stopped(&self.stop_record) => return Err(VmError::Stopped { reason }),
                () = sleep_until(until) => return Err(unreachable),
            }
            tokio::select! {
                () = sleep(CONNECT_RETRY) => {}
                () = sleep_until(until) => return Err(unreachable),
            }
        }
    }

    pub(crate) async fn set_shares(&self, shares: Vec<Share>) -> Result<(), VmError> {
        if let Some(reason) = self.recorded() {
            return Err(VmError::Stopped { reason });
        }
        let parts = self.parts();
        self.queue
            .run(move || replace_shares(&parts, &shares))
            .await
    }

    pub(crate) fn stopped(&self) -> impl Future<Output = StopReason> + Send + 'static {
        stopped(&self.stop_record)
    }

    pub(crate) fn console_tail(&self) -> Vec<u8> {
        self.console
            .lock()
            .expect("the console's lock is never poisoned")
            .to_bytes()
    }

    pub(crate) async fn stop(&self, grace: Duration) -> StopOutcome {
        let _serial = self.stopping.lock().await;
        if self.recorded().is_some() {
            return StopOutcome::Stopped;
        }
        let _ = timeout(grace, stopped(&self.stop_record)).await;
        if self.recorded().is_some() {
            return StopOutcome::Stopped;
        }
        let deadline = Instant::now() + FORCE_STOP_WAIT;
        let (answer, answered) = oneshot::channel();
        let parts = self.parts();
        let asked = timeout_at(
            deadline,
            self.queue.run(move || force_stop_on_queue(&parts, answer)),
        )
        .await;
        let forced = match asked {
            Err(_) => ForcedStop::NoAnswer,
            Ok(false) => ForcedStop::NotAsked,
            Ok(true) => tokio::select! {
                answer = timeout_at(deadline, answered) => match answer {
                    Ok(Ok(error)) => ForcedStop::Answered(error),
                    _ => ForcedStop::NoAnswer,
                },
                _ = stopped(&self.stop_record) => ForcedStop::NoAnswer,
            },
        };
        let parts = self.parts();
        let state = timeout_at(deadline, self.queue.run(move || state_on_queue(&parts)))
            .await
            .unwrap_or(FrameworkState::Other);
        let outcome = stop_outcome(self.recorded().as_ref(), &forced, state);
        if outcome == StopOutcome::Stopped {
            record_stop(&self.stop_record, StopReason::Requested);
        }
        outcome
    }
}

impl Drop for Framework {
    /// Posts a forced stop, never confirmed, and releases the machine on its queue; only a panic
    /// reaches this with a machine that runs, since every owner stops it first.
    fn drop(&mut self) {
        if let Some(parts) = self.parts.take() {
            self.queue.post(move || {
                let (answer, _) = oneshot::channel();
                force_stop_on_queue(&parts, answer);
                drop(parts);
            });
        }
    }
}

/// What the queue's build of the machine takes.
struct Build {
    config: MachineConfig,
    cpus: u32,
    memory_bytes: u64,
    console: OwnedFd,
    network: Option<OwnedFd>,
    queue: VmQueue,
    stop_record: StopRecord,
}

impl Build {
    /// Builds and validates the machine; runs on its queue.
    #[expect(
        unsafe_code,
        reason = "the framework's configuration objects and machine"
    )]
    fn run(self) -> Result<Parts, VmError> {
        let config = &self.config;
        let invalid =
            |part: ConfigPart| move |message: String| VmError::InvalidConfig { part, message };
        let kernel = file_url(&config.kernel).map_err(invalid(ConfigPart::Kernel))?;
        let initrd = file_url(&config.initrd).map_err(invalid(ConfigPart::Kernel))?;
        let disk = file_url(&config.disk).map_err(invalid(ConfigPart::Disk))?;
        let file_system = file_system_device(&config.share_tag, &config.shares)?;
        // SAFETY: every object below is made and configured on this machine's queue, which this
        // closure runs on, with arguments of the types each method declares.
        unsafe {
            let boot = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &kernel);
            boot.setInitialRamdiskURL(Some(&initrd));
            boot.setCommandLine(&NSString::from_str(&config.command_line));

            let configuration = VZVirtualMachineConfiguration::new();
            configuration.setBootLoader(Some(&boot));
            configuration.setPlatform(&VZGenericPlatformConfiguration::new());
            configuration.setCPUCount(usize::try_from(self.cpus).unwrap_or(usize::MAX));
            configuration.setMemorySize(self.memory_bytes);

            let attachment =
                VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
                    VZDiskImageStorageDeviceAttachment::alloc(),
                    &disk,
                    false,
                    VZDiskImageCachingMode::Cached,
                    VZDiskImageSynchronizationMode::Fsync,
                )
                .map_err(|error| VmError::InvalidConfig {
                    part: ConfigPart::Disk,
                    message: error_message(&error),
                })?;
            let block = VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                &attachment,
            );
            configuration.setStorageDevices(&NSArray::from_retained_slice(&[block.into_super()]));
            configuration.setDirectorySharingDevices(&NSArray::from_retained_slice(&[
                file_system.into_super()
            ]));
            configuration.setSocketDevices(&NSArray::from_retained_slice(&[
                VZVirtioSocketDeviceConfiguration::new().into_super(),
            ]));

            if let Some(network) = self.network {
                let device = VZVirtioNetworkDeviceConfiguration::new();
                device.setMACAddress(&VZMACAddress::randomLocallyAdministeredAddress());
                let attachment = VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
                    VZFileHandleNetworkDeviceAttachment::alloc(),
                    &file_handle(network),
                );
                device.setAttachment(Some(&attachment));
                configuration
                    .setNetworkDevices(&NSArray::from_retained_slice(&[device.into_super()]));
            }

            let console = VZVirtioConsoleDeviceSerialPortConfiguration::new();
            let output =
                VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                    VZFileHandleSerialPortAttachment::alloc(),
                    None,
                    Some(&file_handle(self.console)),
                );
            console.setAttachment(Some(&output));
            configuration.setSerialPorts(&NSArray::from_retained_slice(&[console.into_super()]));
            configuration.setEntropyDevices(&NSArray::from_retained_slice(&[
                VZVirtioEntropyDeviceConfiguration::new().into_super(),
            ]));

            configuration
                .validateWithError()
                .map_err(|error| VmError::InvalidConfig {
                    part: ConfigPart::Machine,
                    message: error_message(&error),
                })?;

            let machine = VZVirtualMachine::initWithConfiguration_queue(
                VZVirtualMachine::alloc(),
                &configuration,
                self.queue.as_dispatch(),
            );
            let delegate = VmDelegate::new(self.stop_record);
            machine.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let socket = machine
                .socketDevices()
                .firstObject()
                .and_then(|device| device.downcast::<VZVirtioSocketDevice>().ok())
                .ok_or_else(|| VmError::InvalidConfig {
                    part: ConfigPart::Machine,
                    message: "the machine has no vsock device".to_owned(),
                })?;
            let file_system = machine
                .directorySharingDevices()
                .firstObject()
                .and_then(|device| device.downcast::<VZVirtioFileSystemDevice>().ok())
                .ok_or_else(|| VmError::InvalidConfig {
                    part: ConfigPart::Machine,
                    message: "the machine has no virtiofs device".to_owned(),
                })?;
            Ok(Parts {
                machine,
                _delegate: delegate,
                socket,
                file_system,
            })
        }
    }
}

/// A file URL of `path`.
fn file_url(path: &Path) -> Result<Retained<NSURL>, String> {
    NSURL::from_file_path(path).ok_or_else(|| format!("{} has no file URL", path.display()))
}

/// A file handle that owns `fd` and closes it when released.
fn file_handle(fd: OwnedFd) -> Retained<NSFileHandle> {
    NSFileHandle::initWithFileDescriptor_closeOnDealloc(
        NSFileHandle::alloc(),
        fd.into_raw_fd(),
        true,
    )
}

/// The virtiofs device with `tag` and the multiple-directory share of `shares`, each name and the
/// tag checked by the framework's validators first, since an invalid one raises an Objective-C
/// exception; runs on the machine's queue.
pub(crate) fn file_system_device(
    tag: &str,
    shares: &[Share],
) -> Result<Retained<VZVirtioFileSystemDeviceConfiguration>, VmError> {
    let tag = NSString::from_str(tag);
    check_tag(&tag)?;
    let share = directory_share(shares)?;
    Ok(new_file_system_device(&tag, &share))
}

#[expect(unsafe_code, reason = "a class-level validator of the framework")]
fn check_tag(tag: &NSString) -> Result<(), VmError> {
    // SAFETY: `validateTag:error:` is a class method that takes any string.
    unsafe { VZVirtioFileSystemDeviceConfiguration::validateTag_error(tag) }.map_err(|error| {
        VmError::InvalidConfig {
            part: ConfigPart::Share,
            message: format!("the tag {tag} is refused: {}", error_message(&error)),
        }
    })
}

#[expect(unsafe_code, reason = "the framework's configuration objects")]
fn new_file_system_device(
    tag: &NSString,
    share: &VZMultipleDirectoryShare,
) -> Retained<VZVirtioFileSystemDeviceConfiguration> {
    // SAFETY: on the machine's queue, with a tag the validator accepted.
    unsafe {
        let device = VZVirtioFileSystemDeviceConfiguration::initWithTag(
            VZVirtioFileSystemDeviceConfiguration::alloc(),
            tag,
        );
        device.setShare(Some(share));
        device
    }
}

/// The multiple-directory share of `shares`, each directory read only or not on the host; each
/// name goes through the framework's validator first, and two shares of one name are refused.
/// Runs on the machine's queue.
#[expect(
    unsafe_code,
    reason = "the framework's share objects and its name validator"
)]
pub(crate) fn directory_share(
    shares: &[Share],
) -> Result<Retained<VZMultipleDirectoryShare>, VmError> {
    let refused = |name: &str, why: String| VmError::InvalidConfig {
        part: ConfigPart::Share,
        message: format!("the share {name:?} is refused: {why}"),
    };
    let mut names = Vec::with_capacity(shares.len());
    let mut directories = Vec::with_capacity(shares.len());
    let mut seen = HashSet::with_capacity(shares.len());
    for share in shares {
        let name = NSString::from_str(&share.name);
        // SAFETY: `validateName:error:` is a class method that takes any string.
        unsafe { VZMultipleDirectoryShare::validateName_error(&name) }
            .map_err(|error| refused(&share.name, error_message(&error)))?;
        if !seen.insert(share.name.as_str()) {
            return Err(refused(
                &share.name,
                "another share has its name".to_owned(),
            ));
        }
        let url = NSURL::from_directory_path(&share.path).ok_or_else(|| {
            refused(
                &share.name,
                format!("{} has no file URL", share.path.display()),
            )
        })?;
        // SAFETY: on the machine's queue, with a directory URL.
        let directory = unsafe {
            VZSharedDirectory::initWithURL_readOnly(
                VZSharedDirectory::alloc(),
                &url,
                share.read_only,
            )
        };
        names.push(name);
        directories.push(directory);
    }
    let keys: Vec<&NSString> = names.iter().map(|name| &**name).collect();
    let dictionary = NSDictionary::from_retained_objects(&keys, &directories);
    // SAFETY: on the machine's queue; every key went through the validator.
    Ok(unsafe {
        VZMultipleDirectoryShare::initWithDirectories(
            VZMultipleDirectoryShare::alloc(),
            &dictionary,
        )
    })
}

/// Starts the machine; its answer goes to `answer`. Runs on the machine's queue.
#[expect(unsafe_code, reason = "the framework's start")]
fn start_on_queue(parts: &OnQueue<Parts>, answer: watch::Sender<Option<Result<(), String>>>) {
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the framework passes nil or a valid error.
        let result = match unsafe { error.as_ref() } {
            None => Ok(()),
            Some(error) => Err(error_message(error)),
        };
        answer.send_replace(Some(result));
    });
    // SAFETY: on the machine's queue.
    unsafe { parts.get().machine.startWithCompletionHandler(&handler) };
}

/// Asks the vsock device for a connection to `port`; a duplicate of its descriptor, or the error,
/// goes to `answer`. Runs on the machine's queue.
#[expect(
    unsafe_code,
    reason = "the framework's vsock connection and its descriptor"
)]
fn connect_on_queue(
    parts: &OnQueue<Parts>,
    port: u32,
    answer: oneshot::Sender<Result<OwnedFd, String>>,
) {
    let answer = Mutex::new(Some(answer));
    let handler = RcBlock::new(
        move |connection: *mut VZVirtioSocketConnection, error: *mut NSError| {
            // SAFETY: the framework passes nil or valid objects, on the machine's queue.
            let result = match unsafe { (connection.as_ref(), error.as_ref()) } {
                (Some(connection), _) => {
                    // The framework closes its own descriptor with the connection, so the
                    // caller gets a duplicate.
                    // SAFETY: the descriptor is open while the connection is.
                    let fd = unsafe { connection.fileDescriptor() };
                    let duplicate = if fd < 0 {
                        Err("the connection is closed".to_owned())
                    } else {
                        // SAFETY: `fd` is the connection's open descriptor, borrowed only here.
                        unsafe { BorrowedFd::borrow_raw(fd) }
                            .try_clone_to_owned()
                            .map_err(|error| error.to_string())
                    };
                    // SAFETY: on the machine's queue.
                    unsafe { connection.close() };
                    duplicate
                }
                (None, Some(error)) => Err(error_message(error)),
                (None, None) => {
                    Err("the framework gave neither a connection nor an error".to_owned())
                }
            };
            if let Some(answer) = answer.lock().ok().and_then(|mut answer| answer.take()) {
                let _ = answer.send(result);
            }
        },
    );
    // SAFETY: on the machine's queue.
    unsafe {
        parts
            .get()
            .socket
            .connectToPort_completionHandler(port, &handler);
    }
}

/// Replaces the running machine's shares. Runs on the machine's queue.
#[expect(unsafe_code, reason = "the framework's virtiofs device")]
fn replace_shares(parts: &OnQueue<Parts>, shares: &[Share]) -> Result<(), VmError> {
    let share = directory_share(shares)?;
    // SAFETY: on the machine's queue.
    unsafe { parts.get().file_system.setShare(Some(&share)) };
    Ok(())
}

/// Asks the framework to stop the machine by force when `canStop` allows it, its answer going to
/// `answer`, and says whether it asked. Runs on the machine's queue.
#[expect(unsafe_code, reason = "the framework's forced stop")]
fn force_stop_on_queue(parts: &OnQueue<Parts>, answer: oneshot::Sender<Option<String>>) -> bool {
    let machine = &parts.get().machine;
    // SAFETY: on the machine's queue.
    if !unsafe { machine.canStop() } {
        return false;
    }
    let answer = Mutex::new(Some(answer));
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the framework passes nil or a valid error.
        let error = unsafe { error.as_ref() }.map(error_message);
        if let Some(answer) = answer.lock().ok().and_then(|mut answer| answer.take()) {
            let _ = answer.send(error);
        }
    });
    // SAFETY: on the machine's queue.
    unsafe { machine.stopWithCompletionHandler(&handler) };
    true
}

/// The framework's state of the machine. Runs on the machine's queue.
#[expect(unsafe_code, reason = "the framework's state")]
fn state_on_queue(parts: &OnQueue<Parts>) -> FrameworkState {
    // SAFETY: on the machine's queue.
    match unsafe { parts.get().machine.state() } {
        VZVirtualMachineState::Starting => FrameworkState::Starting,
        VZVirtualMachineState::Running => FrameworkState::Running,
        VZVirtualMachineState::Stopping => FrameworkState::Stopping,
        VZVirtualMachineState::Stopped => FrameworkState::Stopped,
        VZVirtualMachineState::Error => FrameworkState::Error,
        _ => FrameworkState::Other,
    }
}

/// The console's pipe, whose read end a thread drains into `tail`, so a guest that prints while
/// the runtime is busy never blocks; gives the write end, which the framework writes.
fn drain_console(tail: Arc<Mutex<ConsoleTail>>) -> Result<OwnedFd, VmError> {
    let failed = |error: io::Error| VmError::InvalidConfig {
        part: ConfigPart::Console,
        message: error.to_string(),
    };
    let (mut reader, writer) = io::pipe().map_err(failed)?;
    std::thread::Builder::new()
        .name("pandra-vm-console".to_owned())
        .spawn(move || {
            let mut buffer = [0_u8; CONSOLE_READ_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(read) => {
                        if let Ok(mut tail) = tail.lock() {
                            tail.push(&buffer[..read]);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        })
        .map_err(failed)?;
    Ok(writer.into())
}

/// The network device's datagram socket pair, the host's end first, with buffers that hold
/// frames.
pub(crate) fn network_pair() -> Result<(OwnedFd, OwnedFd), VmError> {
    let failed = |message: String| VmError::InvalidConfig {
        part: ConfigPart::Network,
        message,
    };
    let (host, guest) = UnixDatagram::pair().map_err(|error| failed(error.to_string()))?;
    let (host, guest): (OwnedFd, OwnedFd) = (host.into(), guest.into());
    for fd in [host.as_fd(), guest.as_fd()] {
        let sizes = set_buffers(fd).map_err(|error| failed(error.to_string()))?;
        if sizes.0 < ETHERNET_FRAME_BYTES || sizes.1 < ETHERNET_FRAME_BYTES {
            return Err(failed(format!(
                "the socket's buffers ({} and {} bytes) hold no frame of {ETHERNET_FRAME_BYTES} bytes",
                sizes.0, sizes.1
            )));
        }
    }
    Ok((host, guest))
}

/// Sets `fd`'s send and receive buffers and reads them back.
fn set_buffers(fd: BorrowedFd<'_>) -> rustix::io::Result<(usize, usize)> {
    use rustix::net::sockopt;
    sockopt::set_socket_send_buffer_size(fd, NET_SEND_BUFFER)?;
    sockopt::set_socket_recv_buffer_size(fd, NET_RECEIVE_BUFFER)?;
    Ok((
        sockopt::socket_send_buffer_size(fd)?,
        sockopt::socket_recv_buffer_size(fd)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn share_names() {
        let share = |name: &str| Share {
            name: name.to_owned(),
            path: std::env::temp_dir(),
            read_only: true,
        };
        let rows: [(&str, &str, Vec<Share>, bool); 6] = [
            (
                "a long name",
                "pandra",
                vec![share("s0123456789abcdef")],
                true,
            ),
            ("empty", "pandra", vec![share("")], false),
            ("a slash", "pandra", vec![share("a/b")], false),
            (
                "two of one name",
                "pandra",
                vec![share("a"), share("a")],
                false,
            ),
            ("an empty tag", "", vec![share("a")], false),
            (
                "the tag pandra and two names",
                "pandra",
                vec![share("a"), share("b")],
                true,
            ),
        ];
        let queue = VmQueue::new();
        for (name, tag, shares, accepted) in rows {
            let got = queue
                .run(move || file_system_device(tag, &shares).map(drop))
                .await;
            match got {
                Ok(()) => assert!(accepted, "{name}: accepted"),
                Err(VmError::InvalidConfig {
                    part: ConfigPart::Share,
                    ..
                }) => assert!(!accepted, "{name}: {got:?}"),
                Err(other) => panic!("{name}: {other:?}"),
            }
        }
    }

    #[test]
    fn network_buffers() {
        let (host, guest) = network_pair().expect("the pair");
        let (host, guest) = (UnixDatagram::from(host), UnixDatagram::from(guest));
        // A buffer too small for the frames fails the send rather than blocking it.
        guest.set_nonblocking(true).expect("nonblocking");
        let frame = [7_u8; ETHERNET_FRAME_BYTES];
        for _ in 0..8 {
            assert_eq!(
                guest.send(&frame).expect("send"),
                ETHERNET_FRAME_BYTES,
                "a whole frame"
            );
        }
        let mut buffer = [0_u8; 2 * ETHERNET_FRAME_BYTES];
        for _ in 0..8 {
            assert_eq!(
                host.recv(&mut buffer).expect("recv"),
                ETHERNET_FRAME_BYTES,
                "a whole frame"
            );
        }
    }
}
