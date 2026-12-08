//! An attached launch: the harness's server on pipes and its client on the terminal, which
//! connects to the Unix socket the run serves. The socket is bound before either process starts,
//! so the client finds it however fast it starts.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use tokio::net::UnixListener;

use crate::launch::{BackendError, HarnessProcess, ProcessSpec, StopSignal, io_error, spawn};
use crate::terminal::TerminalSession;

/// The permissions of the socket: the user's only, as in the private directory that holds it.
const SOCKET_MODE: u32 = 0o600;

/// Writes the files of `server`, which creates the run's private directory, binds `socket` with
/// mode 0600, and starts `server` on pipes and then `client`, made with
/// [`StdioMode::Terminal`](pandra_harness::StdioMode::Terminal), on the terminal, without writing
/// files again. A failure after the bind removes the socket and stops what was started.
///
/// # Errors
///
/// The errors of [`launch`](crate::launch), and [`BackendError::Io`] when the socket cannot be
/// bound or its mode set.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub fn launch_attached(
    server: &ProcessSpec,
    client: &ProcessSpec,
    socket: &Path,
) -> Result<(HarnessProcess, TerminalSession, UnixListener), BackendError> {
    server.write_files()?;
    let listener = UnixListener::bind(socket).map_err(io_error("bind the socket"))?;
    let started = fs::set_permissions(socket, Permissions::from_mode(SOCKET_MODE))
        .map_err(io_error("set the socket's mode"))
        .and_then(|()| spawn(server));
    let mut process = match started {
        Ok(process) => process,
        Err(error) => {
            let _ = fs::remove_file(socket);
            return Err(error);
        }
    };
    match TerminalSession::spawn(client) {
        Ok(terminal) => Ok((process, terminal, listener)),
        Err(error) => {
            process.signal(StopSignal::Kill);
            let _ = fs::remove_file(socket);
            Err(error)
        }
    }
}
