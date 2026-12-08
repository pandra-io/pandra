//! A response streamed to a file: the body hashed as it is written, started again on a retry, and
//! the file removed on every outcome but a success.

use std::fs;
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use pandra_fs::CancelToken;
use sha2::Digest as _;

use super::{HttpClient, Method, Request, Response, Sink, is_success};
use crate::HttpError;

/// The file of [`HttpClient::send_to_file`], hashed as it is written, which reports its length
/// to `progress` after each change.
struct HashedFile<'a> {
    file: fs::File,
    hasher: sha2::Sha256,
    len: u64,
    progress: &'a mut (dyn FnMut(u64) + Send),
}

impl Sink for HashedFile<'_> {
    fn restart(&mut self) -> io::Result<()> {
        self.file.restart()?;
        self.hasher = sha2::Sha256::new();
        self.len = 0;
        (self.progress)(0);
        Ok(())
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        Sink::write(&mut self.file, chunk)?;
        self.hasher.update(chunk);
        self.len = self
            .len
            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        (self.progress)(self.len);
        Ok(())
    }
}

/// What [`HttpClient::send_to_file`] got.
#[derive(Debug)]
pub enum FileResponse {
    /// A success status: the body is in the file.
    Written {
        /// The body's SHA-256.
        sha256: [u8; 32],
        /// The body's length in bytes.
        len: u64,
        /// The URL the body came from, after redirects.
        final_url: String,
    },
    /// Any other status: the file is removed, and the body is cut to `max_error_body`.
    Refused(Response),
}

impl HttpClient {
    /// [`HttpClient::send`] for a `GET` whose success body goes to `path`, created new with mode
    /// 0600 before the first request and synced, within `request.max_body` bytes. A retry after a
    /// broken transfer starts the file and its hash again. On every outcome but
    /// [`FileResponse::Written`] the file is removed before this returns. `progress` gets the bytes
    /// the file holds after each write, and 0 when a retry starts it again.
    ///
    /// # Errors
    ///
    /// As [`HttpClient::send`], and [`HttpError::Io`] when the file cannot be created, written, or
    /// synced, also when `path` exists already, in which case nothing is sent.
    pub async fn send_to_file(
        &self,
        request: &Request<'_>,
        max_error_body: u64,
        path: &Path,
        cancel: &CancelToken,
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<FileResponse, HttpError> {
        debug_assert!(
            request.method == Method::Get,
            "only a GET's body goes to a file"
        );
        // A request that cannot be sent is refused before the file exists.
        let prepared = self.prepare(request, cancel)?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(HttpError::Io)?;
        let mut sink = HashedFile {
            file,
            hasher: sha2::Sha256::new(),
            len: 0,
            progress,
        };
        let mut unbounded = u64::MAX;
        let answer = match self
            .send_into(
                request,
                prepared,
                &mut sink,
                max_error_body,
                &mut unbounded,
                cancel,
            )
            .await
        {
            Ok(response) if is_success(response.status) => sink
                .file
                .sync_all()
                .map_err(HttpError::Io)
                .map(|()| FileResponse::Written {
                    sha256: sink.hasher.finalize().into(),
                    len: sink.len,
                    final_url: response.final_url,
                }),
            Ok(response) => Ok(FileResponse::Refused(response)),
            Err(error) => Err(error),
        };
        if !matches!(answer, Ok(FileResponse::Written { .. })) {
            // The outcome is the error already reported; a file left behind lies in the caller's
            // private directory.
            let _ = fs::remove_file(path);
        }
        answer
    }
}
