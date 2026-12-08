//! A builder of the [`Context`] of tests, with every part a test does not name set to a fixed
//! value, the starts of the runs tests begin, and the version fixtures that stand in for a
//! harness's program, so that a new part of a context or a change to how a run begins changes
//! this module instead of every test.
//!
//! The frontend builds its context from [`ContextParts`] in full and begins its runs itself; this
//! module exists only under the `failpoints` feature, which the tests of this crate and of the
//! crates above it enable.

use std::ffi::OsString;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;
use std::{fmt, fs, io};

use futures_util::future::BoxFuture;
use pandra_fs::{Clock, EnvVars};
use pandra_guest::boot;
use pandra_harness::managed::{ManagedHarnesses, Platform, ReleaseVersion};
use pandra_package::Digest;
use pandra_protocol::{HarnessKind, InteractionMode, RunGuildLabel, SessionId};
use pandra_state::{ImageFacts, NestedLimits, RunAncestry, VmStore};
use pandra_vm::HostLimits;
use tokio::net::UnixStream;

use crate::{Context, ContextOptions, ContextParts, OpError, Run, RunOwner, allocate_run_id};

/// The clock of a built context unless a test gives another: always the Unix epoch.
#[derive(Debug)]
struct Epoch;

impl Clock for Epoch {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }
}

/// Builds the [`Context`] of a test. Without a call that sets them, the context has no
/// environment variables, `/usr/bin/pandra` as the `pandra` binary, a clock fixed at the Unix
/// epoch, and the default options.
pub struct ContextBuilder {
    vars: Vec<(OsString, OsString)>,
    current_dir: PathBuf,
    pandra_bin: PathBuf,
    clock: Arc<dyn Clock>,
    options: ContextOptions,
}

/// Shows only the number of environment variables, as [`EnvVars`] does: values can be
/// credentials.
impl fmt::Debug for ContextBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextBuilder")
            .field("vars", &self.vars.len())
            .field("current_dir", &self.current_dir)
            .field("pandra_bin", &self.pandra_bin)
            .field("clock", &self.clock)
            .field("options", &self.options)
            .finish()
    }
}

impl ContextBuilder {
    /// A builder of a context whose current directory is `current_dir`.
    pub fn new(current_dir: impl Into<PathBuf>) -> Self {
        Self {
            vars: Vec::new(),
            current_dir: current_dir.into(),
            pandra_bin: PathBuf::from("/usr/bin/pandra"),
            clock: Arc::new(Epoch),
            options: ContextOptions::default(),
        }
    }

