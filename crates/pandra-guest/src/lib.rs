//! The Pandra VM's guest: what host and guest share about a boot (the boot file the host writes,
//! the guest's SSH server configuration, and the script that starts a guest process), and, on
//! Linux, the guest's process 1 and the boot steps it runs.

pub mod boot;
#[cfg(target_os = "linux")]
pub mod init;
pub mod launch;
#[cfg(target_os = "linux")]
mod netlink;
#[cfg(target_os = "linux")]
pub mod steps;
