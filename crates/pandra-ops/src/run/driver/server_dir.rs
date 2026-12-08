//! The MCP servers of a harness that reports none: the folder it writes for each server whose
//! tools it listed, in its server status directory, which each launch first moves aside so that
//! only that launch's folders count.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use pandra_fs::{check_own_dir, dirs_in_own_dir, random_bytes, to_hex};
use pandra_harness::{McpServerStatus, McpStatus};
use pandra_package::Escaped;
use pandra_protocol::ErrorCode;
use tokio::time::Instant;

use super::{Controller, DriveError};
use crate::run::mcp::{PlannedServer, mcp_wait};
use crate::{Context, OpError};

/// How long the driver waits between two looks for the folders.
const POLL: Duration = Duration::from_millis(100);

/// The folder of the home that holds the status directories of earlier launches, which no
/// harness reads.
const STALE: &str = "pandra-stale";

/// What a server whose folder did not appear is reported with.
const NOT_LISTED: &str = "its tools were not listed";

/// Moves the status directory `dir` that an earlier launch left in `home`, below `data_dir`, into
/// the home's `pandra-stale` folder under a name of its own, in one rename, however much it holds;
/// a missing directory is left missing.
///
/// # Errors
///
/// `io_error` when a directory from the data directory to `dir`'s parent, or the stale folder,
/// is a link or a file, or the move fails, and `launch_failed` when the new name is taken.
pub(crate) fn set_aside(data_dir: &Path, home: &Path, dir: &str) -> Result<(), OpError> {
    let path = home.join(dir);
    let parent = path.parent().unwrap_or(home);
    if !check_own_dir(data_dir, parent)? {
        return Ok(());
    }
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_failure("inspect", &path, &error)),
    }
    let stale = home.join(STALE);
    if !check_own_dir(data_dir, &stale)? {
        fs::create_dir(&stale).map_err(|error| io_failure("create", &stale, &error))?;
    }
    let target = stale.join(format!("mcp-{}", to_hex(&random_bytes::<8>()?)));
    // A rename replaces an empty directory, so a name another process took is refused first.
    if fs::symlink_metadata(&target).is_ok() {
        return Err(OpError::new(
            ErrorCode::LaunchFailed,
            format!(
                "{}: cannot move the harness's MCP folder there: the name is taken",
                Escaped(target.display())
            ),
        ));
    }
    fs::rename(&path, &target).map_err(|error| io_failure("move", &path, &error))
}

impl Controller {
    /// The statuses of the `expected` servers of a harness that writes a folder for each server
    /// whose tools it listed into `dir`, below `data_dir`: it looks every 100 ms for each folder
    /// not yet found, until each is found or the servers' wait has passed, while it answers the
    /// harness as [`Self::servers`] does. A server whose folder appeared is connected, and each
    /// other server is reported as not listed.
    ///
    /// A look follows no link and reads only the expected names, so its work is bounded by the
    /// servers the run declared, never by what the directory holds; a directory between the data
    /// directory and `dir` that is a link or a file ends the looking, so the servers not found by
    /// then count as not connected.
    ///
    /// # Errors
    ///
    /// As [`Self::servers`].
    pub(crate) async fn listed_servers(
        &mut self,
        cx: &Context,
        (data_dir, dir): (&Path, &Path),
        expected: &[PlannedServer],
    ) -> Result<Vec<McpServerStatus>, DriveError> {
        let hard = cx.hard_cancel();
        let wait = (cx.limits().server_wait).unwrap_or_else(|| mcp_wait(expected));
        let deadline = Instant::now() + wait;
        let names: Vec<&str> = expected.iter().map(|server| server.name.as_str()).collect();
        let mut found = vec![false; expected.len()];
        loop {
            let readable = dirs_in_own_dir(data_dir, dir, &names);
            if let Ok(Some(dirs)) = &readable {
                for (seen, is_dir) in found.iter_mut().zip(dirs) {
                    *seen = *seen || *is_dir;
                }
            }
            let now = Instant::now();
            if readable.is_err() || found.iter().all(|found| *found) || now >= deadline {
                break;
            }
            // The last wait ends at the deadline, so a server that started late is still seen.
            self.read_until(hard, (now + POLL).min(deadline)).await?;
        }
        Ok(expected
            .iter()
            .zip(found)
            .map(|(server, found)| McpServerStatus {
                name: server.name.as_str().to_owned(),
                status: if found {
                    McpStatus::Connected
                } else {
                    McpStatus::Other(NOT_LISTED.to_owned())
                },
                error: None,
            })
            .collect())
    }
}

fn io_failure(verb: &str, path: &Path, error: &io::Error) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!("{}: cannot {verb} it: {error}", Escaped(path.display())),
    )
}
