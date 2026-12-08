//! The guest of a build that pins none, found beside the running executable: which file is used,
//! that a pinned build never looks, and that another build is not used.

use super::*;
use std::os::unix::fs::symlink;
use std::path::Path;

/// `EM_AARCH64` and `EM_X86_64`.
const AARCH64: u8 = 183;
const X86_64: u8 = 62;

/// The marker of a build of `version` at `commit`, as the spec gives its form.
fn marker(version: &str, commit: &str) -> Vec<u8> {
    format!("pandra-build-id:{version}:{commit};").into_bytes()
}

/// This build's marker.
fn own_marker() -> Vec<u8> {
    marker(
        env!("CARGO_PKG_VERSION"),
        option_env!("PANDRA_BUILD_COMMIT").unwrap_or(""),
    )
}

/// A 64-bit little-endian ELF executable for `machine`, with one program header after its 64-byte
/// header, whose bytes then hold `tag`, which tells two such files apart, and `marker` at `offset`
/// after the header.
fn elf(machine: u8, marker: &[u8], offset: usize, tag: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
    bytes.resize(16, 0);
    // `e_type` `ET_EXEC` and `e_machine`.
    bytes.extend_from_slice(&[2, 0, machine, 0]);
    bytes.resize(32, 0);
    // `e_phoff`.
    bytes.extend_from_slice(&64u64.to_le_bytes());
    bytes.resize(52, 0);
    // `e_ehsize` 64, `e_phentsize` 56, and `e_phnum` 1.
    bytes.extend_from_slice(&[64, 0, 56, 0, 1, 0]);
    bytes.resize(64 + 56, 0);
    bytes.extend_from_slice(tag);
    bytes.resize(64 + offset, b'p');
    bytes.extend_from_slice(marker);
    bytes.extend_from_slice(b"pandra-build-id:");
    bytes
}

/// A guest of this build, told apart by `tag`.
fn own_guest(tag: &[u8]) -> Vec<u8> {
    elf(AARCH64, &own_marker(), 64, tag)
}

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

/// The RAM disk a run of `fixture` gets from the guest beside `executable`, which pins nothing.
async fn initrd(fixture: &Fixture, executable: &Path) -> Result<PathBuf, OpError> {
    let cx = fixture.cx_started(NetworkMode::Online, "", executable);
    ensure_with(&cx, &fixture.want(), &fixture.without_guest())
        .await
        .map(|ready| ready.initrd)
}

fn initrd_of(fixture: &Fixture, bytes: &[u8]) -> PathBuf {
    let cx = fixture.cx(NetworkMode::Offline);
    store(&cx)
        .initrd(&Digest::sha256(bytes))
        .expect("lookup")
        .expect("the guest's RAM disk")
}

#[tokio::test]
async fn a_guest_beside_the_executable_is_used() {
    // Each row: where guests lie under the fixture's root, the first being the one used; a link
    // to make, from its path to its target; and the path the executable is started by. The
    // executable is `target/debug/pandra`.
    type Row<'a> = (&'a str, &'a [&'a str], Option<(&'a str, &'a str)>, &'a str);
    let rows: [Row<'_>; 6] = [
        (
            "named pandra-guest",
            &["target/debug/pandra-guest"],
            None,
            "target/debug/pandra",
        ),
        (
            "where cargo builds it",
            &["target/aarch64-unknown-linux-musl/debug/pandra"],
            None,
            "target/debug/pandra",
        ),
        (
            "beside first",
            &[
                "target/debug/pandra-guest",
                "target/aarch64-unknown-linux-musl/debug/pandra",
            ],
            None,
            "target/debug/pandra",
        ),
        (
            "through a link to the executable",
            &["target/debug/pandra-guest"],
            Some(("bin/pandra", "target/debug/pandra")),
            "bin/pandra",
        ),
        (
            "the started directory before the resolved one",
            &["bin/pandra-guest", "target/debug/pandra-guest"],
            Some(("bin/pandra", "target/debug/pandra")),
            "bin/pandra",
        ),
        (
            "through a link to the profile's directory",
            &["target/aarch64-unknown-linux-musl/debug/pandra"],
            Some(("dev-bin", "target/debug")),
            "dev-bin/pandra",
        ),
    ];
    for (name, guests, link, started) in rows {
        let fixture = Fixture::new();
        let root = fixture.temp.path();
        put(&fixture.executable(), b"the host");
        for (index, guest) in guests.iter().enumerate() {
            put(
                &root.join(guest),
                &own_guest(&[b'0' + u8::try_from(index).expect("few")]),
            );
        }
        if let Some((link, target)) = link {
            let link = root.join(link);
            fs::create_dir_all(link.parent().expect("a parent")).expect("mkdir");
            symlink(root.join(target), &link).expect("link");
        }
        let used = initrd(&fixture, &root.join(started)).await.expect(name);
        assert_eq!(used, initrd_of(&fixture, &own_guest(b"0")), "{name}");
        assert!(
            fixture
                .requests()
                .iter()
                .all(|path| !path.contains("pandra-guest")),
            "{name}: {:?}",
            fixture.requests()
        );
    }
}

