//! The bridge to the guest's SSH server: a Unix socket in the run owner's private directory whose
//! connections, made by ssh's `ProxyCommand`, are each copied to a connection to the guest.

use std::fs::{self, Permissions};
use std::future::Future;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

/// The permissions of the socket: the user's only, as in the private directory that holds it.
const SOCKET_MODE: u32 = 0o600;

/// How long the bridge waits after a failed accept, such as one the descriptor limit refused.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// Binds the bridge's socket at `path` with mode 0600, first removing a socket a killed owner
/// left there; anything else at the path is left, and the bind fails.
///
/// # Errors
///
/// The error of the removal, the bind, or setting the mode.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub fn bind_bridge(path: &Path) -> io::Result<UnixListener> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket()) {
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    if let Err(error) = fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE)) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(listener)
}

/// Serves the bridge: for each client `listener` accepts, calls `connect` for a connection to
/// the guest and copies both ways until either side ends, then closes both. A connector's error
/// closes that client only. It returns only when dropped, which ends every connection.
pub async fn serve_bridge<C, F, S>(listener: UnixListener, connect: C)
where
    C: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = io::Result<S>> + Send + 'static,
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((mut client, _)) => {
                    let guest = connect();
                    connections.spawn(async move {
                        if let Ok(guest) = guest.await {
                            copy_until_either_ends(&mut client, guest).await;
                        }
                    });
                }
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// Copies both ways until either side ends or fails. A half-closed connection would keep an idle
/// ssh waiting on a guest whose server is gone, since `nc` ends only when its socket is closed
/// both ways.
async fn copy_until_either_ends<S>(client: &mut UnixStream, guest: S)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut client_read, mut client_write) = client.split();
    let (mut guest_read, mut guest_write) = tokio::io::split(guest);
    tokio::select! {
        _ = tokio::io::copy(&mut client_read, &mut guest_write) => {}
        _ = tokio::io::copy(&mut guest_read, &mut client_write) => {}
    }
}
