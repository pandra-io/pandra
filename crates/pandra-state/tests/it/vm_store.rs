//! The VM backend's parts in the data directory: kernels, RAM disks, unpacked images and their
//! reference records, disks and their policies, each published by one rename.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvVars, LockDir};
use pandra_package::Digest;
use pandra_state::{
    DiskId, DiskPolicy, ImageFacts, StoreError, StoredPart, UnpackedImage, VmStore, VmStoreError,
};
use pandra_test_support::TempDir;

use crate::store_lock;

/// A data directory of a fresh home, which the returned `TempDir` removes.
fn dirs() -> (TempDir, Dirs) {
    let home = TempDir::new();
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    (home, dirs)
}

fn digest(text: &str) -> Digest {
    Digest::sha256(text.as_bytes())
}

/// The names in `dir`, sorted; none when it is missing.
fn names(dir: &Path) -> Vec<String> {
    let Ok(listing) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = listing
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

fn lock_dir(dirs: &Dirs) -> LockDir {
    LockDir::open(&dirs.data_dir().join("locks")).expect("lock directory")
}

fn publish_kernel(store: &VmStore, version: &str, digest: &Digest) -> PathBuf {
    let staged = store.stage_kernel(version, digest).expect("stage");
    fs::write(staged.dir().join("Image"), b"kernel").expect("write");
    staged.publish().expect("publish")
}

fn publish_guest(store: &VmStore, key: &Digest) -> PathBuf {
    let staged = store.stage_guest(key).expect("stage");
    fs::write(staged.dir().join("initrd"), b"initrd").expect("write");
    staged.publish().expect("publish")
}

fn publish_image(store: &VmStore, manifest: &Digest, disk: &[u8]) -> UnpackedImage {
    let staged = store.stage_image(manifest).expect("stage");
    fs::write(staged.dir().join("disk.img"), disk).expect("write");
    let facts = ImageFacts {
        env: vec![("PATH".to_owned(), "/usr/bin".to_owned())],
    };
    store.write_image_facts(&staged, &facts).expect("facts");
    staged.publish().expect("publish");
    store
        .image(manifest)
        .expect("lookup")
        .expect("published image")
}

#[test]
fn kernel_publish_and_lookup() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let (s, t) = (digest("s"), digest("t"));
    publish_kernel(&store, "6.18.60", &s);
    let expected = dirs
        .data_dir()
        .join("vm/kernel")
        .join(format!("6.18.60-{}", &s.hex()[..12]))
        .join("Image");
    assert_eq!(store.kernel("6.18.60", &s).expect("lookup"), Some(expected));
    assert_eq!(store.kernel("6.18.61", &s).expect("lookup"), None);
    assert_eq!(store.kernel("6.18.60", &t).expect("lookup"), None);
}

#[test]
fn initrd_by_guest() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let (s, t) = (digest("s"), digest("t"));
    publish_guest(&store, &s);
    let expected = dirs
        .data_dir()
        .join("vm/guest")
        .join(s.hex())
        .join("initrd");
    assert_eq!(store.initrd(&s).expect("lookup"), Some(expected));
    assert_eq!(store.initrd(&t).expect("lookup"), None);
}

#[test]
fn image_by_manifest_and_writer() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let manifest = digest("m");
    publish_image(&store, &manifest, b"disk");
    let image = store.image(&manifest).expect("lookup").expect("image");
    assert_eq!(
        image.facts.env,
        [("PATH".to_owned(), "/usr/bin".to_owned())]
    );
    assert_eq!(
        image.disk(),
        dirs.data_dir()
            .join("vm/images")
            .join(format!("{}-w1", manifest.hex()))
            .join("disk.img")
    );
    assert_eq!(
        VmStore::new(&dirs, 2).image(&manifest).expect("lookup"),
        None
    );
}

#[test]
fn image_for_reference() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let manifest = digest("m");
    let image = publish_image(&store, &manifest, b"disk");
    store
        .record_reference("ghcr.io/acme/dev:3", &manifest)
        .expect("record");
    assert_eq!(
        store.image_for("ghcr.io/acme/dev:3").expect("lookup"),
        Some(image)
    );
    assert_eq!(store.image_for("ghcr.io/acme/dev:4").expect("lookup"), None);
    let locks = lock_dir(&dirs);
    let pending = store
        .take(
            &store_lock(&locks),
            &StoredPart::Image {
                manifest,
                writer: 1,
            },
        )
        .expect("take")
        .expect("taken");
    pending.finish().expect("finish");
    assert_eq!(store.image_for("ghcr.io/acme/dev:3").expect("lookup"), None);
}