#[tokio::test]
async fn the_configured_guest_comes_before_one_beside() {
    let fixture = Fixture::new();
    put(
        &fixture.temp.path().join("target/debug/pandra-guest"),
        &own_guest(b"beside"),
    );
    let configured = fixture.temp.path().join("configured");
    put(&configured, b"the configured guest");
    let want = VmAssets {
        guest_override: Some(configured),
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &want, &fixture.without_guest())
        .await
        .expect("fetched");
    assert_eq!(ready.initrd, initrd_of(&fixture, b"the configured guest"));
}

#[tokio::test]
async fn the_marker_is_found_across_a_read_block() {
    let fixture = Fixture::new();
    let guest = fixture.temp.path().join("target/debug/pandra-guest");
    // The first read takes 1 MiB and the marker's length less one after the 64 header bytes, so
    // the marker starts 5 bytes before the end of that read.
    let offset = (1 << 20) + own_marker().len() - 1 - 5;
    let bytes = elf(AARCH64, &own_marker(), offset, b"");
    put(&guest, &bytes);
    let used = initrd(&fixture, &fixture.executable())
        .await
        .expect("found");
    assert_eq!(used, initrd_of(&fixture, &bytes));
}

#[tokio::test]
async fn a_pinned_build_ignores_a_guest_beside_it() {
    let fixture = Fixture::new();
    put(
        &fixture.temp.path().join("target/debug/pandra-guest"),
        &own_guest(b""),
    );
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched");
    assert_eq!(
        Some(ready.initrd),
        store(&cx).initrd(&fixture.guest).expect("lookup")
    );
    assert!(
        fixture
            .requests()
            .iter()
            .any(|path| path.contains("pandra-guest")),
        "{:?}",
        fixture.requests()
    );
}

/// The message of a run of `fixture` whose only guest beside its executable is what `setup`
/// makes at `target/debug/pandra-guest`, which it returns.
async fn refused_with(fixture: &Fixture, setup: impl FnOnce(&Path)) -> (PathBuf, String) {
    let guest = fixture.temp.path().join("target/debug/pandra-guest");
    fs::create_dir_all(guest.parent().expect("a parent")).expect("mkdir");
    setup(&guest);
    let error = initrd(fixture, &fixture.executable())
        .await
        .expect_err("refused");
    assert_eq!(error.code(), ErrorCode::VmAssetMissing);
    assert_eq!(issue_parts(&error), ["guest"]);
    let message = error.to_error_object().issues[0].message.clone();
    assert!(
        message.contains("build one with `cargo xtask build-vm` in"),
        "{message}"
    );
    (guest, message)
}

#[tokio::test]
async fn another_build_is_not_used() {
    let version = env!("CARGO_PKG_VERSION");
    let commit = option_env!("PANDRA_BUILD_COMMIT").unwrap_or("");
    let mut relocatable = own_guest(b"");
    // `ET_REL`, an object file that Linux cannot run.
    relocatable[16] = 1;
    let mut no_table = own_guest(b"");
    // `e_phnum` 0: no program header for Linux to load.
    no_table[56] = 0;
    let mut table_past_the_end = own_guest(b"");
    // `e_phoff` far past the file's end.
    table_past_the_end[32..40].copy_from_slice(&(1u64 << 40).to_le_bytes());
    let rows: [(&str, Vec<u8>); 8] = [
        (
            "another version",
            elf(AARCH64, &marker(&format!("{version}.1"), commit), 64, b""),
        ),
        (
            "another commit",
            elf(AARCH64, &marker(version, &format!("{commit}0")), 64, b""),
        ),
        ("no marker", elf(AARCH64, b"", 64, b"")),
        ("another machine", elf(X86_64, &own_marker(), 64, b"")),
        ("an object file", relocatable),
        ("no program header", no_table),
        ("a program header table past the end", table_past_the_end),
        ("not an executable", own_marker()),
    ];
    for (name, bytes) in rows {
        let fixture = Fixture::new();
        let (guest, message) = refused_with(&fixture, |guest| put(guest, &bytes)).await;
        assert!(
            message.contains(&format!("{} is another build", guest.display())),
            "{name}: {message}"
        );
    }
}

