//! The release scripts, run with local files.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use pandra_package::Digest;
use pandra_test_support::{TarEntry, TempDir, tar_gz};

/// The four release targets, as the archives name them.
const TRIPLES: [&str; 4] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
];

/// A `curl` that copies the release archive the installer asks for from `PANDRA_TEST_RELEASE` to
/// its `--output` path, so the rendered script runs unchanged without the network.
const FAKE_CURL: &str = r#"#!/bin/sh
set -eu
while [ "$1" != "--output" ]; do shift; done
cp "$PANDRA_TEST_RELEASE/$(basename "$3")" "$2"
"#;

/// The line before the skill's command in the installer's output.
const SKILL_INTRO: &str = "To teach Claude Code to use Pandra, install Pandra's skill, and run this again after each upgrade:";

/// The line that closes the installer's output, after the skill's command.
const SKILL_OTHERS: &str = "For Codex, Pi, or Antigravity CLI, use `--harness codex`, `--harness pi`, or `--harness antigravity`.";

fn dist(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../dist")
        .join(name)
}

/// Writes a release into `dir`: `pandra-<triple>.tar.gz` for each target, holding a few bytes that
/// are not an archive, and `sha256.sum` with one made-up digest per archive (64 times `1`, `2`, `3`,
/// and `4`, in the order of TRIPLES), so every archive mismatches its line and no hashing is needed.
fn fake_release(dir: &Path) {
    fs::create_dir_all(dir).expect("create the release directory");
    let mut sums = String::new();
    for (triple, digit) in TRIPLES.into_iter().zip(['1', '2', '3', '4']) {
        let archive = format!("pandra-{triple}.tar.gz");
        fs::write(dir.join(&archive), b"not an archive").expect("write an archive");
        writeln!(sums, "{}  {archive}", String::from(digit).repeat(64)).expect("write to a string");
    }
    fs::write(dir.join("sha256.sum"), sums).expect("write sha256.sum");
}

/// Writes a release into `dir` whose archives each hold a `pandra` that runs the binary under
/// test, with a matching `sha256.sum`.
fn working_release(dir: &Path) {
    fs::create_dir_all(dir).expect("create the release directory");
    let binary = format!(
        "#!/bin/sh\nexec '{}' \"$@\"\n",
        env!("CARGO_BIN_EXE_pandra")
    );
    let mut sums = String::new();
    for triple in TRIPLES {
        let archive = format!("pandra-{triple}.tar.gz");
        let path = format!("pandra-{triple}/pandra");
        let bytes = tar_gz(&[TarEntry::File {
            path: &path,
            mode: 0o755,
            bytes: binary.as_bytes(),
        }]);
        fs::write(dir.join(&archive), &bytes).expect("write an archive");
        writeln!(sums, "{}  {archive}", Digest::sha256(&bytes).hex()).expect("write to a string");
    }
    fs::write(dir.join("sha256.sum"), sums).expect("write sha256.sum");
}

/// Renders the install script for `release` into `root/out/install.sh` and writes the fake
/// `curl` into `root/fake-bin`; returns the script's path and that directory.
fn installer(root: &Path, release: &Path) -> (PathBuf, PathBuf) {
    fs::create_dir(root.join("out")).expect("create the output directory");
    let script = root.join("out/install.sh");
    let render = Command::new("sh")
        .arg(dist("render.sh"))
        .args(["9.9.9".as_ref(), release.join("sha256.sum").as_os_str()])
        .arg(dist("install.sh.in"))
        .arg(&script)
        .output()
        .expect("run render.sh");
    assert!(
        render.status.success(),
        "render.sh: {}",
        String::from_utf8_lossy(&render.stderr)
    );
    let fake_bin = root.join("fake-bin");
    fs::create_dir(&fake_bin).expect("create the fake bin directory");
    fs::write(fake_bin.join("curl"), FAKE_CURL).expect("write the fake curl");
    fs::set_permissions(fake_bin.join("curl"), fs::Permissions::from_mode(0o755))
        .expect("make the fake curl executable");
    (script, fake_bin)
}

/// The `PATH` the test runs with, which the installer's own tools come from.
fn inherited_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

#[test]
fn install_script_refuses_a_bad_checksum() {
    let temp = TempDir::new();
    let root = temp.path();
    let release = root.join("release");
    fake_release(&release);
    let (script, fake_bin) = installer(root, &release);

    #[expect(
        clippy::disallowed_methods,
        reason = "the installer runs with no Pandra directories, as a user's shell starts it"
    )]
    let install = Command::new("sh")
        .arg(&script)
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", fake_bin.display(), inherited_path()),
        )
        .env("PANDRA_TEST_RELEASE", &release)
        .env("HOME", root.join("home"))
        .env("PANDRA_INSTALL_DIR", root.join("bin"))
        .output()
        .expect("run install.sh");

    let stderr = String::from_utf8_lossy(&install.stderr);
    assert_eq!(install.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("checksum mismatch"), "{stderr}");
    assert!(!root.join("bin").exists(), "the install directory exists");
}

