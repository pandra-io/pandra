//! `y`'s copy: the system's clipboard program first, as k9s and lazygit run it, and the terminal's
//! clipboard through an OSC 52 sequence when none takes the text.

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use pandra_fs::{CancelToken, EnvVars, GroupChild, find_program};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

/// The longest base64 payload an OSC 52 sequence carries, k9s's limit, which terminals such as
/// xterm keep under.
pub(crate) const OSC52_LIMIT: usize = 74_994;

/// How long a clipboard program has to take the text and end before its process group is stopped.
const DEADLINE: Duration = Duration::from_secs(2);

/// The variables a clipboard program gets from the console's environment, those it has: where to
/// find programs and the home directory, and what reaches the X11 or Wayland display and the
/// session's bus.
const KEPT: [&str; 7] = [
    "PATH",
    "HOME",
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// The clipboard programs of this platform, in the order they are tried, with their arguments.
#[cfg(target_os = "macos")]
const PROGRAMS: &[(&str, &[&str])] = &[("pbcopy", &[])];
#[cfg(not(target_os = "macos"))]
const PROGRAMS: &[(&str, &[&str])] = &[
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
];

/// The length of `text`'s base64 encoding, which [`OSC52_LIMIT`] bounds.
pub(crate) fn encoded_len(text: &str) -> usize {
    text.len().div_ceil(3) * 4
}

/// The OSC 52 sequence that puts `text` on the terminal's clipboard, or `None` when its payload
/// would pass [`OSC52_LIMIT`].
pub(crate) fn osc52(text: &str) -> Option<String> {
    (encoded_len(text) <= OSC52_LIMIT).then(|| {
        let payload = base64::engine::general_purpose::STANDARD.encode(text);
        format!("\u{1b}]52;c;{payload}\u{7}")
    })
}

/// Gives `text` to the first clipboard program of this platform that `env`'s `PATH` holds; returns
/// whether it took it: it read the whole text and ended with status 0 within [`DEADLINE`].
///
/// The program gets only the [`KEPT`] variables of `env`, runs in `/` in a process group of its
/// own, and its output goes to `/dev/null`, since `xclip` and `wl-copy` leave a process that serves
/// the clipboard and keeps what they inherited. At the deadline, or when `cancel` is cancelled, its
/// process group is stopped, so no writer and no process of its group outlives the copy.
pub(crate) async fn copy_with_program(text: &str, env: &EnvVars, cancel: &CancelToken) -> bool {
    let Some((program, args)) = PROGRAMS
        .iter()
        .find_map(|(name, args)| Some((find_program(name, env)?, *args)))
    else {
        return false;
    };
    let kept: Vec<(OsString, OsString)> = KEPT
        .iter()
        .filter_map(|name| Some(((*name).into(), env.get(name)?.to_owned())))
        .collect();
    let mut command = Command::new(&program);
    command
        .args(args)
        .env_clear()
        .envs(kept)
        .current_dir(Path::new("/"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = GroupChild::spawn(&mut command) else {
        return false;
    };
    let input = child.child_mut().stdin.take();
    let run = async {
        if let Some(mut pipe) = input {
            // A program that closed its input before the end did not take the whole text.
            pipe.write_all(text.as_bytes()).await.ok()?;
            // Dropping the pipe closes it, so the program sees the end of the text.
        }
        child.child_mut().wait().await.ok()
    };
    let status = tokio::select! {
        status = tokio::time::timeout(DEADLINE, run) => status.ok().flatten(),
        () = cancel.cancelled() => None,
    };
    if let Some(status) = status {
        return status.code() == Some(0);
    }
    // Reaped, so nothing of the program is left; the group was killed.
    let _ = child.kill_and_reap().await;
    false
}
