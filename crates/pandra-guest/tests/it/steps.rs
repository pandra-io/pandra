//! The boot steps that prepare the root disk, run over a temporary directory as the root.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pandra_guest::boot::{BootConfig, BootStep, GuestFile, GuestSsh, GuestUser, sshd_config};
use pandra_guest::steps::{BootError, StepError, prepare_root, write_trust_bundle};
use pandra_test_support::TempDir;

const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\nagent:x:1000:1000::/home/agent:/bin/bash\n";
const GROUP: &str = "root:x:0:\ndialout:x:20:\nagent:x:1000:\n";
const SHADOW: &str = "root:*:20000:0:99999:7:::\nagent:!:20000:0:99999:7:::\n";

/// A root with the image's account files, and `passwd` in place of the fixture's.
fn root(dir: &TempDir, passwd: &str) -> PathBuf {
    let root = dir.path().join("root");
    fs::create_dir_all(root.join("etc")).expect("etc");
    fs::write(root.join("etc/passwd"), passwd).expect("passwd");
    fs::write(root.join("etc/group"), GROUP).expect("group");
    fs::write(root.join("etc/shadow"), SHADOW).expect("shadow");
    root
}

/// IDs every user may give its own files: the process's own, or any as root, whose own user ID
/// the guest refuses.
fn own_ids(dir: &TempDir) -> (u32, u32) {
    let metadata = fs::metadata(dir.path()).expect("the test's directory");
    if metadata.uid() == 0 {
        (1001, 1001)
    } else {
        (metadata.uid(), metadata.gid())
    }
}

/// Whether the test may give files any IDs.
fn is_root(dir: &TempDir) -> bool {
    fs::metadata(dir.path())
        .expect("the test's directory")
        .uid()
        == 0
}

/// A passwd whose `agent` has `ids`, so the user step changes nothing.
fn passwd_with((uid, gid): (u32, u32)) -> String {
    format!("root:x:0:0:root:/root:/bin/bash\nagent:x:{uid}:{gid}::/home/agent:/bin/bash\n")
}