/// One way the installer runs: its `PATH`, its install directory, the command it must print, and
/// how many times it runs.
struct InstallRow {
    name: &'static str,
    path: String,
    install_dir: PathBuf,
    command: String,
    /// How many times the script runs: a second run installs over the first, as an upgrade does.
    runs: usize,
}

/// Runs the installer of `script` for `row` in `root`, with `CDPATH` naming `root/decoy`, and
/// checks that it succeeds and ends with the lines that print `row.command`.
fn install_and_check(script: &Path, release: &Path, root: &Path, row: &InstallRow) {
    #[expect(
        clippy::disallowed_methods,
        reason = "the installer runs with no Pandra directories, as a user's shell starts it"
    )]
    let install = Command::new("sh")
        .arg(script)
        .current_dir(root)
        .env_clear()
        .env("PATH", &row.path)
        .env("PANDRA_TEST_RELEASE", release)
        .env("HOME", root.join("home"))
        .env("PANDRA_INSTALL_DIR", &row.install_dir)
        .env("CDPATH", root.join("decoy"))
        .output()
        .expect("run install.sh");
    let stderr = String::from_utf8_lossy(&install.stderr);
    assert_eq!(install.status.code(), Some(0), "{}: {stderr}", row.name);
    let lines: Vec<&str> = stderr.lines().collect();
    let last = &lines[lines.len().saturating_sub(4)..];
    assert_eq!(
        last,
        ["", SKILL_INTRO, &row.command, SKILL_OTHERS],
        "{}: {stderr}",
        row.name
    );
}

/// The row whose install directory is on `PATH`: the script prints a bare `pandra`.
fn on_path(root: &Path, fake_bin: &Path) -> InstallRow {
    InstallRow {
        name: "on PATH, run twice",
        path: format!(
            "{}:{}:{}",
            root.join("bin").display(),
            fake_bin.display(),
            inherited_path()
        ),
        install_dir: root.join("bin"),
        command: "  pandra skill --harness claude-code".to_owned(),
        runs: 2,
    }
}

/// The row whose install directory is relative, holds a space, and is not on `PATH`: the script
/// prints the binary's absolute path, quoted.
fn relative_off_path(root: &Path, fake_bin: &Path) -> InstallRow {
    InstallRow {
        name: "not on PATH, relative",
        path: format!("{}:{}", fake_bin.display(), inherited_path()),
        install_dir: PathBuf::from("my bin"),
        command: format!(
            "  '{}/my bin/pandra' skill --harness claude-code",
            root.display()
        ),
        runs: 1,
    }
}

/// The row whose install directory goes through a link and then `..`, and is not on `PATH`: the
/// script prints the directory the binary went to, `real/bin`, where the kernel resolves the path,
/// and not `bin`, which removing `link/..` from the text gives.
fn linked_off_path(root: &Path, fake_bin: &Path) -> InstallRow {
    fs::create_dir_all(root.join("real/target")).expect("create the link's target");
    symlink("real/target", root.join("link")).expect("link the target");
    InstallRow {
        name: "not on PATH, through a link and ..",
        path: format!("{}:{}", fake_bin.display(), inherited_path()),
        install_dir: PathBuf::from("link/../bin"),
        command: format!(
            "  '{}/real/bin/pandra' skill --harness claude-code",
            root.display()
        ),
        runs: 1,
    }
}

/// After every installation, an upgrade included, the script prints the command that installs
/// Pandra's skill, and the command runs as printed from another directory, also when the install
/// directory is relative, holds a space, goes through a link, and is not on `PATH`.
#[test]
fn install_script_prints_the_skill_command() {
    let rows: [fn(&Path, &Path) -> InstallRow; 3] = [on_path, relative_off_path, linked_off_path];
    for make_row in rows {
        let temp = TempDir::new();
        // The printed path has its links resolved.
        let root = &fs::canonicalize(temp.path()).expect("canonicalize the temporary directory");
        let release = root.join("release");
        working_release(&release);
        let (script, fake_bin) = installer(root, &release);
        let row = make_row(root, &fake_bin);
        // A `cd` that searches CDPATH would enter the decoy and print its path.
        fs::create_dir_all(root.join("decoy/my bin")).expect("create the decoy");
        for _ in 0..row.runs {
            install_and_check(&script, &release, root, &row);
        }

        let elsewhere = root.join("elsewhere");
        fs::create_dir(&elsewhere).expect("create another directory");
        #[expect(
            clippy::disallowed_methods,
            reason = "the user pastes the command into their own shell"
        )]
        let skill = Command::new("sh")
            .args(["-c", row.command.trim()])
            .current_dir(&elsewhere)
            .env_clear()
            .env("PATH", &row.path)
            .env("HOME", root.join("home"))
            .output()
            .expect("run the printed command");
        assert_eq!(
            skill.status.code(),
            Some(0),
            "{}: {}",
            row.name,
            String::from_utf8_lossy(&skill.stderr)
        );
        assert_eq!(
            fs::read_to_string(root.join("home/.claude/skills/pandra/SKILL.md")).expect("SKILL.md"),
            fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/pandra/SKILL.md")
            )
            .expect("the repository's SKILL.md"),
            "{}",
            row.name
        );
    }
}
