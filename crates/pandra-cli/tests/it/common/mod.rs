//! What the black-box tests of the binary share: a sandbox with temporary user directories and
//! readers for what the binary prints.

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use jsonschema::Validator;
use pandra_test_support::{FakeRelease, FakeReleaseServer, TempDir};
use serde_json::Value;

use crate::runs::RunFixture;

/// A temporary home and project directory for one test.
pub(crate) struct Sandbox {
    pub(crate) root: TempDir,
}

impl Sandbox {
    pub(crate) fn new() -> Self {
        let root = TempDir::new();
        for dir in ["home", "config", "data", "cache"] {
            fs::create_dir(root.path().join(dir)).expect("create a user directory");
        }
        Self { root }
    }

    /// A new, empty project directory named `name`.
    pub(crate) fn project(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        fs::create_dir(&dir).expect("create the project directory");
        dir
    }

    /// Runs `pandra` in `dir` with only the user directories and `extra` in its environment, so the
    /// tester's own variables, such as `NO_COLOR` or Git's configuration, change nothing.
    pub(crate) fn pandra<I, S>(&self, dir: &Path, args: I, extra: &[(&str, &str)]) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command(dir, args, extra).output().expect("run pandra")
    }

    /// The command [`pandra`](Self::pandra) runs, for a test that starts it in the background.
    pub(crate) fn command<I, S>(&self, dir: &Path, args: I, extra: &[(&str, &str)]) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        command_in(self.root.path(), dir, args, extra)
    }

    /// `program` with `args` in `dir` and the environment [`command`](Self::command) gives
    /// `pandra`, for a shell or another program a test runs as a user would.
    pub(crate) fn program<P, I, S>(
        &self,
        program: P,
        dir: &Path,
        args: I,
        extra: &[(&str, &str)],
    ) -> Command
    where
        P: AsRef<OsStr>,
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        program_in(self.root.path(), program, dir, args, extra)
    }
}

/// The command [`Sandbox::command`] builds in the sandbox whose root is `root`, for a helper
/// child of the test binary, which has only the root's path.
pub(crate) fn command_in<I, S>(root: &Path, dir: &Path, args: I, extra: &[(&str, &str)]) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    program_in(root, env!("CARGO_BIN_EXE_pandra"), dir, args, extra)
}

/// `program` with `args` in `dir`, with only the user directories of the sandbox whose root is
/// `root`, the ceiling, and `extra` in its environment, `extra` last so a caller's value wins.
#[expect(
    clippy::disallowed_methods,
    reason = "the builder every sandboxed command of the binary goes through"
)]
fn program_in<P, I, S>(
    root: &Path,
    program: P,
    dir: &Path,
    args: I,
    extra: &[(&str, &str)],
) -> Command
where
    P: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        // No repository above the sandbox counts, whatever the machine has. The ceiling is the
        // sandbox's parent, since a ceiling stops only a search that starts below it: a command
        // run at the sandbox's root is stopped, and one run below it still finds a repository
        // there.
        .env(
            "GIT_CEILING_DIRECTORIES",
            root.parent().expect("the sandbox's parent"),
        )
        .envs(extra.iter().copied());
    command
}

pub(crate) fn schema(name: &str) -> Validator {
    let path = format!(
        "{}/../pandra-protocol/schemas/1.0/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let schema: Value = serde_json::from_str(&fs::read_to_string(path).expect("read schema"))
        .expect("schema is JSON");
    jsonschema::validator_for(&schema).expect("schema compiles")
}

/// Asserts that `document` is valid under the schema `name`, printing every error and the
/// document when it is not.
#[track_caller]
pub(crate) fn assert_valid(name: &str, document: &Value) {
    let errors: Vec<String> = schema(name)
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:?}\n{document}");
}

/// The standard output of `out`, which must have succeeded.
#[track_caller]
pub(crate) fn ok(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    text(&out.stdout)
}

pub(crate) fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not one JSON document ({error}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

pub(crate) fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("output is UTF-8")
}