#[test]
fn reference_record_unreadable() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let manifest = digest("m");
    publish_image(&store, &manifest, b"disk");
    store
        .record_reference("ghcr.io/acme/dev:3", &manifest)
        .expect("record");
    let (record, _) = store
        .references()
        .expect("references")
        .pop()
        .expect("a record");
    fs::write(&record, "not JSON").expect("overwrite");
    let error = store
        .image_for("ghcr.io/acme/dev:3")
        .expect_err("unreadable");
    assert!(
        matches!(
            error,
            VmStoreError::Record(StoreError::InvalidRecord { .. })
        ),
        "{error:?}"
    );
}

#[test]
fn image_facts_unreadable() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let manifest = digest("m");
    let image = publish_image(&store, &manifest, b"disk");
    fs::write(image.dir.join("image.json"), "not JSON").expect("break the facts");
    let error = store.image(&manifest).expect_err("unreadable");
    assert!(
        matches!(
            error,
            VmStoreError::Record(StoreError::InvalidRecord { .. })
        ),
        "{error:?}"
    );
}

#[test]
fn staged_and_dropped() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let s = digest("s");
    let staged = store.stage_kernel("6.18.60", &s).expect("stage");
    fs::write(staged.dir().join("Image"), b"kernel").expect("write");
    drop(staged);
    assert_eq!(store.kernel("6.18.60", &s).expect("lookup"), None);
    assert_eq!(names(&dirs.data_dir().join("tmp")), Vec::<String>::new());
}

#[test]
fn staged_and_died() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let s = digest("s");
    let staged = store.stage_kernel("6.18.60", &s).expect("stage");
    fs::write(staged.dir().join("Image"), b"kernel").expect("write");
    std::mem::forget(staged);
    assert_eq!(store.kernel("6.18.60", &s).expect("lookup"), None);
    assert_eq!(
        names(&dirs.data_dir().join("vm/kernel")),
        Vec::<String>::new()
    );
    let left = names(&dirs.data_dir().join("tmp"));
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].starts_with("vm-kernel-"), "{left:?}");
}

#[test]
fn publish_twice() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let s = digest("s");
    let first = store.stage_kernel("6.18.60", &s).expect("stage");
    let second = store.stage_kernel("6.18.60", &s).expect("stage");
    fs::write(first.dir().join("Image"), b"first").expect("write");
    fs::write(second.dir().join("Image"), b"second").expect("write");
    let first = first.publish().expect("first");
    let second = second.publish().expect("second");
    assert_eq!(first, second);
    // The complete part published first stays.
    assert_eq!(fs::read(first.join("Image")).expect("read"), b"first");
    assert_eq!(names(&dirs.data_dir().join("vm/kernel")).len(), 1);
    assert_eq!(names(&dirs.data_dir().join("tmp")), Vec::<String>::new());
}

#[test]
fn disk_create_take_and_remove() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let bytes: Vec<u8> = (0..=u8::MAX).cycle().take(1 << 20).collect();
    let image = publish_image(&store, &digest("m"), &bytes);

    let id = store.create_disk(&image).expect("create");
    let disk = store.disk(&id).expect("lookup").expect("disk");
    assert_eq!(
        disk,
        dirs.data_dir()
            .join("vm/disks")
            .join(id.as_str())
            .join("disk.img")
    );
    assert_eq!(fs::read(&disk).expect("read"), bytes);

    let locks = lock_dir(&dirs);
    let pending = store
        .take(&store_lock(&locks), &StoredPart::Disk(id.clone()))
        .expect("take")
        .expect("taken");
    assert_eq!(store.disk(&id).expect("lookup"), None);
    let waiting = pending.dir().to_path_buf();
    assert_eq!(
        waiting.parent(),
        Some(dirs.data_dir().join("tmp").as_path())
    );
    let name = waiting
        .file_name()
        .and_then(|name| name.to_str())
        .expect("name");
    assert!(name.starts_with("vm-disk-remove-"), "{name}");
    pending.finish().expect("finish");
    assert!(!waiting.exists());

    let second = store.create_disk(&image).expect("create");
    assert_ne!(second, id);
    store.remove_disk(&second).expect("remove");
    assert_eq!(store.disk(&second).expect("lookup"), None);
    assert_eq!(
        names(&dirs.data_dir().join("vm/disks")),
        Vec::<String>::new()
    );
    assert_eq!(names(&dirs.data_dir().join("tmp")), Vec::<String>::new());
    store
        .remove_disk(&second)
        .expect("a missing disk is removed");
}

