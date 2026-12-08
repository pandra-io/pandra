//! Unpacking a vendor's package: whole, with its modes, and nothing outside the destination.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_harness::managed::unpack_tar_gz;
use pandra_test_support::{TarEntry, TempDir, tar_gz};

#[test]
fn unpacks_a_package_whole() {
    let temp = TempDir::new();
    let archive = temp.path().join("package.tar.gz");
    fs::write(
        &archive,
        tar_gz(&[
            TarEntry::Dir {
                path: "bin",
                mode: 0o777,
            },
            TarEntry::File {
                path: "bin/tool",
                mode: 0o775,
                bytes: b"#!/bin/sh\n",
            },
            TarEntry::File {
                path: "lib/x",
                mode: 0o664,
                bytes: b"data",
            },
        ]),
    )
    .expect("write the archive");
    let into = temp.path().join("into");
    fs::create_dir(&into).expect("create the destination");

    unpack_tar_gz(&archive, &into).expect("a package unpacks");

    let mode = |path: &str| {
        fs::metadata(into.join(path))
            .expect("unpacked")
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(
        (mode("bin"), mode("bin/tool"), mode("lib/x")),
        (0o755, 0o755, 0o644)
    );
    assert_eq!(
        fs::read(into.join("lib/x")).expect("read lib/x"),
        b"data".to_vec()
    );
}

#[test]
fn chained_links_stay_inside() {
    let temp = TempDir::new();
    let archive = temp.path().join("package.tar.gz");
    fs::write(
        &archive,
        tar_gz(&[
            TarEntry::Symlink {
                path: "b",
                target: ".",
            },
            TarEntry::Symlink {
                path: "a",
                target: "b/../outside",
            },
            TarEntry::File {
                path: "a/file",
                mode: 0o644,
                bytes: b"escaped",
            },
        ]),
    )
    .expect("write the archive");
    let into = temp.path().join("stage/into");
    fs::create_dir_all(&into).expect("create the destination");
    fs::create_dir(temp.path().join("stage/outside")).expect("create the target outside");

    let refused = unpack_tar_gz(&archive, &into);

    assert!(refused.is_err(), "{refused:?}");
    assert!(
        !temp.path().join("stage/outside/file").exists(),
        "a file was written outside the destination"
    );
}

#[test]
fn modes_never_reach_through_a_link() {
    // A link named as the lossy spelling of the next entry's name, which is not UTF-8.
    let temp = TempDir::new();
    let archive = temp.path().join("package.tar.gz");
    fs::write(
        &archive,
        tar_gz(&[
            TarEntry::Symlink {
                path: "\u{fffd}",
                target: "../victim",
            },
            TarEntry::RawFile {
                path: b"\xff",
                mode: 0o755,
                bytes: b"",
            },
        ]),
    )
    .expect("write the archive");
    let into = temp.path().join("into");
    fs::create_dir(&into).expect("create the destination");
    let victim = temp.path().join("victim");
    fs::write(&victim, "outside").expect("write the file outside");
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).expect("set its mode");

    let _ = unpack_tar_gz(&archive, &into);

    let mode = fs::metadata(&victim)
        .expect("still there")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o600, "the file outside changed its mode");
}
