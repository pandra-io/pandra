//! Tests that boot a VM through Virtualization.framework, on a Mac only: each runs in a signed copy
//! of this binary that `PANDRA_VM_TEST_BIN` names, since only a binary with the virtualization
//! entitlement can start a machine, and boots the pinned kernel with the guest's Pandra from
//! `PANDRA_VM_TEST_GUEST` on a clone of the base image's root disk, which the first test fills
//! `PANDRA_VM_TEST_CACHE` with. They are the only tests that reach a registry, and they print what
//! they measure.

use std::ffi::OsString;
use std::fs::{self, File};
use std::future::Future;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pandra_backend::{
    BackendError, ExitStatus, FileLocations, GuestChannel, GuestSide, HarnessProcess, bind_bridge,
    launch, process_spec, serve_bridge,
};
use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};
use pandra_guest::boot::{
    BOOT_FILE, BootConfig, GUEST_RUN_DIR, GUEST_SSH_PORT, GuestUser, RUN_SHARE, SHARE_TAG,
    STOP_USER, ShareMount,
};
use pandra_harness::{FileRole, LaunchArg, LaunchDescription, StdioMode};
use pandra_http::{HttpClient, NetPolicy, RetryPolicy, TimeoutPolicy};
use pandra_image::{Compression, DISK_BYTES, ImageLimits, Layer, write_initrd, write_root_disk};
use pandra_oci::{CredentialChain, LayerCompression, OciClient, RegistryHost, Session};
use pandra_protocol::Reference;
use pandra_test_support::TempDir;
use pandra_vm::{
    KERNEL_COMMAND_LINE, Machine, MachineConfig, Share, StopOutcome, StopReason, VmError, pins,
};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::time::{Instant, timeout};

/// Set in the signed copy, which runs a test's body.
const CHILD: &str = "PANDRA_VM_TEST_CHILD";
/// The file the signed copy writes the test's name into once its body ran to its end.
const DONE: &str = "PANDRA_VM_TEST_DONE";
/// How long a boot may take, as the run's `BOOT_TIMEOUT`.
const BOOT_DEADLINE: Duration = Duration::from_secs(30);
/// How long the bridge tries the guest's SSH port for one connection, as a run's bridge does.
const BRIDGE_CONNECT: Duration = Duration::from_secs(5);
/// The guest user's home, which the base image has.
const GUEST_HOME: &str = "/home/agent";