    /// Adds `vars` to the environment variables; a later value of a name replaces an earlier one.
    #[must_use]
    pub fn vars<N: Into<OsString>, V: Into<OsString>>(
        mut self,
        vars: impl IntoIterator<Item = (N, V)>,
    ) -> Self {
        self.vars.extend(
            vars.into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
        self
    }

    /// Adds the environment variables of `env`, such as another context's.
    #[must_use]
    pub fn env(self, env: &EnvVars) -> Self {
        self.vars(env.to_pairs())
    }

    /// Sets the environment variable `name` to `value`, replacing an earlier value.
    #[must_use]
    pub fn var(self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.vars([(name.into(), value.into())])
    }

    /// Sets the path of the `pandra` binary that harnesses and helper processes run.
    #[must_use]
    pub fn pandra_bin(mut self, path: impl Into<PathBuf>) -> Self {
        self.pandra_bin = path.into();
        self
    }

    /// Sets the source of the current time.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Sets the global options.
    #[must_use]
    pub fn options(mut self, options: ContextOptions) -> Self {
        self.options = options;
        self
    }

    /// Makes the context, as [`Context::new`] does.
    ///
    /// # Errors
    ///
    /// The errors of [`Context::new`], such as a usage error when `HOME` is not set.
    pub fn build(self) -> Result<Context, OpError> {
        Context::new(ContextParts {
            env_vars: EnvVars::from_vars(self.vars),
            current_dir: self.current_dir,
            pandra_bin: self.pandra_bin,
            clock: self.clock,
            options: self.options,
        })
    }
}

/// Begins a run of `interaction` under `owner`, with a new ID, at the root of its tree, labeled
/// `guild`, under the default nested limits.
///
/// # Errors
///
/// The errors of [`allocate_run_id`] and of `Run::begin`: `io_error` when the record cannot be
/// written, and `path_invalid` when the owner's socket path is not UTF-8.
pub fn begin_root(
    cx: &Context,
    owner: &RunOwner,
    interaction: InteractionMode,
    guild: Option<RunGuildLabel>,
) -> Result<Run, OpError> {
    let id = allocate_run_id()?;
    Run::begin(
        cx,
        owner,
        id,
        interaction,
        RunAncestry::root(id),
        NestedLimits::default(),
        guild,
    )
}

/// Begins a headless run under `owner`, with a new ID, as a child of `parent` started from its
/// session `parent_session`: in `parent`'s tree, one level below it, without a guild label, under
/// the default nested limits.
///
/// # Errors
///
/// The errors of [`allocate_run_id`] and of `Run::begin`: `io_error` when the record cannot be
/// written, and `path_invalid` when the owner's socket path is not UTF-8.
pub fn begin_child(
    cx: &Context,
    owner: &RunOwner,
    parent: &Run,
    parent_session: SessionId,
) -> Result<Run, OpError> {
    let above = parent.record().ancestry;
    let ancestry = RunAncestry {
        parent_run: Some(*parent.id()),
        parent_session: Some(parent_session),
        root_run: above.root_run,
        depth: above.depth + 1,
    };
    Run::begin(
        cx,
        owner,
        allocate_run_id()?,
        InteractionMode::Headless,
        ancestry,
        NestedLimits::default(),
        None,
    )
}

/// The program of the test guest's SSH server.
const SSHD_PROGRAM: &str = "/usr/sbin/sshd";

/// What the stop key's forced command does in a test guest.
#[derive(Debug, Clone, Copy)]
enum StopKey {
    /// Touches `stopped` in the guest's directory, so a test sees that the guest was asked to
    /// stop.
    Marks,
    /// Fails, as a guest that does not stop.
    Refuses,
}

/// A guest whose SSH server is a real `sshd -i` on this machine, started for each connection
/// with the keys the run's boot file holds and `pandra_guest`'s server configuration, changed only
/// where a test user needs it: the key files under `dir`, `AllowUsers` naming the test user,
/// `StrictModes no`, since the keys lie under a temporary directory, and, as root,
/// `PermitRootLogin prohibit-password`. The guest's user and its stop user are the test user, its
/// run directory is `dir/guest`, and the stop key's forced command touches `dir/stopped`. Each
/// connection keeps a copy of the boot file it read as `dir/boot.json`, and the process ID of its
/// server in `dir/sshd-<N>/pid`, N counting the connections from 0. The machine allows 1 to 8
/// CPUs and 128 MiB to 16 GiB.
///
/// # Panics
///
/// When `dir/guest` cannot be made, or `id` cannot name the test user.
pub fn test_guest(dir: &Path) -> crate::TestGuest {
    guest(dir, StopKey::Marks)
}

/// As [`test_guest`], but the stop key's forced command fails, as a guest that does not stop, and
/// leaves no marker.
///
/// # Panics
///
/// As [`test_guest`].
pub fn refusing_stop(dir: &Path) -> crate::TestGuest {
    guest(dir, StopKey::Refuses)
}

fn guest(dir: &Path, stop: StopKey) -> crate::TestGuest {
    let user = id(&["-un"]);
    let run_dir = dir.join("guest");
    for sub in [boot::GUEST_PID_DIR, boot::GUEST_SOCKET_DIR] {
        let name = Path::new(sub).file_name().expect("a directory name");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(run_dir.join(name))
            .expect("the guest's run directory");
    }
    if rustix::process::geteuid().is_root() {
        // sshd started as root needs its privilege separation directory, which the
        // openssh-server package's service makes at its start.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create("/run/sshd")
            .expect("/run/sshd");
    }
    let base = dir.to_path_buf();
    let server_user = user.clone();
    let started = Arc::new(AtomicUsize::new(0));
    let connect = move |boot_file: &Path| -> BoxFuture<'static, io::Result<UnixStream>> {
        let index = started.fetch_add(1, Ordering::Relaxed);
        let stream = start_sshd(&base, &server_user, boot_file, stop, index);
        Box::pin(std::future::ready(stream))
    };
    crate::TestGuest {
        connect: Arc::new(connect),
        user,
        run_dir,
        limits: HostLimits {
            cpus: 1..=8,
            memory_bytes: (128 << 20)..=(16 << 30),
            host_cpus: 8,
            host_memory_bytes: 16 << 30,
        },
        machine: None,
        network: None,
    }
}

/// The output of `/usr/bin/id` with `args`, trimmed.
fn id(args: &[&str]) -> String {
    let output = std::process::Command::new("/usr/bin/id")
        .args(args)
        .output()
        .expect("id");
    String::from_utf8(output.stdout)
        .expect("text")
        .trim()
        .to_owned()
}

/// Starts an `sshd -i` with the keys of the boot file at `boot_file`, its files in a new
/// directory under `base`, and returns one end of a pair whose other end is its standard input
/// and output.
fn start_sshd(
    base: &Path,
    user: &str,
    boot_file: &Path,
    stop: StopKey,
    index: usize,
) -> io::Result<UnixStream> {
    let boot = boot::read_boot_file(boot_file).map_err(io::Error::other)?;
    fs::copy(boot_file, base.join("boot.json"))?;
    let keys = base.join(format!("sshd-{index}"));
    let authorized = keys.join("authorized");
    fs::create_dir_all(&authorized)?;
    let host_key = keys.join("host_key");
    fs::write(&host_key, &boot.ssh.host_key)?;
    fs::set_permissions(&host_key, fs::Permissions::from_mode(0o600))?;
    let command = match stop {
        StopKey::Marks => format!("touch '{}'", base.join("stopped").display()),
        StopKey::Refuses => "false".to_owned(),
    };
    fs::write(
        authorized.join(user),
        format!(
            "{}restrict,command=\"{command}\" {}\n",
            boot::user_authorized_keys(&boot.ssh.user_key),
            boot.ssh.stop_key
        ),
    )?;
    let config = keys.join("sshd_config");
    fs::write(&config, server_config(user, &keys))?;
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    let theirs = OwnedFd::from(theirs);
    let server = tokio::process::Command::new(SSHD_PROGRAM)
        .arg("-i")
        .arg("-f")
        .arg(&config)
        .stdin(Stdio::from(theirs.try_clone()?))
        .stdout(Stdio::from(theirs))
        .stderr(Stdio::null())
        .kill_on_drop(false)
        .spawn()?;
    if let Some(pid) = server.id() {
        fs::write(keys.join("pid"), pid.to_string())?;
    }
    ours.set_nonblocking(true)?;
    UnixStream::from_std(ours)
}

