//! The script that starts a guest process: the host writes it into the run's private directory,
//! and the guest's server runs it with `sh`, so no value of the process passes through ssh's
//! command line or the server's environment.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// What a guest process is started with.
#[derive(Clone, Copy)]
pub struct LaunchScript<'a> {
    /// The working directory, a share's path.
    pub cwd: &'a Path,
    /// The process's whole environment.
    pub env: &'a [(OsString, OsString)],
    /// The program.
    pub program: &'a Path,
    /// The program's arguments.
    pub args: &'a [OsString],
    /// The file the script writes its process ID to, so the host can signal its group.
    pub pid_file: &'a Path,
}

/// Shows the environment by variable name only: values can be credentials.
impl fmt::Debug for LaunchScript<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("LaunchScript")
            .field("cwd", &self.cwd)
            .field("env", &env)
            .field("program", &self.program)
            .field("args", &self.args)
            .field("pid_file", &self.pid_file)
            .finish()
    }
}

/// A launch the script cannot carry.
#[derive(Debug, thiserror::Error)]
pub enum LaunchScriptError {
    /// A value holds a NUL byte, which no argument, variable, or path can hold.
    #[error("a value of the launch holds a NUL byte")]
    Nul,
    /// A variable name is empty or holds `=`.
    #[error("a variable name is empty or holds `=`")]
    VariableName {
        /// The name, decoded lossily.
        name: String,
    },
    /// The program's path holds `=`, which `env` would take for an assignment.
    #[error("the program's path holds `=`")]
    Program,
}

/// The script that starts `script`'s program in its working directory with exactly its
/// environment: it writes the shell's process ID to the pid file, ignores `INT`, `TERM`, and
/// `HUP` itself, and runs the program as its child, so a signal that ends the program gives 128
/// plus its number, and exits with the program's status. Each value is single-quoted byte for
/// byte.
///
/// # Errors
///
/// [`LaunchScriptError`] for a NUL anywhere, a variable name that is empty or holds `=`, and a
/// program path that holds `=`.
pub fn launch_script(script: &LaunchScript<'_>) -> Result<Vec<u8>, LaunchScriptError> {
    let values = [
        script.cwd.as_os_str(),
        script.program.as_os_str(),
        script.pid_file.as_os_str(),
    ]
    .into_iter()
    .chain(
        script
            .env
            .iter()
            .flat_map(|(name, value)| [name.as_os_str(), value.as_os_str()]),
    )
    .chain(script.args.iter().map(OsString::as_os_str));
    for value in values {
        if value.as_bytes().contains(&0) {
            return Err(LaunchScriptError::Nul);
        }
    }
    if let Some((name, _)) = script
        .env
        .iter()
        .find(|(name, _)| name.is_empty() || name.as_bytes().contains(&b'='))
    {
        return Err(LaunchScriptError::VariableName {
            name: name.to_string_lossy().into_owned(),
        });
    }
    if script.program.as_os_str().as_bytes().contains(&b'=') {
        return Err(LaunchScriptError::Program);
    }

    let mut out = b"cd ".to_vec();
    quote(&mut out, script.cwd.as_os_str());
    out.extend_from_slice(b" || exit 127\necho $$ > ");
    quote(&mut out, script.pid_file.as_os_str());
    out.extend_from_slice(b"\ntrap : INT TERM HUP\n/usr/bin/env -i --");
    for (name, value) in script.env {
        out.push(b' ');
        let mut assignment = name.clone();
        assignment.push("=");
        assignment.push(value);
        quote(&mut out, &assignment);
    }
    out.push(b' ');
    quote(&mut out, script.program.as_os_str());
    for arg in script.args {
        out.push(b' ');
        quote(&mut out, arg);
    }
    out.extend_from_slice(b"\nexit $?\n");
    Ok(out)
}

/// Appends `value` single-quoted for `/bin/sh`, with each `'` written as `'\''` and every other
/// byte as it is.
pub fn quote(out: &mut Vec<u8>, value: &OsStr) {
    out.push(b'\'');
    for &byte in value.as_bytes() {
        if byte == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
}
