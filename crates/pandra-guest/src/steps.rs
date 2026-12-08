//! The boot steps process 1 runs once it has read the boot file: what needs the VM's kernel
//! ([`configure_system`]) and what only writes files under a root ([`prepare_root`]).

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{
    DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown, lchown,
};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pandra_fs::{OpenMode, Opened, open_regular};
use rustix::mount::{MountFlags, mount_bind, mount_remount};

use crate::boot::{
    BootConfig, BootFileError, BootStep, GUEST_AUTHORIZED_KEYS, GUEST_CA_BUNDLE, GUEST_HOST_KEY,
    GUEST_PID_DIR, GUEST_RUN_DIR, GUEST_SOCKET_DIR, GUEST_SSHD_CONFIG, GuestUser, IMAGE_CA_BUNDLE,
    SHARE_ROOT, STOP_USER, ShareMount, sshd_config, stop_authorized_keys, user_authorized_keys,
};
use crate::netlink::configure_network;

/// A boot step that failed.
#[derive(Debug, thiserror::Error)]
#[error("{step}")]
pub struct BootError {
    /// The step.
    pub step: BootStep,
    /// What failed in it.
    #[source]
    pub source: StepError,
}

/// What failed in a boot step.
#[derive(Debug, thiserror::Error)]
pub enum StepError {
    /// An operation on a file failed.
    #[error("cannot {operation} {}", .path.display())]
    Io {
        /// What was being done, such as `write the file`.
        operation: &'static str,
        /// The file.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A call into the kernel that names no file failed.
    #[error("cannot {operation}")]
    System {
        /// What was being done, such as `set the clock`.
        operation: &'static str,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// The image has no account of the guest user.
    #[error("{} has no user {name}", .path.display())]
    NoUser {
        /// The account file.
        path: PathBuf,
        /// The user's name.
        name: String,
    },
    /// A line of an account file is not an entry.
    #[error("{} has a line that is not an entry: line {line}", .path.display())]
    Entry {
        /// The account file.
        path: PathBuf,
        /// The line's number, from 1.
        line: usize,
    },
    /// The boot file gives the guest user the user ID 0.
    #[error("the guest user cannot be root")]
    Root,
    /// The boot file could not be read.
    #[error(transparent)]
    BootFile(BootFileError),
    /// The network could not be configured.
    #[error("the network could not be configured")]
    Network(#[source] io::Error),
}

type StepResult = Result<(), StepError>;

fn at(step: BootStep) -> impl FnOnce(StepError) -> BootError {
    move |source| BootError { step, source }
}

fn io_error(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> StepError {
    let path = path.to_owned();
    move |source| StepError::Io {
        operation,
        path,
        source,
    }
}

fn system_error(operation: &'static str) -> impl FnOnce(io::Error) -> StepError {
    move |source| StepError::System { operation, source }
}

/// Mounts the shares at their host paths, and sets the host name, the clock, and the network.
/// It needs root in the VM.
///
/// # Errors
///
/// A [`BootError`] naming the step that failed.
pub fn configure_system(config: &BootConfig) -> Result<(), BootError> {
    config
        .mounts
        .iter()
        .try_for_each(mount_share)
        .map_err(at(BootStep::Shares))?;
    rustix::system::sethostname(config.hostname.as_bytes())
        .map_err(io::Error::from)
        .map_err(system_error("set the host name"))
        .map_err(at(BootStep::Hostname))?;
    set_clock(config.time).map_err(at(BootStep::Clock))?;
    if let Some(network) = &config.network {
        configure_network(network)
            .map_err(StepError::Network)
            .map_err(at(BootStep::Network))?;
    }
    Ok(())
}

/// Gives the guest user the host's IDs, writes the boot file's files, and prepares the SSH
/// server, every guest path taken under `root`.
///
/// # Errors
///
/// A [`BootError`] naming the step that failed.
pub fn prepare_root(root: &Path, config: &BootConfig) -> Result<(), BootError> {
    prepare_user(root, &config.user).map_err(at(BootStep::User))?;
    for file in &config.files {
        write_file(
            &under(root, &file.path),
            file.contents.as_bytes(),
            file.mode,
        )
        .map_err(at(BootStep::Files))?;
    }
    if let Some(certificate) = &config.ca_certificate {
        write_trust_bundle(root, certificate)?;
    }
    prepare_ssh(root, config).map_err(at(BootStep::Ssh))
}

/// Writes the guest's trust bundle under `root`, at [`GUEST_CA_BUNDLE`] with mode `0o644`: the
/// image's [`IMAGE_CA_BUNDLE`], a newline when it does not end in one, and `certificate` with a
/// trailing newline. The image's file is read without following a link and is left as it was.
///
/// # Errors
///
/// A [`BootError`] at [`BootStep::Trust`] when the image's bundle cannot be read, it is missing
/// included, or the bundle cannot be written.
pub fn write_trust_bundle(root: &Path, certificate: &str) -> Result<(), BootError> {
    trust_bundle(root, certificate).map_err(at(BootStep::Trust))
}

fn trust_bundle(root: &Path, certificate: &str) -> StepResult {
    let image = under(root, IMAGE_CA_BUNDLE);
    let read_error = io_error("read the image's certificates at", &image);
    let mut bundle = Vec::new();
    match open_regular(&image, OpenMode::Read) {
        Ok(Opened::File(mut file)) => {
            file.read_to_end(&mut bundle).map_err(read_error)?;
        }
        Ok(Opened::Missing) => return Err(read_error(io::ErrorKind::NotFound.into())),
        Ok(Opened::NotRegular) => return Err(read_error(io::ErrorKind::InvalidInput.into())),
        Err(error) => return Err(read_error(io::Error::other(error))),
    }
    if bundle.last().is_some_and(|last| *last != b'\n') {
        bundle.push(b'\n');
    }
    bundle.extend_from_slice(certificate.as_bytes());
    if !certificate.ends_with('\n') {
        bundle.push(b'\n');
    }
    write_file(&under(root, GUEST_CA_BUNDLE), &bundle, 0o644)
}

/// `path` under `root`, its leading `/` removed first.
fn under(root: &Path, path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    root.join(path.strip_prefix("/").unwrap_or(path))
}

fn mount_share(share: &ShareMount) -> StepResult {
    make_dirs(&share.path, 0o755)?;
    let source = Path::new(SHARE_ROOT).join(&share.name);
    mount_bind(&source, &share.path)
        .map_err(io::Error::from)
        .map_err(io_error("bind the share at", &share.path))?;
    let mut flags = MountFlags::BIND | MountFlags::NOSUID | MountFlags::NODEV;
    if share.read_only {
        flags |= MountFlags::RDONLY;
    }
    mount_remount(&share.path, flags, "")
        .map_err(io::Error::from)
        .map_err(io_error("remount the share at", &share.path))
}

fn set_clock(time: SystemTime) -> StepResult {
    let since = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| StepError::System {
            operation: "set the clock",
            source: io::Error::from(io::ErrorKind::InvalidInput),
        })?;
    let timespec = rustix::time::Timespec {
        tv_sec: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: since.subsec_nanos().into(),
    };
    rustix::time::clock_settime(rustix::time::ClockId::Realtime, timespec)
        .map_err(io::Error::from)
        .map_err(system_error("set the clock"))
}

/// Gives `user` the host's IDs in the image's account files and on its home, and unlocks the
/// account for a server that does not use PAM.
fn prepare_user(root: &Path, user: &GuestUser) -> StepResult {
    if user.uid == 0 {
        return Err(StepError::Root);
    }
    let passwd_path = under(root, "/etc/passwd");
    let mut passwd = AccountFile::read(&passwd_path)?;
    let Some(index) = passwd.find(&user.name) else {
        return Err(StepError::NoUser {
            path: passwd_path,
            name: user.name.clone(),
        });
    };
    passwd.check_entries(7, &[2, 3])?;
    let ids = (passwd.id(index, 2)?, passwd.id(index, 3)?);
    if ids != (user.uid, user.gid) {
        let group_path = under(root, "/etc/group");
        let mut group = AccountFile::read(&group_path)?;
        group.check_entries(4, &[2])?;
        let held = (0..group.lines.len())
            .any(|line| group.is_entry(line) && group.id(line, 2).ok() == Some(user.gid));
        if !held {
            match group.find(&user.name) {
                Some(line) => group.set_field(line, 2, &user.gid.to_string()),
                None => group.append(&format!("{}:x:{}:", user.name, user.gid)),
            }
            group.write()?;
        }
        // The home first: a boot stopped part way finds the old IDs in passwd and walks it again.
        let home = under(root, &user.home);
        make_dirs(&home, 0o755)?;
        chown_tree(&home, user.uid, user.gid)?;
        passwd.set_field(index, 2, &user.uid.to_string());
        passwd.set_field(index, 3, &user.gid.to_string());
        passwd.write()?;
    }
    unlock(&under(root, "/etc/shadow"), &user.name)
}

/// Gives a locked password (`!...`) the value `*`, which a server without PAM accepts for keys.
fn unlock(path: &Path, name: &str) -> StepResult {
    let mut shadow = match AccountFile::read(path) {
        Err(StepError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(());
        }
        other => other?,
    };
    let Some(line) = shadow.find(name) else {
        return Ok(());
    };
    if shadow.lines[line]
        .split(':')
        .nth(1)
        .is_some_and(|password| password.starts_with('!'))
    {
        shadow.set_field(line, 1, "*");
        shadow.write()?;
    }
    Ok(())
}

/// Every entry of `path`'s tree, `path` included, given `uid` and `gid` without following a link.
fn chown_tree(path: &Path, uid: u32, gid: u32) -> StepResult {
    lchown(path, Some(uid), Some(gid)).map_err(io_error("change the owner of", path))?;
    let metadata = fs::symlink_metadata(path).map_err(io_error("read the metadata of", path))?;
    if metadata.is_dir() {
        for entry in fs::read_dir(path).map_err(io_error("read the directory", path))? {
            let entry = entry.map_err(io_error("read the directory", path))?;
            chown_tree(&entry.path(), uid, gid)?;
        }
    }
    Ok(())
}

/// An account file (`passwd`, `group`, `shadow`) as lines of colon-separated fields, written back
/// with every line it did not change as it was.
struct AccountFile {
    path: PathBuf,
    lines: Vec<String>,
}

impl AccountFile {
    fn read(path: &Path) -> Result<Self, StepError> {
        let text = fs::read_to_string(path).map_err(io_error("read the file", path))?;
        Ok(Self {
            path: path.to_owned(),
            lines: text.split('\n').map(str::to_owned).collect(),
        })
    }

    fn is_entry(&self, line: usize) -> bool {
        let text = &self.lines[line];
        !text.is_empty() && !text.starts_with('#')
    }

    fn find(&self, name: &str) -> Option<usize> {
        (0..self.lines.len())
            .find(|&line| self.is_entry(line) && self.lines[line].split(':').next() == Some(name))
    }

    /// Fails on the first entry with fewer than `fields` fields or a non-numeric field of `ids`.
    fn check_entries(&self, fields: usize, ids: &[usize]) -> StepResult {
        for line in (0..self.lines.len()).filter(|&line| self.is_entry(line)) {
            let parts: Vec<&str> = self.lines[line].split(':').collect();
            if parts.len() < fields || ids.iter().any(|&id| parts[id].parse::<u32>().is_err()) {
                return Err(self.entry(line));
            }
        }
        Ok(())
    }

    fn entry(&self, line: usize) -> StepError {
        StepError::Entry {
            path: self.path.clone(),
            line: line + 1,
        }
    }

    fn field(&self, line: usize, index: usize) -> &str {
        self.lines[line].split(':').nth(index).unwrap_or_default()
    }

    fn id(&self, line: usize, index: usize) -> Result<u32, StepError> {
        self.field(line, index)
            .parse()
            .map_err(|_| self.entry(line))
    }

    fn set_field(&mut self, line: usize, index: usize, value: &str) {
        let mut parts: Vec<&str> = self.lines[line].split(':').collect();
        parts[index] = value;
        self.lines[line] = parts.join(":");
    }

    /// Adds an entry after the last line, keeping the file's final newline.
    fn append(&mut self, entry: &str) {
        let at = self.lines.len() - usize::from(self.lines.last().is_some_and(String::is_empty));
        self.lines.insert(at, entry.to_owned());
    }

    /// Writes the lines to a file beside the original with its mode and owner, and renames it
    /// over the original.
    fn write(&self) -> StepResult {
        let metadata =
            fs::metadata(&self.path).map_err(io_error("read the metadata of", &self.path))?;
        replace(
            &self.path,
            self.lines.join("\n").as_bytes(),
            metadata.mode() & 0o7777,
            |file| fchown(file, Some(metadata.uid()), Some(metadata.gid())),
        )
    }
}

/// Writes `contents` to `path` with `mode`, owned by the process, making its parents.
fn write_file(path: &Path, contents: &[u8], mode: u32) -> StepResult {
    if let Some(parent) = path.parent() {
        make_dirs(parent, 0o755)?;
    }
    replace(path, contents, mode, |_| Ok(()))
}

/// Writes `contents` to a temporary file beside `path`, gives it `mode` whatever the umask, lets
/// `own` set its owner, and renames it over `path`.
fn replace(
    path: &Path,
    contents: &[u8],
    mode: u32,
    own: impl FnOnce(&File) -> io::Result<()>,
) -> StepResult {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".pandra-new");
    let temporary = PathBuf::from(temporary);
    // A boot that stopped part way can leave one behind on the root disk.
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(io_error("remove the file", &temporary)(error));
        }
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(io_error("create the file", &temporary))?;
    file.write_all(contents)
        .and_then(|()| own(&file))
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(mode)))
        .map_err(io_error("write the file", &temporary))?;
    fs::rename(&temporary, path).map_err(io_error("replace the file", path))
}