#[tokio::test]
async fn a_fifo_is_not_waited_on() {
    let fixture = Fixture::new();
    let (guest, message) = refused_with(&fixture, |guest| {
        let status = std::process::Command::new("mkfifo")
            .arg(guest)
            .status()
            .expect("mkfifo can be started");
        assert!(status.success(), "mkfifo failed");
    })
    .await;
    assert!(
        message.contains(&format!("{} is not a regular file", guest.display())),
        "{message}"
    );
}

#[tokio::test]
async fn a_file_past_the_bound_is_not_read() {
    let fixture = Fixture::new();
    // Sparse, so the row writes almost nothing: 512 MiB is the bound of a guest binary.
    let (guest, message) = refused_with(&fixture, |guest| {
        put(guest, &own_guest(b""));
        fs::File::options()
            .write(true)
            .open(guest)
            .expect("open")
            .set_len((512 << 20) + 1)
            .expect("grow");
    })
    .await;
    assert!(
        message.contains(&format!(
            "{} is larger than a guest binary may be",
            guest.display()
        )),
        "{message}"
    );
}

#[tokio::test]
async fn a_release_build_names_the_release_profile() {
    let fixture = Fixture::new();
    let executable = fixture.temp.path().join("target/release/pandra");
    let error = initrd(&fixture, &executable).await.expect_err("no guest");
    let message = &error.to_error_object().issues[0].message;
    assert!(
        message.contains("build one with `cargo xtask build-vm --release` in"),
        "{message}"
    );
}

#[tokio::test]
async fn a_release_build_started_through_a_link_names_the_release_profile() {
    let fixture = Fixture::new();
    let root = fixture.temp.path();
    put(&root.join("target/release/pandra"), b"the host");
    let link = root.join("bin/pandra");
    fs::create_dir_all(link.parent().expect("a parent")).expect("mkdir");
    symlink(root.join("target/release/pandra"), &link).expect("link");
    let error = initrd(&fixture, &link).await.expect_err("no guest");
    let message = &error.to_error_object().issues[0].message;
    assert!(
        message.contains("build one with `cargo xtask build-vm --release` in"),
        "{message}"
    );
}

#[tokio::test]
async fn a_refused_candidate_hides_no_later_one() {
    type Refuse<'a> = &'a dyn Fn(&Path);
    // Each row makes the first candidate, which is refused; the guest that Cargo built lies at a
    // later one. The executable is started through `bin/pandra`, a link to `target/debug/pandra`.
    let mut no_table = own_guest(b"refused");
    no_table[56] = 0;
    let rows: [(&str, Refuse<'_>); 2] = [
        ("a malformed executable", &|root: &Path| {
            put(&root.join("bin/pandra-guest"), &no_table);
        }),
        ("a link to the guest found later", &|root: &Path| {
            symlink(
                root.join("target/aarch64-unknown-linux-musl/debug/pandra"),
                root.join("bin/pandra-guest"),
            )
            .expect("link");
        }),
    ];
    for (name, refused) in rows {
        let fixture = Fixture::new();
        let root = fixture.temp.path();
        put(&fixture.executable(), b"the host");
        put(
            &root.join("target/aarch64-unknown-linux-musl/debug/pandra"),
            &own_guest(b"0"),
        );
        fs::create_dir_all(root.join("bin")).expect("mkdir");
        symlink(fixture.executable(), root.join("bin/pandra")).expect("link");
        refused(root);
        let used = initrd(&fixture, &root.join("bin/pandra"))
            .await
            .expect(name);
        assert_eq!(used, initrd_of(&fixture, &own_guest(b"0")), "{name}");
    }
}

#[tokio::test]
async fn a_guest_that_cannot_be_read_refuses() {
    use std::os::unix::fs::PermissionsExt as _;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    let root = fixture.temp.path();
    let unreadable = root.join("target/debug/pandra-guest");
    put(&unreadable, &own_guest(b""));
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("chmod");
    // A guest that would match comes later, and is not taken in its place.
    put(
        &root.join("target/aarch64-unknown-linux-musl/debug/pandra"),
        &own_guest(b"1"),
    );
    let error = initrd(&fixture, &fixture.executable())
        .await
        .expect_err("refused");
    assert_eq!(
        error.to_error_object().issues[0].code,
        IssueCode::IoError,
        "{error}"
    );
    assert_eq!(issue_parts(&error), ["guest"]);
}