/// Runs `pandra` in the sandbox's root with `extra` in its environment and `stdin` as its standard
/// input.
pub(crate) fn with_stdin(
    sandbox: &Sandbox,
    args: &[&str],
    extra: &[(&str, &str)],
    stdin: &[u8],
) -> Output {
    let mut child = sandbox
        .command(sandbox.root.path(), args, extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    child
        .stdin
        .take()
        .expect("standard input")
        .write_all(stdin)
        .expect("write the standard input");
    child.wait_with_output().expect("pandra ends")
}

/// A fake release bucket serving Claude Code 2.1.311.
pub(crate) fn release_server() -> FakeReleaseServer {
    FakeReleaseServer::start(
        "2.1.311",
        vec![FakeRelease::everywhere(
            "2.1.311",
            FakeReleaseServer::script_binary("2.1.311"),
        )],
    )
}

/// A home with the default configuration and data directories, so paths under it show as `~/`,
/// a `bin` for `PATH`, a project, and a [`release_server`].
pub(crate) struct Home {
    pub(crate) root: TempDir,
    pub(crate) server: FakeReleaseServer,
}

impl Home {
    pub(crate) fn new() -> Self {
        Self::with_server(release_server())
    }

    /// A home whose release bucket is `server`.
    pub(crate) fn with_server(server: FakeReleaseServer) -> Self {
        let root = TempDir::new();
        for dir in ["home", "bin", "project"] {
            fs::create_dir(root.path().join(dir)).expect("create a directory");
        }
        Self { root, server }
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.home().join(".local/share/pandra")
    }

    /// Runs `pandra` in the project with only the home, `bin` as `PATH`, and the release bucket
    /// in its environment.
    pub(crate) fn pandra<I, S>(&self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.pandra_with(args, &[])
    }

    /// [`pandra`](Self::pandra) with `extra` in the environment too.
    #[expect(
        clippy::disallowed_methods,
        reason = "the default user directories under HOME, which the sandbox's XDG variables would replace"
    )]
    pub(crate) fn pandra_with<I, S>(&self, args: I, extra: &[(&str, &str)]) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Command::new(env!("CARGO_BIN_EXE_pandra"))
            .args(args)
            .current_dir(self.root.path().join("project"))
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.root.path().join("bin"))
            .env("SSL_CERT_FILE", self.server.ca_file())
            .env("PANDRA_TEST_HARNESS_RELEASES", self.server.base_url())
            // No repository above the temporary directory counts, whatever the machine has.
            .env("GIT_CEILING_DIRECTORIES", self.root.path())
            .envs(extra.iter().copied())
            .stdin(Stdio::null())
            .output()
            .expect("run pandra")
    }
}

/// The arguments of the `pandra` command on the line after `intro` in `stderr`, as a shell reads
/// them.
pub(crate) fn printed_step(stderr: &str, intro: &str) -> Vec<String> {
    let mut lines = stderr.lines();
    lines
        .find(|line| line.trim_end().ends_with(intro))
        .unwrap_or_else(|| panic!("no {intro:?} in: {stderr}"));
    let step = lines.next().expect("the step's command").trim();
    let args = step
        .strip_prefix("pandra ")
        .unwrap_or_else(|| panic!("not a pandra command: {step}"));
    let parsed = Command::new("sh")
        .arg("-c")
        .arg(format!("printf '%s\\0' {args}"))
        .output()
        .expect("run sh");
    assert!(parsed.status.success(), "{step}: {}", text(&parsed.stderr));
    String::from_utf8(parsed.stdout)
        .expect("UTF-8")
        .split_terminator('\0')
        .map(str::to_owned)
        .collect()
}

/// Runs the `pandra` command on the line after `intro` in `stderr`, as printed.
pub(crate) fn run_step(fixture: &RunFixture, stderr: &str, intro: &str) -> Output {
    fixture.pandra(printed_step(stderr, intro))
}

/// Makes the stored package `digest` (`sha256:<hex>`) of the sandbox whose root is `root` one the
/// current format refuses, as an earlier Pandra could leave it: its directory made writable,
/// with `initial-prompt.md` written into it.
pub(crate) fn make_unreadable(root: &Path, digest: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let hex = digest.strip_prefix("sha256:").expect("a sha256 digest");
    let dir = root.join("data/pandra/store/packages/sha256").join(hex);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("make it writable");
    fs::write(dir.join("initial-prompt.md"), "Say hi.\n").expect("write initial-prompt.md");
}
