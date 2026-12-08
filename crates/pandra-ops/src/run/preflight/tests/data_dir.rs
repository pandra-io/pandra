//! What a refused run leaves in the data directory.

use super::*;

/// A run its preflight refuses leaves the data directory as it was: the sessions' directories
/// are made once the run begins.
#[tokio::test]
async fn a_refused_run_leaves_the_data_directory_as_it_was() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    load_package_requiring(&temp, &cx, &[]).await;
    let before = entries(cx.dirs().data_dir());

    let error = failure(&cx, &request("reviewer")).await;

    assert_eq!(codes(&error), [IssueCode::PackageNotApproved]);
    assert_eq!(entries(cx.dirs().data_dir()), before);
}

/// Every entry under `dir`, relative to it, sorted.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("read a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() && !path.is_symlink() {
                pending.push(path.clone());
            }
            found.push(path.strip_prefix(dir).expect("below").to_owned());
        }
    }
    found.sort();
    found
}
