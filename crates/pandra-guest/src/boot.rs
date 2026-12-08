//! What the host tells the guest's process 1 at boot, and the guest's SSH server configuration.
//!
//! The host writes [`BootConfig`] as JSON into the run's private directory before the machine
//! starts; process 1 reads it with [`read_boot_file`]. The host is the trusted side: the guest
//! does not second-guess the paths it is told.

use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pandra_fs::{FsError, OpenMode, Opened, open_regular, read_capped};
use serde::{Deserialize, Serialize};

/// The vsock port the guest's socat listens on for SSH connections.
pub const GUEST_SSH_PORT: u32 = 1024;
/// The tag of the one virtiofs device that carries every share.
pub const SHARE_TAG: &str = "pandra";
/// Where process 1 mounts the virtiofs device.
pub const SHARE_ROOT: &str = "/run/pandra/shares";
/// The share name of the run's private directory, under which process 1 finds [`BOOT_FILE`].
pub const RUN_SHARE: &str = "run";
/// The boot file's name in the run's private directory.
pub const BOOT_FILE: &str = "boot.json";
/// The largest boot file process 1 reads.
pub const MAX_BOOT_FILE_BYTES: u64 = 1 << 20;
/// The guest's own directory, on its `/run` tmpfs; every guest path below lies in it.
pub const GUEST_RUN_DIR: &str = "/run/pandra";
/// The trust bundle process 1 writes on the guest's tmpfs and binds over the image's: the
/// image's certificates and the run's certificate authority. The guest's certificate variables
/// point at it.
pub const GUEST_CA_BUNDLE: &str = "/run/pandra/ca-bundle.crt";
/// The image's bundle of trusted certificates, which clients of the system store read.
pub const IMAGE_CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
/// Where process 1 copies itself before it leaves the RAM disk.
pub const GUEST_PANDRA_BIN: &str = "/run/pandra/pandra";
/// The guest SSH server's configuration file.
pub const GUEST_SSHD_CONFIG: &str = "/run/pandra/sshd_config";
/// The guest SSH server's private host key.
pub const GUEST_HOST_KEY: &str = "/run/pandra/ssh/host_key";
/// The directory of authorized keys, a file per user named for it.
pub const GUEST_AUTHORIZED_KEYS: &str = "/run/pandra/ssh/authorized_keys";
/// Owned by the guest user: a launch script writes its process ID here.
pub const GUEST_PID_DIR: &str = "/run/pandra/pids";
/// Owned by the guest user, since the server binds a forward's socket as that user.
pub const GUEST_SOCKET_DIR: &str = "/run/pandra/sockets";
/// The guest's end of the forwarded hook socket.
pub const GUEST_CONTROL_SOCKET: &str = "/run/pandra/sockets/control.sock";
/// The guest's end of the forwarded relay socket of Codex's TUI.
pub const GUEST_CODEX_SOCKET: &str = "/run/pandra/sockets/codex.sock";
/// The variable that is `1` in every guest process.
pub const GUEST_VARIABLE: &str = "PANDRA_GUEST";
/// The user the host's stop key logs in as.
pub const STOP_USER: &str = "root";
/// The stop key's forced command: process 1 stops the machine on SIGTERM.
pub const STOP_COMMAND: &str = "kill -TERM 1";

/// Everything process 1 needs that the image lacks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootConfig {
    /// The guest's host name.
    pub hostname: String,
    /// The host's time when it wrote the file; the guest's clock is set to it.
    pub time: SystemTime,
    /// The guest's network, or none.
    pub network: Option<GuestNetwork>,
    /// The guest user, with the host's IDs.
    pub user: GuestUser,
    /// The shares, each bind-mounted at its host path.
    pub mounts: Vec<ShareMount>,
    /// Files written into the guest outside the shares.
    pub files: Vec<GuestFile>,
    /// The guest SSH server's keys.
    pub ssh: GuestSsh,
    /// The run's certificate authority, one PEM certificate, which the guest trusts; `None` for
    /// a VM without a network.
    pub ca_certificate: Option<String>,
}

/// The address of `eth0` and the default route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestNetwork {
    /// The guest's address.
    pub address: Ipv4Addr,
    /// The length of the network's prefix.
    pub prefix_len: u8,
    /// The default route's gateway.
    pub gateway: Ipv4Addr,
}

/// The user the guest's processes run as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestUser {
    /// The account's name in the image.
    pub name: String,
    /// The host's user ID.
    pub uid: u32,
    /// The host's group ID.
    pub gid: u32,
    /// The account's home directory.
    pub home: PathBuf,
}

/// One shared directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareMount {
    /// The directory's name under [`SHARE_ROOT`].
    pub name: String,
    /// Where the guest sees it: the host's path.
    pub path: PathBuf,
    /// Whether the guest's mount is read only; the host enforces it either way.
    pub read_only: bool,
}