/// Runs `body` in the signed copy of this binary, or, in that copy, runs it.
fn in_signed_copy<F: Future<Output = ()>>(name: &str, body: impl FnOnce() -> F) {
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(body());
        // A copy that ran no test, such as a stale one without this test, writes no mark.
        fs::write(input(DONE), name).expect("the mark of a body that ran");
        return;
    }
    let binary = input("PANDRA_VM_TEST_BIN");
    let marks = TempDir::new();
    let done = marks.path().join("done");
    let status = Command::new(&binary)
        .args([
            "--ignored",
            "--exact",
            &format!("boot::{name}"),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env(DONE, &done)
        .status()
        .expect("the signed copy runs");
    assert!(
        status.success(),
        "boot::{name} in {}: {status}",
        binary.display()
    );
    assert_eq!(
        fs::read_to_string(&done).ok().as_deref(),
        Some(name),
        "boot::{name} ran to its end in {}",
        binary.display()
    );
}

/// The path the variable `name` gives; the test fails naming it when it is not set.
fn input(name: &str) -> PathBuf {
    let Some(value) = std::env::var_os(name) else {
        panic!("{name} is not set: see the plan's Verification setup");
    };
    PathBuf::from(value)
}

/// The root disk of the pinned base image in the cache, pulled anonymously and written once,
/// under the pin's digest, so a cache filled for an earlier pin is never booted.
async fn root_disk() -> PathBuf {
    let (_, digest) = pins()
        .base_image
        .split_once('@')
        .expect("the base image is pinned by digest");
    let cache = input("PANDRA_VM_TEST_CACHE").join(digest);
    fs::create_dir_all(&cache).expect("the cache");
    let disk = cache.join("disk.img");
    // Tests run side by side, each in its own process.
    let lock = File::create(cache.join("lock")).expect("the cache's lock");
    lock.lock().expect("lock the cache");
    if !disk.exists() {
        pull_base_image(&cache, &disk).await;
    }
    disk
}

/// Pulls `pins().base_image` without a login and writes its root disk at `disk`.
async fn pull_base_image(cache: &Path, disk: &Path) {
    let home = cache.join("home");
    fs::create_dir_all(&home).expect("a home for the registry client");
    let env = EnvVars::from_vars([(OsString::from("HOME"), home.into_os_string())]);
    let dirs = Dirs::from_env(&env).expect("dirs");
    let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
    let http = HttpClient::new(&policy, TimeoutPolicy::default(), RetryPolicy::default())
        .expect("a client");
    let cancel = CancelToken::new();
    let client = OciClient {
        http: &http,
        chain: CredentialChain {
            env: &env,
            dirs: &dirs,
            cancel: &cancel,
        },
        cancel: &cancel,
    };
    let Ok(Reference::Oci(image)) = Reference::parse(pins().base_image) else {
        panic!("the pin {} is an OCI reference", pins().base_image);
    };
    let mut session = Session::new(RegistryHost::of(&image));
    let manifest = client
        .resolve_image(&mut session, &image)
        .await
        .expect("the base image resolves");
    let mut paths = Vec::new();
    for (index, layer) in manifest.layers.iter().enumerate() {
        let path = cache.join(format!("layer-{index}"));
        client
            .fetch_layer(
                &mut session,
                &image.repository,
                layer,
                &path,
                &mut |_, _| {},
            )
            .await
            .expect("a layer downloads");
        let compression = match layer.compression {
            LayerCompression::Gzip => Compression::Gzip,
            LayerCompression::Zstd => Compression::Zstd,
        };
        paths.push((path, compression));
    }
    let layers: Vec<Layer<'_>> = paths
        .iter()
        .zip(&manifest.config.diff_ids)
        .map(|((path, compression), diff_id)| Layer {
            path,
            compression: *compression,
            diff_id: *diff_id,
        })
        .collect();
    let partial = cache.join("disk.img.partial");
    write_root_disk(
        &layers,
        &partial,
        DISK_BYTES,
        &ImageLimits::default(),
        &cancel,
    )
    .expect("the root disk");
    fs::rename(&partial, disk).expect("publish the root disk");
}

/// What a test's machine has besides the run share.
#[derive(Default)]
struct Options {
    shares: Vec<Share>,
    network: bool,
    /// The disk to boot, a fresh clone of the cache's when none.
    disk: Option<PathBuf>,
}

/// A started machine with its channel and the files it reads.
struct Vm {
    disk: PathBuf,
    run_dir: PathBuf,
    channel: GuestChannel,
    machine: Arc<Machine>,
    network: Option<std::os::fd::OwnedFd>,
    /// When the deadline was taken, where a run's `start_vm` takes it, and when `start` was called.
    taken: Instant,
    start_called: Instant,
    processes: u32,
}

impl Vm {
    /// Writes the boot file into a new run directory under `dir` and starts the machine, with a
    /// channel whose deadline is taken first, as a run's start takes it.
    async fn start(dir: &Path, options: Options) -> Vm {
        // The session's disk and the RAM disk are ready before a run's start takes its deadline.
        let disk = if let Some(disk) = options.disk {
            disk
        } else {
            let disk = dir.join("disk.img");
            fs::copy(root_disk().await, &disk).expect("clone the root disk");
            disk
        };
        let initrd = dir.join("initrd");
        if !initrd.exists() {
            write_initrd(&input("PANDRA_VM_TEST_GUEST"), &initrd).expect("the RAM disk");
        }
        let taken = Instant::now();
        // A directory of each boot's own, so a test can boot its disk again.
        let boot = (0..16)
            .map(|index| dir.join(format!("boot-{index}")))
            .find(|boot| fs::create_dir(boot).is_ok())
            .expect("a boot directory");
        let run_dir = boot.join("run");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&run_dir)
            .expect("the run directory");
        let (channel, ssh) = GuestChannel::create(
            &boot.join("ssh"),
            &boot.join("bridge.sock"),
            &GuestSide {
                user: "agent",
                stop_user: STOP_USER,
                run_dir: Path::new(GUEST_RUN_DIR),
            },
            taken + BOOT_DEADLINE,
        )
        .await
        .expect("the channel");
        let owner = fs::metadata(dir).expect("the test's directory");
        let config = BootConfig {
            hostname: "pandra".to_owned(),
            time: SystemTime::now(),
            network: None,
            user: GuestUser {
                name: "agent".to_owned(),
                uid: owner.uid(),
                gid: owner.gid(),
                home: PathBuf::from(GUEST_HOME),
            },
            mounts: vec![ShareMount {
                name: RUN_SHARE.to_owned(),
                path: run_dir.clone(),
                read_only: true,
            }],
            files: Vec::new(),
            ssh,
            ca_certificate: None,
        };
        fs::write(
            run_dir.join(BOOT_FILE),
            serde_json::to_vec(&config).expect("the boot file"),
        )
        .expect("write the boot file");
        let mut shares = vec![Share {
            name: RUN_SHARE.to_owned(),
            path: run_dir.clone(),
            read_only: true,
        }];
        shares.extend(options.shares);
        let start_called = Instant::now();
        let started = Machine::start(MachineConfig {
            kernel: input("PANDRA_VM_TEST_KERNEL"),
            initrd,
            command_line: KERNEL_COMMAND_LINE.replace(" quiet", ""),
            cpus: 2,
            memory_bytes: 1 << 30,
            disk: disk.clone(),
            share_tag: SHARE_TAG.to_owned(),
            shares,
            network: options.network,
        })
        .await
        .expect("the machine starts");
        Vm {
            disk,
            run_dir,
            channel,
            machine: Arc::new(started.machine),
            network: started.network,
            taken,
            start_called,
            processes: 0,
        }
    }

    /// Starts the machine and waits until the guest's SSH server answers.
    async fn boot(dir: &Path, options: Options) -> Vm {
        let vm = Vm::start(dir, options).await;
        vm.machine.started().await.expect("the framework starts it");
        let listener = bind_bridge(&vm.run_dir.parent().expect("a parent").join("bridge.sock"))
            .expect("the bridge");
        let machine = Arc::clone(&vm.machine);
        tokio::spawn(serve_bridge(listener, move || {
            let machine = Arc::clone(&machine);
            async move {
                let fd = machine
                    .connect(GUEST_SSH_PORT, BRIDGE_CONNECT)
                    .await
                    .map_err(std::io::Error::other)?;
                let stream = std::os::unix::net::UnixStream::from(fd);
                stream.set_nonblocking(true)?;
                tokio::net::UnixStream::from_std(stream)
            }
        }));
        let ready = vm.channel.wait_ready(vm.taken + BOOT_DEADLINE).await;
        if let Err(error) = ready {
            panic!(
                "the guest's sshd did not answer: {error}\n{}",
                String::from_utf8_lossy(&vm.machine.console_tail())
            );
        }
        vm
    }

    /// Starts `script` with `/bin/sh -c` as the guest user over SSH, on pipes.
    fn launch(&mut self, script: &str) -> HarnessProcess {
        let description = LaunchDescription {
            args: ["-c", script]
                .iter()
                .map(|arg| LaunchArg::Text((*arg).into()))
                .collect(),
            env: Vec::new(),
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: Vec::new(),
            sign_in: None,
            credential_variable: None,
        };
        let locations = FileLocations {
            generation: None,
            home: PathBuf::from(GUEST_HOME),
            // ssh starts in it on the host, and the launch script in the guest, as a run's
            // workspace, which both have at one path.
            workspace: self.run_dir.clone(),
            pandra_bin: PathBuf::from("/run/pandra/pandra"),
            run: self.run_dir.clone(),
            socket: None,
        };
        let env = vec![(
            OsString::from("PATH"),
            OsString::from("/usr/sbin:/usr/bin:/sbin:/bin"),
        )];
        let spec = process_spec(
            Path::new("/bin/sh"),
            &description,
            &locations,
            env,
            StdioMode::Pipes,
        )
        .expect("a process spec");
        self.processes += 1;
        let spec = self
            .channel
            .spec(&spec, self.processes, &[])
            .expect("the guest's spec");
        launch(&spec).expect("ssh starts")
    }

    /// The output of `script`, which must exit 0.
    async fn output(&mut self, script: &str) -> String {
        let mut process = self.launch(script);
        let mut output = String::new();
        process
            .take_stdout()
            .expect("stdout")
            .read_to_string(&mut output)
            .await
            .expect("read the output");
        let ended = process.wait().await.expect("the command ends");
        assert_eq!(ended.status, ExitStatus::Code(0), "{script}: {output}");
        output
    }

    /// The console's lines so far.
    fn console(&self) -> String {
        String::from_utf8_lossy(&self.machine.console_tail()).into_owned()
    }

    /// Stops the machine by force, as every test's end does.
    async fn stop(&self) -> StopOutcome {
        self.machine.stop(Duration::ZERO).await
    }
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn boots_and_runs_a_command() {
    in_signed_copy("boots_and_runs_a_command", || async {
        let dir = TempDir::new();
        let mut vm = Vm::boot(dir.path(), Options::default()).await;
        let ready = Instant::now();
        eprintln!(
            "FACT boot: {} ms from the deadline's start to the first ssh, {} ms from Machine::start",
            ready.duration_since(vm.taken).as_millis(),
            ready.duration_since(vm.start_called).as_millis()
        );
        let release = vm.output("uname -r").await;
        // The kernel's first lines come before the virtio console registers, so the console
        // shows the boot from the devices on.
        let built = include_str!("../../../../vm/kernel/VERSION")
            .lines()
            .find_map(|line| line.strip_prefix("version="))
            .expect("VERSION names the kernel's version");
        assert_eq!(
            release.trim(),
            built,
            "uname -r is the pinned kernel's release"
        );
        let console = vm.console();
        assert!(
            console.contains("virtio_blk"),
            "the console holds the boot:\n{console}"
        );
        assert_eq!(vm.stop().await, StopOutcome::Stopped, "the forced stop");
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn the_guest_stops_through_its_stop_key() {
    in_signed_copy("the_guest_stops_through_its_stop_key", || async {
        let dir = TempDir::new();
        let mut vm = Vm::boot(dir.path(), Options::default()).await;
        let mut writer = vm.launch(&format!(
            "trap '' TERM; exec 3>>{GUEST_HOME}/held; echo ready; while true; do sleep 1; done"
        ));
        let mut lines = BufReader::new(writer.take_stdout().expect("stdout")).lines();
        assert_eq!(
            lines.next_line().await.expect("read").as_deref(),
            Some("ready"),
            "the writer holds its file"
        );
        let asked = Instant::now();
        // The guest can power off before ssh closes its connection, so ssh may fail; a run's
        // stop waits for the machine whatever ssh answers, and so does this.
        let answered = vm.channel.stop_guest(Duration::from_secs(5)).await;
        eprintln!("FACT stop key: ssh answered {answered:?}");
        let reason = timeout(Duration::from_secs(5), vm.machine.stopped())
            .await
            .expect("the guest powered off before the forced deadline");
        eprintln!(
            "FACT stop key: the guest powered off {} ms after it was asked",
            asked.elapsed().as_millis()
        );
        assert_eq!(reason, StopReason::GuestStopped, "the guest's own stop");
        let at_once = Instant::now();
        assert_eq!(vm.stop().await, StopOutcome::Stopped, "a recorded stop");
        assert!(at_once.elapsed() < Duration::from_millis(100), "at once");
        let _ = writer.wait().await;
        let console = vm.console();
        assert!(
            !console.contains("pandra: cannot remount the root disk read only"),
            "process 1 reaped the writer before its remount:\n{console}"
        );

        let mut again = Vm::boot(
            dir.path(),
            Options {
                disk: Some(vm.disk.clone()),
                ..Options::default()
            },
        )
        .await;
        let ext4 = again
            .output("sudo -n dmesg | grep -iE 'ext4|vda' || true")
            .await;
        eprintln!("FACT second boot's ext4 lines:\n{ext4}");
        let _ = again.stop().await;
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn stops_by_force() {
    in_signed_copy("stops_by_force", || async {
        let dir = TempDir::new();
        let vm = Vm::start(dir.path(), Options::default()).await;
        vm.machine.started().await.expect("the framework starts it");
        let asked = Instant::now();
        assert_eq!(vm.stop().await, StopOutcome::Stopped, "the forced stop");
        assert!(asked.elapsed() < Duration::from_secs(6), "within 6 s");
        assert_eq!(
            vm.machine.stopped().await,
            StopReason::Requested,
            "a stop Pandra asked for"
        );
        let again = Instant::now();
        assert_eq!(vm.stop().await, StopOutcome::Stopped, "the second stop");
        assert!(again.elapsed() < Duration::from_millis(100), "at once");
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn a_stop_while_starting() {
    in_signed_copy("a_stop_while_starting", || async {
        let dir = TempDir::new();
        let vm = Vm::start(dir.path(), Options::default()).await;
        let outcome = vm.stop().await;
        let reason = timeout(Duration::ZERO, vm.machine.stopped()).await.ok();
        eprintln!("FACT a stop while starting: {outcome:?}, the stop recorded: {reason:?}");
        if outcome == StopOutcome::Stopped {
            assert!(
                reason.is_some(),
                "a Stopped comes only with stopped() resolved"
            );
        }
        let started = vm.machine.started().await;
        eprintln!("FACT the start's answer after it: {started:?}");
        let _ = vm.stop().await;
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn a_killed_machine_ends_an_ssh_command() {
    in_signed_copy("a_killed_machine_ends_an_ssh_command", || async {
        let dir = TempDir::new();
        let mut vm = Vm::boot(dir.path(), Options::default()).await;
        let mut sleeper = vm.launch("sleep 60");
        let machine = Arc::clone(&vm.machine);
        let stopping = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            machine.stop(Duration::ZERO).await
        });
        let ended = timeout(Duration::from_secs(6), sleeper.wait())
            .await
            .expect("ssh exits within 6 s");
        match &ended {
            Ok(info) => {
                assert_eq!(info.status, ExitStatus::Code(255), "ssh's own failure");
                eprintln!("FACT a killed machine: ssh exited 255 with no line in its log");
            }
            Err(BackendError::Ssh { message }) => {
                eprintln!("FACT a killed machine: ssh exited 255, its log says: {message}");
            }
            Err(other) => panic!("{other}"),
        }
        assert_eq!(
            stopping.await.expect("the stop"),
            StopOutcome::Stopped,
            "the stop"
        );
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn connect_fails_when_the_machine_stops() {
    in_signed_copy("connect_fails_when_the_machine_stops", || async {
        let dir = TempDir::new();
        let vm = Vm::start(dir.path(), Options::default()).await;
        vm.machine.started().await.expect("the framework starts it");
        let machine = Arc::clone(&vm.machine);
        let stopping = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            machine.stop(Duration::ZERO).await
        });
        let asked = Instant::now();
        let connected = vm.machine.connect(9, Duration::from_secs(30)).await;
        assert!(
            matches!(connected, Err(VmError::Stopped { .. })),
            "{connected:?}"
        );
        assert!(
            asked.elapsed() < Duration::from_secs(10),
            "well before 30 s"
        );
        assert_eq!(
            stopping.await.expect("the stop"),
            StopOutcome::Stopped,
            "the stop"
        );
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn connect_times_out() {
    in_signed_copy("connect_times_out", || async {
        let dir = TempDir::new();
        let vm = Vm::start(dir.path(), Options::default()).await;
        vm.machine.started().await.expect("the framework starts it");
        let connected = vm.machine.connect(9, Duration::from_millis(500)).await;
        assert!(
            matches!(connected, Err(VmError::GuestUnreachable { port: 9, .. })),
            "{connected:?}"
        );
        let _ = vm.stop().await;
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn a_running_guest_sees_a_replaced_share() {
    in_signed_copy("a_running_guest_sees_a_replaced_share", || async {
        let dir = TempDir::new();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir(&a).expect("a");
        fs::create_dir(&b).expect("b");
        fs::write(b.join("mark"), "mark\n").expect("the mark");
        let share = |name: &str, path: &Path| Share {
            name: name.to_owned(),
            path: path.to_path_buf(),
            read_only: true,
        };
        let mut vm = Vm::boot(
            dir.path(),
            Options {
                shares: vec![share("a", &a)],
                ..Options::default()
            },
        )
        .await;
        // Started before the shares change, so its launch script is read from the run share
        // as it was; it reads what the guest sees once a line on its input says they changed.
        let mut seen = vm.launch(&format!(
            "echo ready; read changed; ls /run/pandra/shares; cat /run/pandra/shares/b/mark; \
                 cat /run/pandra/shares/a/after; cat {run}/after; cat /run/pandra/shares/run/after; \
                 sudo -n mkdir -p /mnt/again && sudo -n mount -t virtiofs pandra /mnt/again \
                 && ls /mnt/again && cat /mnt/again/b/mark /mnt/again/a/after /mnt/again/run/after",
            run = vm.run_dir.display()
        ));
        let mut input = seen.take_stdin().expect("stdin");
        let mut lines = BufReader::new(seen.take_stdout().expect("stdout"));
        let mut ready = String::new();
        lines.read_line(&mut ready).await.expect("read");
        assert_eq!(ready, "ready\n", "the guest runs its script");
        vm.machine
            .set_shares(vec![
                share(RUN_SHARE, &vm.run_dir),
                share("a", &a),
                share("b", &b),
            ])
            .await
            .expect("set_shares");
        // A file the host writes into a share the guest had mounted before the change.
        fs::write(a.join("after"), "after a\n").expect("a file after the change");
        fs::write(vm.run_dir.join("after"), "after run\n").expect("a file after the change");
        input.write_all(b"changed\n").await.expect("write");
        drop(input);
        let mut output = String::new();
        lines.read_to_string(&mut output).await.expect("read");
        let mut errors = String::new();
        seen.take_stderr()
            .expect("stderr")
            .read_to_string(&mut errors)
            .await
            .expect("read");
        let ended = seen.wait().await;
        eprintln!(
            "FACT a replaced share: the guest printed {output:?}, with errors {errors:?}, and ended {ended:?}"
        );
        let _ = vm.stop().await;
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn with_a_network_device() {
    in_signed_copy("with_a_network_device", || async {
        let dir = TempDir::new();
        let mut vm = Vm::start(
            dir.path(),
            Options {
                network: true,
                ..Options::default()
            },
        )
        .await;
        let network = vm.network.take().expect("Started.network is Some");
        vm.machine.started().await.expect("the framework starts it");
        let socket = std::os::unix::net::UnixDatagram::from(network);
        socket.set_nonblocking(true).expect("nonblocking");
        let socket = tokio::net::UnixDatagram::from_std(socket).expect("a tokio socket");
        let mut frame = [0_u8; 2048];
        let arrived = timeout(Duration::from_secs(10), socket.recv(&mut frame)).await;
        eprintln!("FACT a network device: a datagram within 10 s: {arrived:?}");
        let _ = vm.stop().await;
    });
}

#[test]
#[ignore = "boots a VM: needs a signed copy of this test binary in PANDRA_VM_TEST_BIN"]
fn entitlement_is_detected() {
    if std::env::var_os(CHILD).is_none() {
        let binary = std::env::current_exe().expect("this binary");
        let asked = std::time::Instant::now();
        let checked = pandra_vm::check_supported();
        eprintln!(
            "FACT codesign: the first check took {} ms",
            asked.elapsed().as_millis()
        );
        assert_eq!(
            checked,
            Err(VmError::EntitlementMissing {
                binary: binary.clone()
            }),
            "the unsigned binary"
        );
        let started = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(Machine::start(MachineConfig {
                kernel: PathBuf::from("/nonexistent/Image"),
                initrd: PathBuf::from("/nonexistent/initrd"),
                command_line: KERNEL_COMMAND_LINE.to_owned(),
                cpus: 1,
                memory_bytes: 1 << 30,
                disk: PathBuf::from("/nonexistent/disk.img"),
                share_tag: SHARE_TAG.to_owned(),
                shares: Vec::new(),
                network: false,
            }));
        assert!(
            matches!(&started, Err(VmError::EntitlementMissing { binary: named }) if *named == binary),
            "{started:?}"
        );
    }
    in_signed_copy("entitlement_is_detected", || async {
        assert_eq!(pandra_vm::check_supported(), Ok(()), "the signed copy");
    });
}
