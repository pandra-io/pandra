//! The server's input, read on a task of its own, so that its end is seen also while the server
//! waits for a client that stopped reading.

use pandra_fs::CancelToken;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, SimplexStream};

/// How many bytes of the client's input are read ahead of the server: the requests of a client
/// that closes its input while an answer waits for it to read them fit.
const READ_AHEAD: usize = 1024 * 1024;

/// How many bytes one read of the input takes at most.
const READ_CHUNK: usize = 64 * 1024;

/// Reads `input` on a task of its own, and returns what the server reads: the same bytes. Ends what
/// it returns, and cancels `ended`, once the input ends or fails.
pub(crate) fn watch(
    mut input: impl AsyncRead + Unpin + Send + 'static,
    ended: CancelToken,
) -> ReadHalf<SimplexStream> {
    let (read, mut write) = tokio::io::simplex(READ_AHEAD);
    tokio::spawn(async move {
        let mut chunk = vec![0; READ_CHUNK];
        while let Ok(read @ 1..) = input.read(&mut chunk).await {
            if write.write_all(&chunk[..read]).await.is_err() {
                break;
            }
        }
        ended.cancel();
        // A half of a simplex ends its reader's input only when it is shut down, not when dropped.
        let _ = write.shutdown().await;
    });
    read
}