#[test]
fn disk_ids() {
    let id = "0123456789abcdef0123456789abcdef";
    assert_eq!(id.parse::<DiskId>().expect("parse").as_str(), id);
    assert_eq!(id.parse::<DiskId>().expect("parse").to_string(), id);
    for refused in [
        "0123456789abcdef0123456789abcde",
        "0123456789ABCDEF0123456789ABCDEF",
        "../x",
    ] {
        assert!(refused.parse::<DiskId>().is_err(), "{refused}");
    }
}

#[test]
fn disk_policy() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let image = publish_image(&store, &digest("m"), b"disk");
    let id = store.create_disk(&image).expect("create");
    assert_eq!(store.read_policy(&id).expect("read"), DiskPolicy::default());

    let policy = DiskPolicy {
        allowed_hosts: BTreeSet::from([
            "a.example.com:443".to_owned(),
            "b.example.com:8443".to_owned(),
        ]),
        network: Some(pandra_protocol::NetworkPreset::Open),
    };
    store.write_policy(&id, &policy).expect("write");
    assert_eq!(store.read_policy(&id).expect("read"), policy);
    let file = dirs
        .data_dir()
        .join("vm/disks")
        .join(id.as_str())
        .join("policy.json");
    let metadata = fs::symlink_metadata(&file).expect("policy file");
    assert!(metadata.is_file());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    let locks = lock_dir(&dirs);
    store
        .take(&store_lock(&locks), &StoredPart::Disk(id.clone()))
        .expect("take")
        .expect("taken")
        .finish()
        .expect("finish");
    assert_eq!(store.read_policy(&id).expect("read"), DiskPolicy::default());
    assert_eq!(names(&dirs.data_dir().join("tmp")), Vec::<String>::new());

    let error = store
        .write_policy(&id, &policy)
        .expect_err("the disk is gone");
    assert!(
        matches!(error, VmStoreError::Record(StoreError::Io { .. })),
        "{error:?}"
    );
    assert!(!dirs.data_dir().join("vm/disks").join(id.as_str()).exists());
}

#[test]
fn disk_policy_unreadable() {
    let (_home, dirs) = dirs();
    let store = VmStore::new(&dirs, 1);
    let image = publish_image(&store, &digest("m"), b"disk");
    let id = store.create_disk(&image).expect("create");
    fs::write(
        dirs.data_dir()
            .join("vm/disks")
            .join(id.as_str())
            .join("policy.json"),
        "not JSON",
    )
    .expect("write");
    let error = store.read_policy(&id).expect_err("unreadable");
    assert!(
        matches!(
            error,
            VmStoreError::Record(StoreError::InvalidRecord { .. })
        ),
        "{error:?}"
    );
}

#[test]
fn parts_listing() {
    let (_home, dirs) = dirs();
    let first = VmStore::new(&dirs, 1);
    let (k1, k2) = (digest("k1"), digest("k2"));
    publish_kernel(&first, "6.18.60", &k1);
    publish_kernel(&first, "6.18.61", &k2);
    let (g1, g2) = (digest("g1"), digest("g2"));
    publish_guest(&first, &g1);
    publish_guest(&first, &g2);
    let manifest = digest("m");
    let image = publish_image(&first, &manifest, b"disk");
    publish_image(&VmStore::new(&dirs, 2), &manifest, b"disk");
    let disk = first.create_disk(&image).expect("disk");
    first
        .record_reference("ghcr.io/acme/dev:3", &manifest)
        .expect("record");
    fs::write(dirs.data_dir().join("vm/images/stray"), "x").expect("stray");

    let mut parts = first.parts().expect("parts");
    parts.sort_by_key(|part| format!("{part:?}"));
    let mut expected = vec![
        StoredPart::Disk(disk),
        StoredPart::Image {
            manifest,
            writer: 1,
        },
        StoredPart::Image {
            manifest,
            writer: 2,
        },
        StoredPart::Kernel(format!("6.18.60-{}", &k1.hex()[..12])),
        StoredPart::Kernel(format!("6.18.61-{}", &k2.hex()[..12])),
        StoredPart::Guest(g1.hex()),
        StoredPart::Guest(g2.hex()),
    ];
    expected.sort_by_key(|part| format!("{part:?}"));
    assert_eq!(parts, expected);

    let references = first.references().expect("references");
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].1.reference, "ghcr.io/acme/dev:3");
    assert_eq!(references[0].1.manifest, manifest);
}
