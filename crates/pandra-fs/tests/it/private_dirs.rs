//! Private directories: the mode of every level a creation makes.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use pandra_fs::create_private_dirs;
use pandra_test_support::{CHILD_ENV, ChildTest, TempDir};
use rustix::fs::Mode;

/// Names the directory the helper creates its tree under.
const DIR: &str = "PANDRA_TEST_DIR";

/// The helper's role, in [`CHILD_ENV`].
const ROLE: &str = "create_under_a_wide_umask";

#[test]
fn private_dirs_are_0700_at_every_created_level() {
    let temp = TempDir::new();
    let mut child = ChildTest::spawn(
        "private_dirs::create_under_a_wide_umask",
        ROLE,
        &[(DIR, temp.path().as_os_str())],
    );
    child.wait_line("ok");
    assert!(child.wait().success(), "the helper failed");

    for level in ["a", "a/b", "a/b/c"] {
        let mode = fs::metadata(temp.path().join(level))
            .expect("the created level")
            .permissions()
            .mode();
        assert_eq!(format!("{:o}", mode & 0o777), "700", "the mode of {level}");
    }
}

/// Creates `a/b/c` under a umask that leaves a wider mode visible; a umask is process-wide, so
/// it runs in a child of its own.
#[test]
#[ignore = "runs only as a child of private_dirs_are_0700_at_every_created_level"]
fn create_under_a_wide_umask() {
    if std::env::var(CHILD_ENV).as_deref() != Ok(ROLE) {
        return;
    }
    rustix::process::umask(Mode::from_raw_mode(0o022));
    let dir = PathBuf::from(std::env::var_os(DIR).expect("the scratch directory"));
    create_private_dirs(&dir.join("a/b/c")).expect("create the directories");
    println!("ok");
}
