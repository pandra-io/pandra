//! What prune removes of the VM backend's parts: disks no session names, images no session or kept
//! reference names, and kernels and RAM disks the running Pandra does not pin.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use pandra_package::Digest;
use pandra_protocol::{IssueCode, SessionId};
use pandra_state::testing::session_record;
use pandra_state::{DiskId, ImageFacts, SessionRecord, SessionVm, StoredPart, VmStore};

use super::{Fixture, age};

/// Two days, past the day a fresh disk or image is kept.
const TWO_DAYS: Duration = Duration::from_hours(48);

/// The logical size of a session's disk.
const DISK_BYTES: u64 = 64 << 30;

/// The store as prune reads it.
fn vm_store(fixture: &Fixture) -> VmStore {
    VmStore::new(fixture.cx.dirs(), pandra_image::WRITER_VERSION)
}

/// An unpacked image of `writer` with `manifest`, two days old.
fn image(fixture: &Fixture, manifest: &Digest, writer: u32) -> PathBuf {
    let store = VmStore::new(fixture.cx.dirs(), writer);
    let staged = store.stage_image(manifest).expect("stage");
    fs::write(staged.dir().join("disk.img"), b"disk").expect("write");
    store
        .write_image_facts(&staged, &ImageFacts { env: Vec::new() })
        .expect("facts");
    let dir = staged.publish().expect("publish");
    age(&dir, TWO_DAYS);
    dir
}

/// A disk of `entry_age` whose `disk.img` holds 1 MiB and is otherwise a hole of 64 GiB.
fn disk(fixture: &Fixture, entry_age: Duration) -> DiskId {
    let store = vm_store(fixture);
    let manifest = Digest::sha256(b"source");
    let source = store.image(&manifest).expect("lookup").unwrap_or_else(|| {
        let dir = image(fixture, &manifest, pandra_image::WRITER_VERSION);
        // Fresh, so prune keeps it.
        age(&dir, Duration::ZERO);
        store.image(&manifest).expect("lookup").expect("the image")
    });
    let id = store.create_disk(&source).expect("a disk");
    let path = store.disk(&id).expect("lookup").expect("its file");
    let mut file = OpenOptions::new().write(true).open(&path).expect("open");
    file.write_all(&vec![7; 1 << 20]).expect("write");
    file.set_len(DISK_BYTES).expect("a sparse length");
    age(path.parent().expect("its directory"), entry_age);
    id
}

/// A session whose record names `disk` and the image with `manifest`.
fn vm_session(fixture: &Fixture, byte: u8, disk: &DiskId, manifest: &Digest) {
    let id = SessionId::from_random_bytes([byte; 16]);
    let record = SessionRecord {
        vm: Some(SessionVm {
            disk: disk.clone(),
            image: "ghcr.io/acme/dev:1".to_owned(),
            image_digest: *manifest,
            image_env: Vec::new(),
        }),
        ..session_record(fixture.data(), id)
    };
    let lock = fixture.sessions.lock_new_session(&id).expect("lock");
    fixture
        .sessions
        .create_session(&fixture.lock(), &lock, &record)
        .expect("create");
}

/// The digest the pin `reference` names.
fn pinned_digest(reference: &str) -> Digest {
    let (_, digest) = reference.rsplit_once('@').expect("a pin by digest");
    digest.parse().expect("a digest")
}

/// A kernel or a RAM disk, published two days ago.
fn kernel(fixture: &Fixture, version: &str, digest: &Digest) -> String {
    let staged = vm_store(fixture)
        .stage_kernel(version, digest)
        .expect("stage");
    fs::write(staged.dir().join("Image"), b"kernel").expect("write");
    let dir = staged.publish().expect("publish");
    dir.file_name()
        .and_then(|name| name.to_str())
        .expect("a name")
        .to_owned()
}

fn guest(fixture: &Fixture, key: &Digest) -> String {
    let staged = vm_store(fixture).stage_guest(key).expect("stage");
    fs::write(staged.dir().join("initrd"), b"initrd").expect("write");
    staged.publish().expect("publish");
    key.hex()
}

