//! The fake harness installed on a `PATH` directory, with scenarios for the common runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use crate::bins::workspace_bin;
use crate::fake_harness::fold_records;
use crate::fake_harness::{Invocation, RECORD_SUFFIX, Record, SCENARIO_SUFFIX, Scenario};

/// The name Pandra looks for on `PATH` for Claude Code, which [`HarnessFixture::install`] uses.
const CLAUDE: &str = "claude";

/// The file the builders' scenarios create once the `initialize` request is read.
pub const INITIALIZED_ACK: &str = "initialized.ack";

/// The file the builders' scenarios create once the prompt is read.
pub const PROMPT_ACK: &str = "prompt.ack";

/// The file the fake harness of a scenario that takes a message creates once it read the message.
pub const MESSAGE_ACK: &str = "message.ack";

/// How often [`HarnessFixture::wait_for`] looks for the file.
const POLL: Duration = Duration::from_millis(2);

/// The fake harness installed under a harness's program name in a directory, to put on `PATH`.
#[derive(Debug)]
pub struct HarnessFixture {
    dir: PathBuf,
    program: String,
}

impl HarnessFixture {
    /// Installs the fake harness into `dir` as `claude` and writes `scenario` beside it.
    ///
    /// # Panics
    ///
    /// As [`Self::install_as`].
    pub fn install(dir: &Path, scenario: &Scenario) -> HarnessFixture {
        Self::install_as(dir, CLAUDE, scenario)
    }

    /// As [`Self::install`], but the program is always a regular file, since the entry of a managed
    /// installation cannot be a link. On macOS it is a copy rather than [`Self::install_as`]'s
    /// symbolic link, because a hard link can be killed there, so its first start waits while macOS
    /// checks the new file.
    ///
    /// # Panics
    ///
    /// As [`Self::install_as`].
    pub fn install_managed(dir: &Path, scenario: &Scenario) -> HarnessFixture {
        Self::install_managed_as(dir, CLAUDE, scenario)
    }

    /// As [`Self::install_managed`], as `program`.
    ///
    /// # Panics
    ///
    /// As [`Self::install_as`].
    pub fn install_managed_as(dir: &Path, program: &str, scenario: &Scenario) -> HarnessFixture {
        let fixture = Self::install_as(dir, program, scenario);
        #[cfg(target_os = "macos")]
        {
            let entry = dir.join(program);
            fs::remove_file(&entry).expect("remove the fake harness link");
            fs::copy(workspace_bin("pandra-fake-harness"), &entry).expect("copy the fake harness");
        }
        fixture
    }

    /// Installs the fake harness into `dir` as `program` (`claude`, `codex`, `pi`, or `agy`) and writes
    /// `scenario` beside it; several programs can share a directory, each with its own scenario,
    /// version, and record.
    ///
    /// The binary is linked rather than copied where possible: macOS checks every new executable
    /// file the first time it runs, which takes from half a second to half a minute per copy,
    /// while a link reaches a file it checked already. On macOS the link is symbolic, because the kernel can kill a
    /// process started through a hard link to a signed binary (as Cargo found, rust-lang/cargo
    /// issue 10060); the fake harness still finds its scenario beside the link there, since macOS
    /// reports the path it was started through. Elsewhere it is a hard link where `dir` is on the
    /// same file system, and a copy otherwise. The binary runs once before the first link is
    /// made, because macOS can kill a process that starts while another start of the same
    /// unchecked file is being checked.
    ///
    /// # Panics
    ///
    /// When the files cannot be written, or the fake harness binary is missing (see
    /// [`workspace_bin`]).
    pub fn install_as(dir: &Path, program: &str, scenario: &Scenario) -> HarnessFixture {
        static RAN: Once = Once::new();
        let binary = workspace_bin("pandra-fake-harness");
        run_once(&RAN, &binary);
        link_binary(&binary, &dir.join(program));
        let scenario = serde_json::to_vec(scenario).expect("a scenario is JSON");
        fs::write(dir.join(format!("{program}{SCENARIO_SUFFIX}")), scenario)
            .expect("write the scenario");
        HarnessFixture {
            dir: dir.to_path_buf(),
            program: program.to_owned(),
        }
    }

    /// The fake harness that is already in `dir` as `program`, such as a managed installation
    /// staged by copying the binary, whose scenario and record are beside it.
    pub fn at(dir: &Path, program: &str) -> HarnessFixture {
        HarnessFixture {
            dir: dir.to_path_buf(),
            program: program.to_owned(),
        }
    }

    /// The directory holding the program, for the `PATH` of the code under test.
    pub fn path_dir(&self) -> &Path {
        &self.dir
    }

    /// What each start of the fake harness received, oldest first. A record counts once its line
    /// ends, since a harness may be appending while a test polls.
    ///
    /// # Panics
    ///
    /// When the record file exists but cannot be read.
    pub fn invocations(&self) -> Vec<Invocation> {
        let path = self.dir.join(format!("{}{RECORD_SUFFIX}", self.program));
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read {}: {error}", path.display()),
        };
        // Cut before decoding: a partial write can also end inside a character.
        let end = bytes.iter().rposition(|&byte| byte == b'\n').unwrap_or(0);
        let complete = std::str::from_utf8(&bytes[..end]).expect("the fake harness writes UTF-8");
        fold_records(complete.lines().map(|line| {
            serde_json::from_str::<Record>(line).expect("the fake harness writes valid records")
        }))
    }

    /// Waits until the fake harness created `file` (an acknowledgement named in the scenario),
    /// for at most `limit`.
    ///
    /// # Panics
    ///
    /// When the file does not appear in time.
    pub fn wait_for(&self, file: &str, limit: Duration) {
        let path = self.dir.join(file);
        let deadline = Instant::now() + limit;
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "the fake harness did not create {} within {limit:?}",
                path.display()
            );
            thread::sleep(POLL);
        }
    }
}

/// Links `program` to `binary`: symbolically on macOS, elsewhere with a hard link or, across file
/// systems, a copy (see [`HarnessFixture::install`] for why).
pub(crate) fn link_binary(binary: &Path, program: &Path) {
    #[cfg(target_os = "macos")]
    let linked = std::os::unix::fs::symlink(binary, program);
    #[cfg(not(target_os = "macos"))]
    let linked = fs::hard_link(binary, program).or_else(|_| fs::copy(binary, program).map(drop));
    linked.unwrap_or_else(|error| panic!("install {}: {error}", program.display()));
}

/// Runs `binary` once per process (`ran` is the binary's own), so that macOS has checked it
/// before links to it start.
pub(crate) fn run_once(ran: &'static Once, binary: &Path) {
    ran.call_once(|| {
        // Without a scenario beside it the program only fails, which is all this needs.
        let _ = Command::new(binary)
            .arg("--version")
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}
