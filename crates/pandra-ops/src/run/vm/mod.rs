//! Runs on the VM backend: the plan a preflight makes of one, and what of the host a guest
//! receives.

pub(crate) mod acp;
pub(crate) mod disk;
pub(crate) mod egress;
pub(crate) mod env;
pub(crate) mod git;
pub(crate) mod hooks;
pub(crate) mod host;
pub(crate) mod lifecycle;
pub(crate) mod login;
pub(crate) mod network;
pub(crate) mod plan;
pub(crate) mod publish;
pub(crate) mod start;
pub(crate) mod tokens;

#[cfg(feature = "failpoints")]
pub(crate) mod test_guest {
    use std::fmt;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use futures_util::future::BoxFuture;
    use pandra_vm::{HostLimits, MachineScript};
    use tokio::net::UnixStream;

    /// What stands in for the VM in tests: a connector to a guest's SSH server, which gets the
    /// boot file's path, and what the machine would report. The production code runs around it.
    #[derive(Clone)]
    pub struct TestGuest {
        /// Starts the guest's SSH server for one connection, given the boot file's path.
        #[expect(clippy::type_complexity, reason = "the one field of this type")]
        pub connect: Arc<dyn Fn(&Path) -> BoxFuture<'static, io::Result<UnixStream>> + Send + Sync>,
        /// The guest's user, which the test runs as.
        pub user: String,
        /// The directory that stands for the guest's run directory.
        pub run_dir: PathBuf,
        /// The CPUs and memory the stand-in machine allows; a test guest is always supported.
        pub limits: HostLimits,
        /// The scripted machine the run starts in place of the framework's, whose start and
        /// forced stop answer as its script says; `None` runs no machine, and the guest's own
        /// stop stands for the machine's.
        pub machine: Option<MachineScript>,
        /// The guest's end of its network device: called once per start, its datagram socket's
        /// other end goes to the run's stack; `None` runs no network, as the machine stub has.
        pub network: Option<Arc<dyn Fn() -> std::os::fd::OwnedFd + Send + Sync>>,
    }

    impl fmt::Debug for TestGuest {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("TestGuest")
                .field("user", &self.user)
                .field("run_dir", &self.run_dir)
                .field("limits", &self.limits)
                .field("machine", &self.machine)
                .finish_non_exhaustive()
        }
    }
}