/// The server's configuration as `pandra_guest` writes it, with the test's changes.
fn server_config(user: &str, keys: &Path) -> String {
    let root = rustix::process::geteuid().is_root();
    let lines: Vec<String> = boot::sshd_config(user)
        .lines()
        .map(|line| match line.split_once(' ') {
            Some(("HostKey", _)) => format!("HostKey {}", keys.join("host_key").display()),
            Some(("AuthorizedKeysFile", _)) => format!(
                "AuthorizedKeysFile {}/%u",
                keys.join("authorized").display()
            ),
            Some(("AllowUsers", _)) => format!("AllowUsers {user}"),
            Some(("PermitRootLogin", _)) if root => "PermitRootLogin prohibit-password".to_owned(),
            _ => line.to_owned(),
        })
        .collect();
    format!("{}\nStrictModes no\n", lines.join("\n"))
}

/// The test image's reference, which [`stage_vm`] stages.
pub const TEST_IMAGE: &str = "registry.test/acme/base:1";

/// Makes a VM run's parts present under the data directory of `cx` through the stores' own
/// functions, and returns the configuration's lines that name them: `[vm] kernel` and `guest`
/// name two small files written into `fixture`, `[vm] image` names [`TEST_IMAGE`], staged with a
/// disk of one small file and the variables `PATH=/usr/bin:/bin` and `IMAGE_MARK=1`, and
/// `[harnesses.<harness>] version` names `version`, whose Linux build is `fake_harness`, copied
/// into place as an install of `linux-arm64` places it.
///
/// # Errors
///
/// When a file cannot be written or a part cannot be stored.
pub fn stage_vm(
    cx: &Context,
    (harness, version): (HarnessKind, &str),
    fixture: &Path,
    fake_harness: &Path,
) -> io::Result<String> {
    let store_error = |error: pandra_state::VmStoreError| io::Error::other(error.to_string());
    fs::create_dir_all(fixture)?;
    let kernel = fixture.join("kernel");
    let guest = fixture.join("guest");
    fs::write(&kernel, b"a kernel")?;
    fs::write(&guest, b"a guest")?;

    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    let manifest = Digest::sha256(TEST_IMAGE.as_bytes());
    let staged = store.stage_image(&manifest).map_err(store_error)?;
    fs::write(staged.dir().join("disk.img"), b"a disk")?;
    let env = [("PATH", "/usr/bin:/bin"), ("IMAGE_MARK", "1")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec();
    store
        .write_image_facts(&staged, &ImageFacts { env })
        .map_err(store_error)?;
    staged.publish().map_err(store_error)?;
    store
        .record_reference(TEST_IMAGE, &manifest)
        .map_err(store_error)?;

    let release: ReleaseVersion = version.parse().map_err(io::Error::other)?;
    let adapter = crate::harness::adapter_for(harness)
        .ok_or_else(|| io::Error::other("the harness has no adapter"))?;
    let entry = crate::run::installation::linux_entry(adapter);
    let staging = ManagedHarnesses::new(cx.dirs())
        .stage(harness, &release, Some(Platform::LINUX_ARM64))
        .map_err(io::Error::other)?;
    let program = staging.dir().join(entry);
    if let Some(parent) = program.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(fake_harness, &program)?;
    staging.complete(entry).map_err(io::Error::other)?;

    let quoted = |path: &Path| toml_edit::Value::from(path.to_string_lossy().as_ref()).to_string();
    Ok(format!(
        "[vm]\nkernel = {}\nguest = {}\nimage = \"{TEST_IMAGE}\"\n\n[harnesses.{}]\nversion = \"{version}\"\n",
        quoted(&kernel),
        quoted(&guest),
        harness.as_str()
    ))
}

/// The first bytes of a [version fixture](version_fixture).
pub(crate) const VERSION_FIXTURE_HEADER: &[u8] = b"##VERSION-FIXTURE##\n";

/// A version fixture: a file that a harness's `--version` probe reads in place of running it
/// under [`ContextOptions::harness_version_probe_files`], as if the program printed `stdout`. It
/// is no program, so a probe that runs it instead fails.
pub fn version_fixture(stdout: &str) -> Vec<u8> {
    [VERSION_FIXTURE_HEADER, stdout.as_bytes()].concat()
}
