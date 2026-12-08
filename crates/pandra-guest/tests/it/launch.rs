//! The launch script that starts a guest process, run by `sh` as the guest's server runs it.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use pandra_guest::launch::{LaunchScript, LaunchScriptError, launch_script};

/// A launch's values, owned, so a row can change one of them.
#[derive(Debug, Clone)]
struct Launch {
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
    program: PathBuf,
    args: Vec<OsString>,
    pid_file: PathBuf,
}

impl Launch {
    fn new(cwd: PathBuf, pid_file: PathBuf) -> Self {
        Self {
            cwd,
            env: vec![("A".into(), "1".into())],
            program: PathBuf::from("/usr/bin/printf"),
            args: vec!["%s".into()],
            pid_file,
        }
    }

    fn script(&self) -> Result<Vec<u8>, LaunchScriptError> {
        launch_script(&LaunchScript {
            cwd: &self.cwd,
            env: &self.env,
            program: &self.program,
            args: &self.args,
            pid_file: &self.pid_file,
        })
    }
}

fn with_nul(text: &str) -> OsString {
    OsString::from_vec([text.as_bytes(), b"\0x"].concat())
}

type Change = fn(&mut Launch);

#[test]
fn the_script_refuses() {
    let rows: [(&str, Change, &str); 9] = [
        (
            "a NUL in an argument",
            |launch| launch.args.push(with_nul("a")),
            "nul",
        ),
        (
            "a NUL in a value",
            |launch| launch.env.push(("B".into(), with_nul("b"))),
            "nul",
        ),
        (
            "a NUL in a name",
            |launch| launch.env.push((with_nul("B"), "b".into())),
            "nul",
        ),
        (
            "a NUL in cwd",
            |launch| launch.cwd = with_nul("/work").into(),
            "nul",
        ),
        (
            "a NUL in the program",
            |launch| launch.program = with_nul("/bin/true").into(),
            "nul",
        ),
        (
            "a NUL in the pid file",
            |launch| launch.pid_file = with_nul("/run/1").into(),
            "nul",
        ),
        (
            "an empty name",
            |launch| launch.env.push(("".into(), "b".into())),
            "variable name ",
        ),
        (
            "a name with =",
            |launch| launch.env.push(("B=C".into(), "d".into())),
            "variable name B=C",
        ),
        (
            "a program with =",
            |launch| launch.program = PathBuf::from("/opt/a=b/tool"),
            "program",
        ),
    ];
    for (name, change, expected) in rows {
        let mut launch = Launch::new(PathBuf::from("/work"), PathBuf::from("/run/1"));
        change(&mut launch);
        let got = match launch.script() {
            Ok(_) => "accepted".to_owned(),
            Err(LaunchScriptError::Nul) => "nul".to_owned(),
            Err(LaunchScriptError::VariableName { name }) => format!("variable name {name}"),
            Err(LaunchScriptError::Program) => "program".to_owned(),
        };
        assert_eq!(got, expected, "{name}");
    }
}

#[cfg(target_os = "linux")]
mod run {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::Command;

    use pandra_test_support::TempDir;

    use super::Launch;

    /// A row: the program, its arguments, its environment, and what it prints and exits with.
    struct Row {
        name: &'static str,
        program: &'static str,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
        stdout: Vec<u8>,
        code: i32,
    }

    #[test]
    fn the_script_runs_the_spec() {
        let dir = TempDir::new();
        let cwd = dir.path().join("a 'b\" $c");
        fs::create_dir(&cwd).expect("the working directory");
        let rows = [
            Row {
                name: "arguments byte for byte",
                program: "/usr/bin/printf",
                args: vec![
                    "%s\\0".into(),
                    "it's".into(),
                    "a  b".into(),
                    "line\nbreak".into(),
                    "$HOME `id`".into(),
                    "back\\slash".into(),
                    OsString::from_vec(vec![0xff, b'x', 0xfe]),
                    "".into(),
                ],
                env: vec![],
                stdout: [
                    b"it's\0a  b\0line\nbreak\0$HOME `id`\0back\\slash\0".as_slice(),
                    &[0xff, b'x', 0xfe, 0],
                    b"\0",
                ]
                .concat(),
                code: 0,
            },
            Row {
                name: "exactly the spec's environment",
                program: "/usr/bin/env",
                args: vec![],
                env: vec![
                    ("-FLAG".into(), "ok".into()),
                    ("A".into(), "1".into()),
                    ("B_C".into(), "it's $HOME".into()),
                    ("D".into(), OsString::from_vec(vec![b'x', 0xff])),
                    ("E".into(), "".into()),
                ],
                stdout: [
                    b"-FLAG=ok\nA=1\nB_C=it's $HOME\nD=x".as_slice(),
                    &[0xff],
                    b"\nE=\n",
                ]
                .concat(),
                code: 0,
            },
            Row {
                name: "the working directory",
                program: "/bin/pwd",
                args: vec![],
                env: vec![],
                stdout: [cwd.as_os_str().as_encoded_bytes(), b"\n"].concat(),
                code: 0,
            },
            Row {
                name: "the program's exit code",
                program: "/bin/sh",
                args: vec!["-c".into(), "exit 3".into()],
                env: vec![],
                stdout: vec![],
                code: 3,
            },
        ];
        for row in rows {
            let pid_file = dir.path().join(format!("{}.pid", row.name));
            let mut launch = Launch::new(cwd.clone(), pid_file.clone());
            launch.program = PathBuf::from(row.program);
            launch.args = row.args;
            launch.env = row.env;
            let script = dir.path().join(format!("{}.sh", row.name));
            fs::write(&script, launch.script().expect("a script")).expect("write the script");
            let child = Command::new("/bin/sh")
                .arg(&script)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("SHELL_OWN", "1")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("start sh");
            let pid = child.id();
            let output = child.wait_with_output().expect("wait for sh");
            assert_eq!(output.stdout, row.stdout, "{}: standard output", row.name);
            assert_eq!(
                (output.status.code(), output.status.signal()),
                (Some(row.code), None),
                "{}: the exit status",
                row.name
            );
            assert_eq!(
                fs::read_to_string(&pid_file).expect("the pid file"),
                format!("{pid}\n"),
                "{}: the pid file",
                row.name
            );
        }
    }
}

#[test]
fn launch_values_stay_out_of_debug() {
    let launch = Launch {
        env: vec![("TOKEN".into(), "SECRET-VALUE".into())],
        ..Launch::new(PathBuf::from("/work"), PathBuf::from("/run/1"))
    };
    let text = format!(
        "{:?}",
        LaunchScript {
            cwd: &launch.cwd,
            env: &launch.env,
            program: &launch.program,
            args: &launch.args,
            pid_file: &launch.pid_file,
        }
    );
    assert!(text.contains("TOKEN"), "the name is shown: {text}");
    assert!(!text.contains("SECRET-VALUE"), "the value is not: {text}");
}
