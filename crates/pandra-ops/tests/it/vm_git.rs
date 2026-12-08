//! Git's configuration in a VM run's boot file: the host's identity, and the workspace as a safe
//! directory, so an image's own `/etc/gitconfig` is replaced on every boot.

use std::fs;

use pandra_test_support::{TempDir, link_git};

use crate::common::vm::{find, harness_started, linux_harness, networked, vm_request, waiting};

/// The contents of the boot file's `/etc/gitconfig` of a run whose home's `.gitconfig` is
/// `gitconfig`, none for no file, read while the run lives, each with the line `[safe]` gives
/// the boot file's workspace share.
async fn boot_gitconfig(gitconfig: Option<&str>) -> Vec<(String, String)> {
    let guest = TempDir::new();
    let (f, _device) = networked(&guest, &waiting(), "").await;
    link_git(&f.bin());
    if let Some(text) = gitconfig {
        let home = f.temp.path().join("home");
        fs::create_dir_all(&home).expect("the home");
        fs::write(home.join(".gitconfig"), text).expect("write the configuration");
    }
    let read = async {
        harness_started(&f).await;
        let files: Vec<(String, String)> = find(f.temp.path(), "boot.json")
            .iter()
            .flat_map(|path| {
                let boot = pandra_guest::boot::read_boot_file(path).expect("the boot file");
                let workspace = boot
                    .mounts
                    .iter()
                    .find(|mount| mount.name == "workspace")
                    .expect("the workspace's share")
                    .path
                    .display()
                    .to_string();
                let safe = format!("[safe]\n\tdirectory = \"{workspace}\"\n");
                boot.files
                    .into_iter()
                    .filter(|file| file.path == std::path::Path::new("/etc/gitconfig"))
                    .map(move |file| (file.contents, safe.clone()))
            })
            .collect();
        fs::write(linux_harness(&f).join("go"), "").expect("go");
        files
    };

    let (outcome, files) = tokio::join!(f.run(vm_request()), read);

    f.assert_ok(&outcome);
    files
}

#[tokio::test]
async fn the_boot_file_carries_the_hosts_identity() {
    let files = boot_gitconfig(Some(
        "[user]\n\tname = Ann Example\n\temail = ann@example.test\n[alias]\n\tco = checkout\n",
    ))
    .await;

    let [(contents, safe)] = <[_; 1]>::try_from(files).expect("one file");
    assert_eq!(
        contents,
        format!("[user]\n\tname = \"Ann Example\"\n\temail = \"ann@example.test\"\n{safe}")
    );
}

#[tokio::test]
async fn without_an_identity_the_file_names_the_workspace_alone() {
    let files = boot_gitconfig(None).await;

    let [(contents, safe)] = <[_; 1]>::try_from(files).expect("one file");
    assert_eq!(contents, safe);
}