/// Makes `path` and its missing parents with `mode`, whatever the umask.
fn make_dirs(path: &Path, mode: u32) -> StepResult {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_dirs(parent, mode)?;
    }
    DirBuilder::new()
        .mode(mode)
        .create(path)
        .map_err(io_error("create the directory", path))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(io_error("set the mode of", path))
}

/// The SSH server's directories, keys, and configuration, owned by the process.
fn prepare_ssh(root: &Path, config: &BootConfig) -> StepResult {
    let authorized_keys = under(root, GUEST_AUTHORIZED_KEYS);
    for dir in [
        under(root, GUEST_RUN_DIR),
        authorized_keys.clone(),
        under(root, "/run/sshd"),
    ] {
        make_dirs(&dir, 0o755)?;
    }
    for dir in [GUEST_PID_DIR, GUEST_SOCKET_DIR] {
        let dir = under(root, dir);
        make_dirs(&dir, 0o700)?;
        lchown(&dir, Some(config.user.uid), Some(config.user.gid))
            .map_err(io_error("change the owner of", &dir))?;
    }
    let user = &config.user.name;
    let files = [
        (
            under(root, GUEST_HOST_KEY),
            config.ssh.host_key.clone(),
            0o600,
        ),
        (
            authorized_keys.join(user),
            user_authorized_keys(&config.ssh.user_key),
            0o644,
        ),
        (
            authorized_keys.join(STOP_USER),
            stop_authorized_keys(&config.ssh.stop_key),
            0o644,
        ),
        (under(root, GUEST_SSHD_CONFIG), sshd_config(user), 0o644),
    ];
    for (path, contents, mode) in files {
        write_file(&path, contents.as_bytes(), mode)?;
    }
    Ok(())
}