/// The store `vm_parts_nothing_uses` describes, and the parts prune removes from it.
struct Planted {
    removed: Vec<StoredPart>,
    kept: Vec<StoredPart>,
    unkept_reference: PathBuf,
    kept_reference: PathBuf,
}

fn plant(fixture: &Fixture) -> Planted {
    let store = vm_store(fixture);
    let writer = pandra_image::WRITER_VERSION;
    let unused = disk(fixture, TWO_DAYS);
    let fresh = disk(fixture, Duration::ZERO);
    let used = disk(fixture, TWO_DAYS);
    let named = Digest::sha256(b"named");
    image(fixture, &named, writer);
    vm_session(fixture, 1, &used, &named);
    // The manifest a session names, unpacked by an older writer: only the writer removes it.
    image(fixture, &named, writer - 1);
    let base = Digest::sha256(b"base");
    image(fixture, &base, writer);
    let pins = pandra_vm::pins();
    store
        .record_reference(pins.base_image, &base)
        .expect("record");
    let unkept = Digest::sha256(b"unkept");
    image(fixture, &unkept, writer);
    store
        .record_reference("ghcr.io/acme/other:1", &unkept)
        .expect("record");
    let references = store.references().expect("references");
    let reference = |manifest: &Digest| {
        references
            .iter()
            .find(|(_, record)| record.manifest == *manifest)
            .map(|(path, _)| path.clone())
            .expect("the record")
    };
    let pinned = kernel(
        fixture,
        pins.kernel.version,
        &pinned_digest(pins.kernel.reference),
    );
    let other = kernel(fixture, "6.0.1", &Digest::sha256(b"other kernel"));
    let guests = [
        guest(fixture, &Digest::sha256(b"guest 1")),
        guest(fixture, &Digest::sha256(b"guest 2")),
    ];
    assert!(pins.guest.is_none(), "a test build downloads no guest");
    let image_part = |manifest, writer| StoredPart::Image { manifest, writer };
    Planted {
        removed: vec![
            StoredPart::Disk(unused),
            image_part(named, writer - 1),
            image_part(unkept, writer),
            StoredPart::Kernel(other),
            StoredPart::Guest(guests[0].clone()),
            StoredPart::Guest(guests[1].clone()),
        ],
        kept: vec![
            StoredPart::Disk(fresh),
            StoredPart::Disk(used),
            image_part(Digest::sha256(b"source"), writer),
            image_part(named, writer),
            image_part(base, writer),
            StoredPart::Kernel(pinned),
        ],
        unkept_reference: reference(&unkept),
        kept_reference: reference(&base),
    }
}

#[tokio::test]
async fn vm_parts_nothing_uses() {
    let fixture = Fixture::new();
    let planted = plant(&fixture);

    let document = fixture.prune_document().await;

    let parts = vm_store(&fixture).parts().expect("parts");
    for part in &planted.removed {
        assert!(!parts.contains(part), "{part:?} is removed");
    }
    for part in &planted.kept {
        assert!(parts.contains(part), "{part:?} is kept");
    }
    assert!(
        !planted.unkept_reference.exists(),
        "its record goes with it"
    );
    assert!(planted.kept_reference.exists());
    assert_eq!(document.removed.vm_parts, 6);
    let reclaimed = document.reclaimed_bytes;
    assert!(reclaimed >= 1 << 20, "{reclaimed}");
    assert!(reclaimed < DISK_BYTES, "{reclaimed}");
}

#[tokio::test]
async fn vm_parts_stay_while_a_record_cannot_be_read() {
    let fixture = Fixture::new();
    let planted = plant(&fixture);
    let unreadable = fixture
        .data()
        .join("sessions/0123456789abcdef0123456789abcdef");
    fs::create_dir(&unreadable).expect("a session directory");
    fs::write(unreadable.join("session.json"), "not JSON").expect("an unreadable record");

    let document = fixture.prune_document().await;

    let parts = vm_store(&fixture).parts().expect("parts");
    for part in planted.removed.iter().chain(&planted.kept) {
        let pruned_anyway = matches!(part, StoredPart::Kernel(_) | StoredPart::Guest(_));
        let expected = !pruned_anyway || planted.kept.contains(part);
        assert_eq!(parts.contains(part), expected, "{part:?}");
    }
    let warning = document
        .warnings
        .iter()
        .find(|issue| issue.code == IssueCode::RecordInvalid && issue.details.is_none())
        .expect("the warning");
    assert!(
        warning.message.contains("VM disks and images"),
        "{}",
        warning.message
    );
}

