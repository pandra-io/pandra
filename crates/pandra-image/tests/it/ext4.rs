//! Root disks read back with e2fsprogs, which these tests need on `PATH`.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;

use pandra_fs::CancelToken;
use pandra_image::{
    Compression, DISK_BYTES, ImageError, ImageLimit, ImageLimits, Layer, write_root_disk,
};
use pandra_package::Digest;
use pandra_test_support::{
    LayerEntry, LayerKind, TempDir, fifo_layer, gzip, layer_file, tar_layer,
};

/// A POSIX ACL as Linux's attributes carry it: the owner rw-, user 1000 r--, the owning group r--,
/// the mask r--, and others ---.
const ACL: &[u8] = &[
    2, 0, 0, 0, // version 2
    1, 0, 6, 0, 255, 255, 255, 255, // the owner
    2, 0, 4, 0, 232, 3, 0, 0, // user 1000
    4, 0, 4, 0, 255, 255, 255, 255, // the owning group
    16, 0, 4, 0, 255, 255, 255, 255, // the mask
    32, 0, 0, 0, 255, 255, 255, 255, // others
];

/// 256 MiB, the size of every disk here but the full one.
const SMALL: u64 = 256 << 20;

/// Layers written to files beside where the disk goes.
struct Image {
    dir: TempDir,
    layers: Vec<(PathBuf, Digest)>,
}

impl Image {
    fn new(archives: &[Vec<u8>]) -> Image {
        let dir = TempDir::new();
        let layers = archives
            .iter()
            .enumerate()
            .map(|(index, archive)| {
                let path = layer_file(dir.path(), &format!("layer{index}"), &gzip(archive));
                (path, Digest::sha256(archive))
            })
            .collect();
        Image { dir, layers }
    }

    fn layers(&self) -> Vec<Layer<'_>> {
        self.layers
            .iter()
            .map(|(path, diff_id)| Layer {
                path,
                compression: Compression::Gzip,
                diff_id: *diff_id,
            })
            .collect()
    }

    fn disk(&self) -> PathBuf {
        self.dir.path().join("disk.img")
    }

    fn write(&self, size: u64) -> PathBuf {
        let disk = self.disk();
        write_root_disk(
            &self.layers(),
            &disk,
            size,
            &ImageLimits::default(),
            &CancelToken::new(),
        )
        .expect("the disk");
        disk
    }
}

/// Runs an e2fsprogs tool and returns its exit code and standard output.
fn tool(program: &str, args: &[&str], image: &Path) -> (i32, String) {
    let output = Command::new(program)
        .args(args)
        .arg(image)
        .output()
        .unwrap_or_else(|error| panic!("{program} cannot be started: {error}"));
    let code = output.status.code().unwrap_or(-1);
    (code, String::from_utf8_lossy(&output.stdout).into_owned())
}

fn debugfs(request: &str, image: &Path) -> String {
    tool("debugfs", &["-R", request], image).1
}

fn os_release() -> Vec<u8> {
    tar_layer(&[
        LayerEntry::dir("etc/"),
        LayerEntry::file("etc/os-release", b"ID=test"),
    ])
}

#[test]
fn valid_with_a_journal() {
    let image = Image::new(&[os_release()]);
    let disk = image.write(SMALL);
    assert_eq!(
        tool("e2fsck", &["-fn"], &disk).0,
        0,
        "e2fsck accepts the disk"
    );
    let (_, header) = tool("dumpe2fs", &["-h"], &disk);
    assert!(header.contains("has_journal"), "{header}");
    assert_eq!(debugfs("cat /etc/os-release", &disk), "ID=test");
}

#[test]
fn an_empty_lost_and_found_gives_way() {
    let image = Image::new(&[tar_layer(&[LayerEntry {
        mode: 0o700,
        ..LayerEntry::dir("lost+found/")
    }])]);
    let disk = image.write(SMALL);
    assert_eq!(
        tool("e2fsck", &["-fn"], &disk).0,
        0,
        "e2fsck accepts the disk"
    );
    assert!(debugfs("stat /lost+found", &disk).contains("Type: directory"));
}