/// A file written into the guest, outside the shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestFile {
    /// The absolute path in the guest.
    pub path: PathBuf,
    /// The file's permission bits.
    pub mode: u32,
    /// The file's contents.
    pub contents: String,
}

/// The guest SSH server's keys: the host key the host made, and the two public key lines the
/// server accepts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestSsh {
    /// The server's OpenSSH private host key.
    pub host_key: String,
    /// The public key line of the guest user's key.
    pub user_key: String,
    /// The public key line of the stop key, which only runs [`STOP_COMMAND`] as [`STOP_USER`].
    pub stop_key: String,
}

impl fmt::Debug for GuestSsh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestSsh").finish_non_exhaustive()
    }
}

/// A step of the guest's boot, which a boot failure names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootStep {
    /// The kernel's file systems, the root disk, and the share device.
    Mounts,
    /// Reading the boot file.
    BootFile,
    /// The shares at their host paths.
    Shares,
    /// The host name.
    Hostname,
    /// The clock.
    Clock,
    /// The network.
    Network,
    /// The guest user's IDs.
    User,
    /// The boot file's files.
    Files,
    /// The run's certificate authority in the guest's trust.
    Trust,
    /// The SSH server.
    Ssh,
}

impl fmt::Display for BootStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mounts => "mounts",
            Self::BootFile => "boot file",
            Self::Shares => "shares",
            Self::Hostname => "hostname",
            Self::Clock => "clock",
            Self::Network => "network",
            Self::User => "user",
            Self::Files => "files",
            Self::Trust => "trust",
            Self::Ssh => "ssh",
        })
    }
}

/// Why the boot file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum BootFileError {
    /// Nothing is at the path.
    #[error("the boot file is missing")]
    Missing,
    /// Something other than a regular file is at the path, such as a link.
    #[error("the boot file is not a regular file")]
    NotRegular,
    /// The file is larger than [`MAX_BOOT_FILE_BYTES`].
    #[error("the boot file is larger than {MAX_BOOT_FILE_BYTES} bytes")]
    TooLarge,
    /// The file could not be opened.
    #[error("cannot open the boot file")]
    Open(#[source] FsError),
    /// The file could not be read.
    #[error("cannot read the boot file")]
    Read(#[source] io::Error),
    /// The file is not a boot configuration.
    #[error("the boot file is not valid")]
    Json(#[source] serde_json::Error),
}

/// Reads the boot file at `path`, only when it is a regular file, and at most
/// [`MAX_BOOT_FILE_BYTES`] of it.
///
/// # Errors
///
/// A [`BootFileError`] for each way the file is missing, not a regular file, too large,
/// unreadable, or not a [`BootConfig`].
pub fn read_boot_file(path: &Path) -> Result<BootConfig, BootFileError> {
    let file = match open_regular(path, OpenMode::Read).map_err(BootFileError::Open)? {
        Opened::File(file) => file,
        Opened::Missing => return Err(BootFileError::Missing),
        Opened::NotRegular => return Err(BootFileError::NotRegular),
    };
    let bytes = read_capped(file, MAX_BOOT_FILE_BYTES)
        .map_err(BootFileError::Read)?
        .ok_or(BootFileError::TooLarge)?;
    serde_json::from_slice(&bytes).map_err(BootFileError::Json)
}

/// The guest SSH server's whole configuration, for the guest user `user`: keys only, root only
/// for forced commands, and Unix-socket forwards from the guest to the host only.
pub fn sshd_config(user: &str) -> String {
    format!(
        "HostKey {GUEST_HOST_KEY}\n\
         AuthorizedKeysFile {GUEST_AUTHORIZED_KEYS}/%u\n\
         AllowUsers {user} {STOP_USER}\n\
         PasswordAuthentication no\n\
         KbdInteractiveAuthentication no\n\
         UsePAM no\n\
         PermitRootLogin forced-commands-only\n\
         AllowTcpForwarding remote\n\
         PermitListen none\n\
         PermitOpen none\n\
         AllowStreamLocalForwarding remote\n\
         StreamLocalBindUnlink yes\n\
         X11Forwarding no\n\
         AllowAgentForwarding no\n\
         PermitTunnel no\n\
         PrintMotd no\n\
         PrintLastLog no\n\
         PidFile none\n"
    )
}

/// The guest user's authorized keys: the user key, with a terminal and forwards.
pub fn user_authorized_keys(user_key: &str) -> String {
    format!("restrict,pty,port-forwarding {user_key}\n")
}

/// Root's authorized keys: the stop key, which runs only [`STOP_COMMAND`].
pub fn stop_authorized_keys(stop_key: &str) -> String {
    format!("restrict,command=\"{STOP_COMMAND}\" {stop_key}\n")
}