#[tokio::test]
async fn an_unreadable_kept_reference_keeps_the_images() {
    let fixture = Fixture::new();
    let planted = plant(&fixture);
    fs::write(&planted.kept_reference, "not JSON").expect("break the base image's record");

    let error = pandra_ops::system_prune_in(
        &fixture.cx,
        pandra_ops::PruneRequest::default(),
        fixture.fallback_root.path(),
    )
    .await
    .expect_err("the record cannot be read");

    assert_eq!(error.code(), pandra_protocol::ErrorCode::RemovalIncomplete);
    let parts = vm_store(&fixture).parts().expect("parts");
    for part in planted.removed.iter().chain(&planted.kept) {
        let image = matches!(part, StoredPart::Image { .. });
        let expected = image || planted.kept.contains(part);
        assert_eq!(parts.contains(part), expected, "{part:?}");
    }
    assert!(planted.kept_reference.exists(), "the record stays");
}

#[tokio::test]
async fn a_configured_image_is_kept() {
    let rows = [
        ("as written", "ghcr.io/acme/dev:1"),
        ("with its scheme", "oci://ghcr.io/acme/dev:1"),
    ];
    for (name, written) in rows {
        let fixture = Fixture::new();
        let store = vm_store(&fixture);
        let writer = pandra_image::WRITER_VERSION;
        let configured = Digest::sha256(b"configured");
        image(&fixture, &configured, writer);
        store
            .record_reference("ghcr.io/acme/dev:1", &configured)
            .expect("record");
        let config_dir = fixture.cx.dirs().config_dir().to_path_buf();
        fs::create_dir_all(&config_dir).expect("the configuration directory");
        let config = config_dir.join("config.toml");
        fs::write(
            &config,
            format!("[agents.\"/home/me/app\".vm]\nimage = \"{written}\"\n"),
        )
        .expect("write the configuration");
        let part = StoredPart::Image {
            manifest: configured,
            writer,
        };

        fixture.prune().await;
        assert!(
            vm_store(&fixture).parts().expect("parts").contains(&part),
            "{name}: the configuration names it"
        );

        fs::write(&config, "").expect("write the configuration");
        fixture.prune().await;
        assert!(
            !vm_store(&fixture).parts().expect("parts").contains(&part),
            "{name}: nothing names it"
        );
    }
}

/// A configuration that cannot be read keeps every image it might name.
#[tokio::test]
async fn an_unreadable_configuration_keeps_the_images() {
    let fixture = Fixture::new();
    let configured = Digest::sha256(b"configured");
    let writer = pandra_image::WRITER_VERSION;
    image(&fixture, &configured, writer);
    vm_store(&fixture)
        .record_reference("ghcr.io/acme/dev:1", &configured)
        .expect("record");
    let config_dir = fixture.cx.dirs().config_dir().to_path_buf();
    fs::create_dir_all(&config_dir).expect("the configuration directory");
    fs::write(
        config_dir.join("config.toml"),
        "[vm]\nimage = \"ghcr.io/acme/dev:1\"\n[vm\n",
    )
    .expect("write the configuration");

    let result = pandra_ops::system_prune_in(
        &fixture.cx,
        pandra_ops::PruneRequest::default(),
        fixture.fallback_root.path(),
    )
    .await;

    let part = StoredPart::Image {
        manifest: configured,
        writer,
    };
    assert!(
        vm_store(&fixture).parts().expect("parts").contains(&part),
        "kept: {result:?}"
    );
    assert!(result.is_err(), "the failure is reported");
}