fn config((uid, gid): (u32, u32)) -> BootConfig {
    BootConfig {
        hostname: "guest".to_owned(),
        time: SystemTime::UNIX_EPOCH,
        network: None,
        user: GuestUser {
            name: "agent".to_owned(),
            uid,
            gid,
            home: PathBuf::from("/home/agent"),
        },
        mounts: vec![],
        files: vec![],
        ssh: GuestSsh {
            host_key: "-----BEGIN OPENSSH PRIVATE KEY-----\nHOST\n".to_owned(),
            user_key: "ssh-ed25519 USER pandra".to_owned(),
            stop_key: "ssh-ed25519 STOP pandra".to_owned(),
        },
        ca_certificate: None,
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o7777
}

fn owner(path: &Path) -> (u32, u32) {
    let metadata = fs::symlink_metadata(path).expect("metadata");
    (metadata.uid(), metadata.gid())
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

/// The step a failure names and what failed, as a label with each path written from `ROOT`.
fn failure(error: &BootError, root: &Path) -> (BootStep, String) {
    let from_root = |path: &Path| {
        Path::new("ROOT")
            .join(path.strip_prefix(root).expect("a path under the root"))
            .display()
            .to_string()
    };
    let what = match &error.source {
        StepError::Io {
            operation, path, ..
        } => format!("io: {operation} {}", from_root(path)),
        StepError::NoUser { path, name } => format!("no user {name} in {}", from_root(path)),
        StepError::Entry { path, line } => format!("entry {}:{line}", from_root(path)),
        StepError::Root => "root".to_owned(),
        StepError::System { operation, .. } => format!("system: {operation}"),
        StepError::BootFile(_) => "boot file".to_owned(),
        StepError::Network(_) => "network".to_owned(),
    };
    (error.step, what)
}

#[test]
fn the_user_gets_the_hosts_ids() {
    let dir = TempDir::new();
    if !is_root(&dir) {
        eprintln!("skipped: giving files other users' IDs needs root");
        return;
    }
    let group_without_agent = "root:x:0:\ndialout:x:20:\n";
    // Each row: the group file, the IDs, the files after, whether each was written, and the
    // home's mode and owner.
    let rows = [
        (
            "equal: nothing written",
            GROUP,
            (1000, 1000),
            PASSWD,
            GROUP,
            [false, false],
            None,
        ),
        (
            "different, no group of the GID",
            GROUP,
            (1001, 1001),
            "root:x:0:0:root:/root:/bin/bash\nagent:x:1001:1001::/home/agent:/bin/bash\n",
            "root:x:0:\ndialout:x:20:\nagent:x:1001:\n",
            [true, true],
            Some((0o755, (1001, 1001))),
        ),
        (
            "the GID held by another group",
            GROUP,
            (501, 20),
            "root:x:0:0:root:/root:/bin/bash\nagent:x:501:20::/home/agent:/bin/bash\n",
            GROUP,
            [true, false],
            Some((0o755, (501, 20))),
        ),
        (
            "no agent group line",
            group_without_agent,
            (1001, 1001),
            "root:x:0:0:root:/root:/bin/bash\nagent:x:1001:1001::/home/agent:/bin/bash\n",
            "root:x:0:\ndialout:x:20:\nagent:x:1001:\n",
            [true, true],
            Some((0o755, (1001, 1001))),
        ),
    ];
    for (name, group, ids, passwd_after, group_after, written, home) in rows {
        let dir = TempDir::new();
        let root = root(&dir, PASSWD);
        fs::write(root.join("etc/group"), group).expect("group");
        let inodes = |root: &Path| {
            ["etc/passwd", "etc/group"].map(|file| fs::metadata(root.join(file)).expect(file).ino())
        };
        let before = inodes(&root);

        prepare_root(&root, &config(ids)).unwrap_or_else(|error| panic!("{name}: {error:?}"));

        assert_eq!(
            read(&root.join("etc/passwd")),
            passwd_after,
            "{name}: passwd"
        );
        assert_eq!(read(&root.join("etc/group")), group_after, "{name}: group");
        let after = inodes(&root);
        assert_eq!(
            [0, 1].map(|index| after[index] != before[index]),
            written,
            "{name}: written"
        );
        let home_after = fs::symlink_metadata(root.join("home/agent"))
            .ok()
            .map(|metadata| {
                (
                    metadata.permissions().mode() & 0o7777,
                    (metadata.uid(), metadata.gid()),
                )
            });
        assert_eq!(home_after, home, "{name}: the home");
    }
}

#[test]
fn a_home_left_unfinished_is_finished_on_the_next_boot() {
    let dir = TempDir::new();
    let ids = own_ids(&dir);
    let passwd = "agent:x:4000:4000::/home/agent:/bin/bash\n";
    let root = root(&dir, passwd);
    fs::write(root.join("home"), "in the home's way").expect("a file where /home belongs");

    let error = prepare_root(&root, &config(ids)).expect_err("the home cannot be made");

    assert_eq!(error.step, BootStep::User);
    assert_eq!(
        read(&root.join("etc/passwd")),
        passwd,
        "the old IDs stay until the home is done"
    );
    fs::remove_file(root.join("home")).expect("clear the way");
    prepare_root(&root, &config(ids)).expect("the next boot");
    assert_eq!(owner(&root.join("home/agent")), ids, "the home");
}

#[test]
fn the_home_gets_the_ids_without_following_links() {
    let dir = TempDir::new();
    let ids = own_ids(&dir);
    let root = root(&dir, "agent:x:4000:4000::/home/agent:/bin/bash\n");
    let home = root.join("home/agent");
    fs::create_dir_all(home.join(".config")).expect("the home");
    fs::write(home.join(".config/settings"), "{}").expect("a file in the home");
    let outside = dir.path().join("outside");
    symlink(&outside, home.join("dangling")).expect("a dangling link");

    prepare_root(&root, &config(ids)).expect("prepare the root");

    for path in [
        &home,
        &home.join(".config"),
        &home.join(".config/settings"),
        &home.join("dangling"),
    ] {
        assert_eq!(owner(path), ids, "{}", path.display());
    }
    assert!(!outside.exists(), "the link's target was not made");
}

#[test]
fn a_locked_account_is_unlocked() {
    let rows = [
        (
            "!",
            Some("root:!:20000::::::\nagent:!:20000::::::\n# end\n"),
            Some("root:!:20000::::::\nagent:*:20000::::::\n# end\n"),
        ),
        (
            "!*",
            Some("root:!:20000::::::\nagent:!*:20000::::::\n# end\n"),
            Some("root:!:20000::::::\nagent:*:20000::::::\n# end\n"),
        ),
        (
            "*",
            Some("root:!:20000::::::\nagent:*:20000::::::\n# end\n"),
            Some("root:!:20000::::::\nagent:*:20000::::::\n# end\n"),
        ),
        (
            "a hash",
            Some("root:!:20000::::::\nagent:$y$j9T$abc:20000::::::\n"),
            Some("root:!:20000::::::\nagent:$y$j9T$abc:20000::::::\n"),
        ),
        (
            "no line of the user",
            Some("root:!:20000::::::\n"),
            Some("root:!:20000::::::\n"),
        ),
        ("no shadow file", None, None),
    ];
    for (name, before, after) in rows {
        let dir = TempDir::new();
        let ids = own_ids(&dir);
        let root = root(&dir, &passwd_with(ids));
        let shadow = root.join("etc/shadow");
        fs::remove_file(&shadow).expect("remove the fixture's shadow");
        if let Some(text) = before {
            fs::write(&shadow, text).expect("the shadow file");
            fs::set_permissions(&shadow, fs::Permissions::from_mode(0o640)).expect("its mode");
        }

        prepare_root(&root, &config(ids)).unwrap_or_else(|error| panic!("{name}: {error:?}"));

        let found = fs::read_to_string(&shadow)
            .ok()
            .map(|text| (text, mode(&shadow)));
        assert_eq!(found, after.map(|text| (text.to_owned(), 0o640)), "{name}");
    }
}

type Change = fn(&Path, &mut BootConfig);

#[test]
fn a_failure_names_its_step() {
    let rows: [(&str, Change, BootStep, &str); 6] = [
        (
            "uid 0",
            |_, config| config.user.uid = 0,
            BootStep::User,
            "root",
        ),
        (
            "no agent line",
            |root, _| {
                fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/bash\n")
                    .expect("passwd");
            },
            BootStep::User,
            "no user agent in ROOT/etc/passwd",
        ),
        (
            "a non-numeric ID",
            |root, _| {
                fs::write(
                    root.join("etc/passwd"),
                    "root:x:0:0::/root:/bin/sh\nagent:x:a:1000::/home/agent:/bin/sh\n",
                )
                .expect("passwd");
            },
            BootStep::User,
            "entry ROOT/etc/passwd:2",
        ),
        (
            "too few fields",
            |root, _| fs::write(root.join("etc/passwd"), "agent:x:1000\n").expect("passwd"),
            BootStep::User,
            "entry ROOT/etc/passwd:1",
        ),
        (
            "a non-numeric group ID of the user's group",
            |root, config| {
                config.user.gid = 1001;
                fs::write(root.join("etc/group"), "root:x:0:\nagent:x:b:\n").expect("group");
            },
            BootStep::User,
            "entry ROOT/etc/group:2",
        ),
        (
            "a file whose parent is a regular file",
            |root, config| {
                fs::write(root.join("etc/hostname"), "guest\n").expect("a regular file");
                config.files.push(GuestFile {
                    path: PathBuf::from("/etc/hostname/x"),
                    mode: 0o644,
                    contents: String::new(),
                });
            },
            BootStep::Files,
            "io: create the directory ROOT/etc/hostname",
        ),
    ];
    for (name, change, step, what) in rows {
        let dir = TempDir::new();
        let root = root(&dir, PASSWD);
        let mut config = config((1000, 1000));
        change(&root, &mut config);
        let error = prepare_root(&root, &config).expect_err(name);
        assert_eq!(failure(&error, &root), (step, what.to_owned()), "{name}");
    }
}

#[test]
fn the_files_are_written_with_their_modes() {
    let dir = TempDir::new();
    let ids = own_ids(&dir);
    let root = root(&dir, &passwd_with(ids));
    let mut config = config(ids);
    config.files = vec![
        GuestFile {
            path: PathBuf::from("/etc/resolv.conf"),
            mode: 0o666,
            contents: "first\n".to_owned(),
        },
        GuestFile {
            path: PathBuf::from("/etc/pandra/a/b.conf"),
            mode: 0o600,
            contents: "b\n".to_owned(),
        },
    ];
    prepare_root(&root, &config).expect("the first call");
    config.files[0].contents = "second\n".to_owned();
    prepare_root(&root, &config).expect("the second call");

    let resolv = root.join("etc/resolv.conf");
    let nested = root.join("etc/pandra/a/b.conf");
    assert_eq!(
        (read(&resolv), mode(&resolv)),
        ("second\n".to_owned(), 0o666),
        "replaced"
    );
    assert_eq!(
        (read(&nested), mode(&nested)),
        ("b\n".to_owned(), 0o600),
        "in a parent made"
    );
    assert_eq!(mode(&root.join("etc/pandra/a")), 0o755, "the parent's mode");
}

#[test]
fn the_server_is_prepared() {
    let dir = TempDir::new();
    let ids = own_ids(&dir);
    let root = root(&dir, &passwd_with(ids));

    prepare_root(&root, &config(ids)).expect("prepare the root");

    let ssh = root.join("run/pandra/ssh");
    let host_key = ssh.join("host_key");
    assert_eq!(
        (read(&host_key), mode(&host_key)),
        (
            "-----BEGIN OPENSSH PRIVATE KEY-----\nHOST\n".to_owned(),
            0o600
        ),
        "the host key"
    );
    let keys = ssh.join("authorized_keys");
    assert_eq!(
        read(&keys.join("agent")),
        "restrict,pty,port-forwarding ssh-ed25519 USER pandra\n"
    );
    assert_eq!(
        read(&keys.join("root")),
        "restrict,command=\"kill -TERM 1\" ssh-ed25519 STOP pandra\n"
    );
    assert_eq!(
        read(&root.join("run/pandra/sshd_config")),
        sshd_config("agent")
    );
    assert_eq!(mode(&root.join("run/sshd")), 0o755, "/run/sshd");
    for path in ["run/pandra/pids", "run/pandra/sockets"] {
        let path = root.join(path);
        assert_eq!(
            (mode(&path), owner(&path)),
            (0o700, ids),
            "{}",
            path.display()
        );
    }
}

const RUN_CA: &str = "-----BEGIN CERTIFICATE-----\nRUN\n-----END CERTIFICATE-----";

/// The bundle is the image's certificates followed by the run's, on a line of its own, and the
/// image's file stays as it was.
#[test]
fn the_trust_bundle_adds_the_run_certificate() {
    let rows = [
        (
            "a bundle ending in a newline",
            "-----BEGIN CERTIFICATE-----\nA\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nB\n-----END CERTIFICATE-----\n",
        ),
        (
            "a bundle without one",
            "-----BEGIN CERTIFICATE-----\nA\n-----END CERTIFICATE-----",
        ),
    ];
    for (name, image) in rows {
        let dir = TempDir::new();
        let root = dir.path();
        fs::create_dir_all(root.join("etc/ssl/certs")).expect("create the certificates' directory");
        let image_path = root.join("etc/ssl/certs/ca-certificates.crt");
        fs::write(&image_path, image).expect("write the image's bundle");

        write_trust_bundle(root, RUN_CA).expect("the bundle is written");

        let image_text = image.strip_suffix('\n').unwrap_or(image);
        let bundle = root.join("run/pandra/ca-bundle.crt");
        assert_eq!(read(&bundle), format!("{image_text}\n{RUN_CA}\n"), "{name}");
        assert_eq!(mode(&bundle), 0o644, "{name}");
        assert_eq!(read(&image_path), image, "{name}: the image's file");
    }
}

/// A root without the image's bundle fails the boot at the trust step, naming the file; the
/// step runs in `prepare_root` only when the boot file carries a certificate.
#[test]
fn a_root_without_the_image_bundle_fails_at_trust() {
    let dir = TempDir::new();
    let root = root(&dir, &passwd_with(own_ids(&dir)));
    let mut with_ca = config(own_ids(&dir));
    with_ca.ca_certificate = Some(RUN_CA.to_owned());

    let error = prepare_root(&root, &with_ca).expect_err("the bundle is missing");

    assert_eq!(
        failure(&error, &root),
        (
            BootStep::Trust,
            "io: read the image's certificates at ROOT/etc/ssl/certs/ca-certificates.crt"
                .to_owned()
        )
    );
    assert!(
        prepare_root(&root, &config(own_ids(&dir))).is_ok(),
        "no certificate, no trust step"
    );
}