#[test]
fn any_other_lost_and_found_is_refused() {
    let lost = || LayerEntry {
        mode: 0o700,
        ..LayerEntry::dir("lost+found/")
    };
    let rows: [(&str, Vec<LayerEntry<'_>>); 5] = [
        (
            "a file in it",
            vec![lost(), LayerEntry::file("lost+found/x", b"x")],
        ),
        (
            "another mode",
            vec![LayerEntry {
                mode: 0o750,
                ..lost()
            }],
        ),
        ("another user", vec![LayerEntry { uid: 123, ..lost() }]),
        ("another group", vec![LayerEntry { gid: 456, ..lost() }]),
        (
            "an attribute",
            vec![LayerEntry {
                xattrs: &[("user.note", b"preserve")],
                ..lost()
            }],
        ),
    ];
    for (name, entries) in rows {
        let image = Image::new(&[tar_layer(&entries)]);
        let disk = image.disk();
        let result = write_root_disk(
            &image.layers(),
            &disk,
            SMALL,
            &ImageLimits::default(),
            &CancelToken::new(),
        );
        assert!(
            matches!(
                &result,
                Err(ImageError::EntryInvalid {
                    reason: "a lost+found other than an empty directory 0700 owned by root",
                    ..
                })
            ),
            "{name}: {result:?}"
        );
        assert!(!disk.exists(), "{name}: no disk is written");
    }
}

#[test]
fn fixed_directories() {
    let image = Image::new(&[os_release()]);
    let disk = image.write(SMALL);
    let rows = [
        ("/home/agent", "0755", "1000", "1000"),
        ("/run", "0755", "0", "0"),
        ("/tmp", "01777", "0", "0"),
        ("/proc", "0555", "0", "0"),
        ("/sys", "0555", "0", "0"),
        ("/dev", "0755", "0", "0"),
    ];
    for (path, mode, uid, gid) in rows {
        let stat = debugfs(&format!("stat {path}"), &disk);
        assert!(stat.contains("Type: directory"), "{path}: {stat}");
        assert!(stat.contains(&format!("Mode:  {mode}")), "{path}: {stat}");
        assert!(
            stat.contains(&format!("User: {uid:>5}   Group: {gid:>5}")),
            "{path}: {stat}"
        );
    }
}

#[test]
fn application_read_back() {
    let capability: &[u8] = &[1, 0, 0, 2, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let archive = tar_layer(&[
        LayerEntry {
            mode: 0o750,
            xattrs: &[("user.pandra.test", b"v")],
            ..LayerEntry::dir("./")
        },
        LayerEntry::file("hard/a", b"x"),
        LayerEntry::of(b"hard/b", LayerKind::HardLink(b"hard/a"), 0o644),
        LayerEntry::of(b"dev/null", LayerKind::Char { major: 1, minor: 3 }, 0o666),
        LayerEntry::of(b"dev/sda", LayerKind::Block { major: 8, minor: 0 }, 0o660),
        LayerEntry::of(b"dev/p", LayerKind::Fifo, 0o600),
        LayerEntry {
            mode: 0o4755,
            uid: 1000,
            gid: 50,
            ..LayerEntry::file("owned/f", b"")
        },
        LayerEntry {
            xattrs: &[("security.capability", capability)],
            ..LayerEntry::file("cap/f", b"")
        },
        LayerEntry::of(b"link/l", LayerKind::Symlink("../etc/passwd"), 0o777),
        LayerEntry {
            xattrs: &[("system.posix_acl_access", ACL)],
            ..LayerEntry::file("acl/f", b"")
        },
        LayerEntry::file("order/a", b"1"),
        LayerEntry::file("order/c", b"2"),
        LayerEntry::of(b"order/b", LayerKind::HardLink(b"order/a"), 0o644),
    ]);
    let whiteout = tar_layer(&[LayerEntry::file("order/.wh.a", b"")]);
    let image = Image::new(&[archive, whiteout]);
    let disk = image.write(SMALL);
    assert_eq!(
        tool("e2fsck", &["-fn"], &disk).0,
        0,
        "e2fsck accepts the disk"
    );

    let inode = |path: &str| {
        let stat = debugfs(&format!("stat {path}"), &disk);
        let rest = stat.split("Inode: ").nth(1).expect("an inode line");
        rest.split_whitespace().next().expect("a number").to_owned()
    };
    assert_eq!(
        inode("/hard/a"),
        inode("/hard/b"),
        "a hard link shares the inode"
    );
    assert!(debugfs("stat /hard/a", &disk).contains("Links: 2"));
    let null = debugfs("stat /dev/null", &disk);
    assert!(null.contains("Type: character special"), "{null}");
    assert!(null.contains("Device major/minor number: 01:03"), "{null}");
    let sda = debugfs("stat /dev/sda", &disk);
    assert!(sda.contains("Type: block special"), "{sda}");
    assert!(sda.contains("Device major/minor number: 08:00"), "{sda}");
    assert!(debugfs("stat /dev/p", &disk).contains("Type: FIFO"));
    let owned = debugfs("stat /owned/f", &disk);
    assert!(owned.contains("Mode:  04755"), "{owned}");
    assert!(owned.contains("User:  1000   Group:    50"), "{owned}");
    assert!(
        debugfs("ea_get /cap/f security.capability", &disk)
            .contains("01 00 00 02 20 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00"),
    );
    let link = debugfs("stat /link/l", &disk);
    assert!(link.contains("Type: symlink"), "{link}");
    assert!(link.contains("Fast link dest: \"../etc/passwd\""), "{link}");
    // ext4's own ACL format, as the disk holds it: version 1, no ID for the short entries.
    assert!(
        debugfs("ea_get -r -x /acl/f system.posix_acl_access", &disk).contains(
            "(28) = 01 00 00 00 01 00 06 00 02 00 04 00 e8 03 00 00 04 00 04 00 10 00 04 00 20 00 00 00"
        ),
        "the ACL is converted"
    );
    assert_eq!(debugfs("cat /order/b", &disk), "1");
    assert_eq!(debugfs("cat /order/c", &disk), "2");
    assert!(debugfs("ea_get / user.pandra.test", &disk).contains("user.pandra.test (1) = \"v\""));
    assert!(debugfs("stat /", &disk).contains("Mode:  0750"));
}

/// Whether an error is the one a row expects.
type ErrorMatch = fn(&ImageError) -> bool;

#[test]
fn failure_leaves_no_file() {
    let mut wrong = Image::new(&[os_release()]);
    wrong.layers[0].1 = Digest::sha256(b"another archive");
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let right = Image::new(&[os_release()]);
    let device = Image::new(&[tar_layer(&[LayerEntry::of(
        b"dev/big",
        LayerKind::Char {
            major: 5000,
            minor: 0,
        },
        0o600,
    )])]);
    let rows: [(&str, &Image, CancelToken, ErrorMatch); 3] = [
        ("a wrong diff_id", &wrong, CancelToken::new(), |e| {
            matches!(e, ImageError::DiffIdMismatch { .. })
        }),
        ("a cancelled token", &right, cancelled, |e| {
            matches!(e, ImageError::Cancelled)
        }),
        (
            "a device number ext4 does not hold",
            &device,
            CancelToken::new(),
            |e| matches!(e, ImageError::Writer(_)),
        ),
    ];
    for (name, image, cancel, matches) in rows {
        // Each fails before the disk is created.
        let disk = image.disk();
        let result = write_root_disk(
            &image.layers(),
            &disk,
            SMALL,
            &ImageLimits::default(),
            &cancel,
        );
        match result {
            Err(error) => assert!(matches(&error), "{name}: {error:?}"),
            Ok(()) => panic!("{name}: written"),
        }
        assert!(!disk.exists(), "{name}: no file is left");
    }
}

#[test]
fn cancelled_after_the_disk_is_created() {
    let dir = TempDir::new();
    let archive = os_release();
    let layer = dir.path().join("layer");
    let disk = dir.path().join("disk.img");
    let cancel = CancelToken::new();
    let server = fifo_layer(&layer, gzip(&archive), disk.clone(), {
        let cancel = cancel.clone();
        move || cancel.cancel()
    });
    let layers = [Layer {
        path: &layer,
        compression: Compression::Gzip,
        diff_id: Digest::sha256(&archive),
    }];
    let result = write_root_disk(&layers, &disk, SMALL, &ImageLimits::default(), &cancel);
    server.finish();
    assert!(matches!(result, Err(ImageError::Cancelled)), "{result:?}");
    assert!(!disk.exists(), "no file is left");
}

#[test]
fn writer_bytes_bound_the_disk() {
    // etc and the seven directories every disk has, 7,424 bytes each and 100 of directory
    // entries; os-release, 1,300; the root's attribute, a block, 384, and twice 6 + 1 bytes; the
    // link, 1,280 and 12 of directory entry, its 4,095-byte target and a block, and its attribute
    // of 4,040 bytes, the most an entry holds, with a block, 384, and twice 6 + 4,040.
    let root = 6_144 + 384 + 2 * (6 + 1);
    let link = 1_280 + 12 + 4_095 + 6_144 + 6_144 + 384 + 2 * (6 + 4_040);
    let at_the_bound = 8 * 7_424 + 100 + 1_300 + root + link;
    let target = "t".repeat(4_095);
    let value = vec![b'v'; 4_040];
    let rows: [(&str, u64, bool); 2] = [
        ("at writer_bytes", at_the_bound, true),
        ("one past writer_bytes", at_the_bound - 1, false),
    ];
    for (name, writer_bytes, written) in rows {
        let image = Image::new(&[
            os_release(),
            tar_layer(&[
                LayerEntry {
                    xattrs: &[("user.r", b"v")],
                    ..LayerEntry::dir("./")
                },
                LayerEntry {
                    xattrs: &[("user.a", &value)],
                    ..LayerEntry::of(b"l", LayerKind::Symlink(&target), 0o777)
                },
            ]),
        ]);
        let disk = image.disk();
        let limits = ImageLimits {
            writer_bytes,
            ..ImageLimits::default()
        };
        let result = write_root_disk(&image.layers(), &disk, SMALL, &limits, &CancelToken::new());
        if written {
            assert!(result.is_ok(), "{name}: {result:?}");
        } else {
            assert!(
                matches!(
                    result,
                    Err(ImageError::LimitExceeded {
                        limit: ImageLimit::WriterBytes
                    })
                ),
                "{name}: {result:?}"
            );
        }
        assert_eq!(disk.exists(), written, "{name}");
    }
}

#[test]
fn root_disk_size() {
    let image = Image::new(&[os_release()]);
    let disk = image.write(DISK_BYTES);
    let (_, header) = tool("dumpe2fs", &["-h"], &disk);
    let field = |name: &str| -> u64 {
        header
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or_else(|| panic!("{name} in {header}"))
    };
    assert_eq!(field("Block count:") * field("Block size:"), 68_719_476_736);
}
