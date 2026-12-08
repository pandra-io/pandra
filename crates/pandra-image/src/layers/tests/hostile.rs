//! Layers a registry may serve to break the unpack: every bound one past, names and links that
//! would leave the root, archives that are not what they claim, and cancellation.

use super::*;

/// One raw entry of `kind` with `content`, for archives `tar_layer` does not write.
fn raw_entry(name: &[u8], kind: EntryType, size: u64, content: &[u8]) -> Vec<u8> {
    let mut header = Header::new_gnu();
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_cksum();
    let mut out = header.as_bytes().to_vec();
    out.extend_from_slice(content);
    out.resize(out.len().next_multiple_of(512), 0);
    out
}

/// A file named `name` with `xattrs`.
fn attributed<'a>(name: &'a str, xattrs: &'a [(&'a str, &'a [u8])]) -> LayerEntry<'a> {
    LayerEntry {
        xattrs,
        ..file(name, b"")
    }
}

/// Two pax headers of one attribute each, 327 bytes of metadata apiece, then `rest`.
fn two_attribute_headers(rest: &[u8]) -> Vec<u8> {
    let first = pax_record("SCHILY.xattr.user.a", b"v");
    let mut out = raw_entry(b"pax", EntryType::XHeader, len64(first.len()), &first);
    out.extend(with_pax(&pax_record("SCHILY.xattr.user.b", b"w"), rest));
    out
}

/// A pax header holding `records`, then `rest`, then the archive's end.
fn with_pax(records: &[u8], rest: &[u8]) -> Vec<u8> {
    let mut out = raw_entry(b"pax", EntryType::XHeader, len64(records.len()), records);
    out.extend_from_slice(rest);
    out.resize(out.len() + 1024, 0);
    out
}

/// A pax `comment` record of exactly `len` bytes.
fn comment(len: usize) -> Vec<u8> {
    let record = pax_record("comment", &vec![b'c'; len - 14]);
    assert_eq!(record.len(), len, "a record of the length asked for");
    record
}

fn limits(change: impl FnOnce(&mut ImageLimits)) -> ImageLimits {
    let mut limits = ImageLimits::default();
    change(&mut limits);
    limits
}

fn invalid(reason: &'static str) -> impl Fn(&ImageError) -> bool {
    move |error| matches!(error, ImageError::EntryInvalid { reason: r, .. } if *r == reason)
}

fn past(which: ImageLimit) -> impl Fn(&ImageError) -> bool {
    move |error| matches!(error, ImageError::LimitExceeded { limit } if *limit == which)
}

fn escapes(error: &ImageError) -> bool {
    matches!(error, ImageError::PathEscapes { .. })
}

/// Whether an error is the one a row expects.
type ErrorMatch = fn(&ImageError) -> bool;

/// What a hostile row's error must match.
type Check = Box<dyn Fn(&ImageError) -> bool>;
/// A row's name, its archives, the limits, and the error it expects, or none.
type HostileRow = (&'static str, Vec<Vec<u8>>, ImageLimits, Option<Check>);

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn hostile() {
    let name36 = |c: char| c.to_string().repeat(36);
    let (a36, b36) = (name36('a'), name36('b'));
    let long_target = "t".repeat(4096);
    let ok_target = "t".repeat(4095);
    let symlink_through_pax = |target: &str| {
        with_pax(
            &pax_record("linkpath", target.as_bytes()),
            &raw_entry(b"l", EntryType::Symlink, 0, b""),
        )
    };
    let one_kib = vec![b'x'; 1024];
    let rows: Vec<HostileRow> = vec![
        (
            "dot_dot",
            vec![tar_layer(&[file("../x", b"x")])],
            ImageLimits::default(),
            Some(Box::new(escapes)),
        ),
        (
            "dot_dot_inside",
            vec![tar_layer(&[dir("a/"), file("a/../../x", b"x")])],
            ImageLimits::default(),
            Some(Box::new(escapes)),
        ),
        (
            "hard_link_target_outside",
            vec![tar_layer(&[hard_link("b", "../../etc/shadow")])],
            ImageLimits::default(),
            Some(Box::new(escapes)),
        ),
        (
            "hard_link_target_missing",
            vec![tar_layer(&[hard_link("b", "nothing")])],
            ImageLimits::default(),
            Some(Box::new(invalid("a hard link to a missing entry"))),
        ),
        (
            "hard_link_to_directory",
            vec![tar_layer(&[dir("d/"), hard_link("b", "d")])],
            ImageLimits::default(),
            Some(Box::new(invalid("a hard link to a directory"))),
        ),
        (
            "through_a_link",
            vec![
                tar_layer(&[symlink("l", "/etc")]),
                tar_layer(&[file("l/passwd", b"x")]),
            ],
            ImageLimits::default(),
            Some(Box::new(invalid("a parent is not a directory"))),
        ),
        (
            "not_utf8_name",
            vec![tar_layer(&[LayerEntry::of(
                b"a\xff",
                LayerKind::File(b"x"),
                0o644,
            )])],
            ImageLimits::default(),
            Some(Box::new(invalid("a name ext4 cannot hold"))),
        ),
        (
            "nul_in_name",
            vec![with_pax(
                &pax_record("path", b"a\0b"),
                &raw_entry(b"f", EntryType::Regular, 0, b""),
            )],
            ImageLimits::default(),
            Some(Box::new(invalid("a name ext4 cannot hold"))),
        ),
        (
            "unknown_type",
            vec![tar_layer(&[LayerEntry::of(
                b"z",
                LayerKind::Other(b'Z'),
                0o644,
            )])],
            ImageLimits::default(),
            Some(Box::new(invalid("an entry type pandra does not apply"))),
        ),
        (
            "pax_sparse",
            vec![with_pax(
                &pax_record("GNU.sparse.major", b"1"),
                &raw_entry(b"f", EntryType::Regular, 0, b""),
            )],
            ImageLimits::default(),
            Some(Box::new(invalid("an entry type pandra does not apply"))),
        ),
        (
            "owner_past_32_bits",
            vec![tar_layer(&[LayerEntry {
                uid: 1 << 32,
                ..file("f", b"")
            }])],
            ImageLimits::default(),
            Some(Box::new(invalid("an owner ext4 cannot hold"))),
        ),
        (
            "extension_header_at_the_end",
            vec![with_pax(&pax_record("path", b"f"), b"")],
            ImageLimits::default(),
            Some(Box::new(invalid(
                "an extension header with no entry after it",
            ))),
        ),
        (
            "root_not_a_directory",
            vec![tar_layer(&[file("./", b"x")])],
            ImageLimits::default(),
            Some(Box::new(invalid("the root is not a directory"))),
        ),
        (
            "gnu_sparse",
            vec![tar_layer(&[LayerEntry::of(
                b"s",
                LayerKind::Other(b'S'),
                0o644,
            )])],
            ImageLimits::default(),
            Some(Box::new(invalid("an entry type pandra does not apply"))),
        ),
        (
            "pax_size_differs",
            vec![with_pax(
                &pax_record("size", b"5"),
                &raw_entry(b"f", EntryType::Regular, 3, b"abc"),
            )],
            ImageLimits::default(),
            Some(Box::new(invalid(
                "a pax size that differs from the header's",
            ))),
        ),
        (
            "link_target_too_long",
            vec![symlink_through_pax(&long_target)],
            ImageLimits::default(),
            Some(Box::new(invalid("a link target ext4 cannot hold"))),
        ),
        (
            "link_target_at_the_limit",
            vec![symlink_through_pax(&ok_target)],
            ImageLimits::default(),
            None,
        ),
        (
            "past_entries",
            vec![
                tar_layer(&[file("a", b""), file("b", b"")]),
                tar_layer(&[file("c", b""), file("d", b"")]),
            ],
            limits(|l| l.entries = 3),
            Some(Box::new(past(ImageLimit::Entries))),
        ),
        (
            "at_entries",
            vec![
                tar_layer(&[file("a", b""), file("b", b"")]),
                tar_layer(&[file("c", b"")]),
            ],
            limits(|l| l.entries = 3),
            None,
        ),
        (
            "past_path_bytes",
            vec![tar_layer(&[file("abcdefghijklmnopq", b"")])],
            limits(|l| l.path_bytes = 16),
            Some(Box::new(past(ImageLimit::PathBytes))),
        ),
        (
            "at_path_bytes",
            vec![tar_layer(&[file("abcdefghijklmnop", b"")])],
            limits(|l| l.path_bytes = 16),
            None,
        ),
        (
            "past_path_components",
            vec![tar_layer(&[file("a/b/c/d", b"")])],
            limits(|l| l.path_components = 3),
            Some(Box::new(past(ImageLimit::PathComponents))),
        ),
        (
            "at_path_components",
            vec![tar_layer(&[file("a/b/c", b"")])],
            limits(|l| l.path_components = 3),
            None,
        ),
        (
            // The archive ends after the header: reading the content would be an archive error.
            "past_header_bytes, a GNU long name",
            vec![raw_entry(
                b"././@LongLink",
                EntryType::GNULongName,
                1025,
                b"",
            )],
            limits(|l| l.header_bytes = 1024),
            Some(Box::new(past(ImageLimit::HeaderBytes))),
        ),
        (
            "past_header_bytes, a pax header",
            vec![with_pax(
                &comment(1025),
                &raw_entry(b"f", EntryType::Regular, 0, b""),
            )],
            limits(|l| l.header_bytes = 1024),
            Some(Box::new(past(ImageLimit::HeaderBytes))),
        ),
        (
            "at_header_bytes",
            vec![with_pax(
                &comment(1024),
                &raw_entry(b"f", EntryType::Regular, 0, b""),
            )],
            limits(|l| l.header_bytes = 1024),
            None,
        ),
        (
            "past_metadata_bytes, an attribute",
            vec![tar_layer(&[attributed("f", &[("user.a", b"v")])])],
            limits(|l| l.metadata_bytes = 583),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "at_metadata_bytes, an attribute",
            vec![tar_layer(&[attributed("f", &[("user.a", b"v")])])],
            limits(|l| l.metadata_bytes = 584),
            None,
        ),
        (
            "past_metadata_bytes, a link target",
            vec![tar_layer(&[symlink("l", "target")])],
            limits(|l| l.metadata_bytes = 262),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "at_metadata_bytes, a link target",
            vec![tar_layer(&[symlink("l", "target")])],
            limits(|l| l.metadata_bytes = 263),
            None,
        ),
        (
            "past_metadata_bytes, an implicit parent",
            vec![tar_layer(&[file("a/b", b"")])],
            limits(|l| l.metadata_bytes = 769),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "at_metadata_bytes, an implicit parent",
            vec![tar_layer(&[file("a/b", b"")])],
            limits(|l| l.metadata_bytes = 770),
            None,
        ),
        (
            // Charged as each header is read: the second fails before any entry is applied.
            "past_metadata_bytes, attributes over two pax headers",
            vec![two_attribute_headers(&raw_entry(
                b"f",
                EntryType::Regular,
                0,
                b"",
            ))],
            limits(|l| l.metadata_bytes = 653),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "past_metadata_bytes, attributes over two pax headers and no entry",
            vec![two_attribute_headers(b"")],
            limits(|l| l.metadata_bytes = 653),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "posix_acl_not_version_2",
            vec![tar_layer(&[attributed(
                "f",
                &[("system.posix_acl_access", &[1, 0, 0, 0, 1, 0, 6, 0])],
            )])],
            ImageLimits::default(),
            Some(Box::new(invalid("an ACL pandra cannot read"))),
        ),
        (
            "attribute_namespace",
            vec![tar_layer(&[attributed("f", &[("foo.bar", b"v")])])],
            ImageLimits::default(),
            Some(Box::new(invalid("an attribute ext4 cannot hold"))),
        ),
        (
            "past_attribute_room",
            vec![tar_layer(&[attributed(
                "f",
                &[("user.big", &[b'v'; 4041])],
            )])],
            ImageLimits::default(),
            Some(Box::new(invalid("attributes ext4 cannot hold"))),
        ),
        (
            "at_attribute_room",
            vec![tar_layer(&[attributed(
                "f",
                &[("user.big", &[b'v'; 4040])],
            )])],
            ImageLimits::default(),
            None,
        ),
        (
            "past_file_bytes, a whiteout",
            vec![tar_layer(&[file(".wh.a", b"0123")])],
            limits(|l| l.file_bytes = 3),
            Some(Box::new(past(ImageLimit::FileBytes))),
        ),
        (
            "past_path_bytes, a hard link target",
            vec![tar_layer(&[
                file("a", b""),
                hard_link("b", "./././././././././a"),
            ])],
            limits(|l| l.path_bytes = 16),
            Some(Box::new(past(ImageLimit::PathBytes))),
        ),
        (
            "past_metadata_bytes",
            vec![tar_layer(&[file(&a36, b"")]), tar_layer(&[file(&b36, b"")])],
            limits(|l| l.metadata_bytes = 583),
            Some(Box::new(past(ImageLimit::MetadataBytes))),
        ),
        (
            "at_metadata_bytes",
            vec![tar_layer(&[file(&a36, b"")]), tar_layer(&[file(&b36, b"")])],
            limits(|l| l.metadata_bytes = 584),
            None,
        ),
        (
            "past_file_bytes",
            vec![tar_layer(&[file("f", b"0123456789a")])],
            limits(|l| l.file_bytes = 10),
            Some(Box::new(past(ImageLimit::FileBytes))),
        ),
        (
            "at_file_bytes",
            vec![tar_layer(&[file("f", b"0123456789")])],
            limits(|l| l.file_bytes = 10),
            None,
        ),
        (
            "past_content_bytes",
            vec![
                tar_layer(&[file("a", b"123456")]),
                tar_layer(&[file("b", b"123456")]),
            ],
            limits(|l| l.content_bytes = 11),
            Some(Box::new(past(ImageLimit::ContentBytes))),
        ),
        (
            "at_content_bytes",
            vec![
                tar_layer(&[file("a", b"123456")]),
                tar_layer(&[file("b", b"123456")]),
            ],
            limits(|l| l.content_bytes = 12),
            None,
        ),
        (
            "past_decompressed_bytes",
            vec![
                tar_layer(&[file("a", &one_kib)]),
                tar_layer(&[file("b", &one_kib)]),
            ],
            limits(|l| l.decompressed_bytes = 5119),
            Some(Box::new(past(ImageLimit::DecompressedBytes))),
        ),
        (
            "at_decompressed_bytes",
            vec![
                tar_layer(&[file("a", &one_kib)]),
                tar_layer(&[file("b", &one_kib)]),
            ],
            limits(|l| l.decompressed_bytes = 5120),
            None,
        ),
    ];
    for (name, archives, limits, expected) in rows {
        match (read(&archives, &limits), expected) {
            (Ok(_), None) => {}
            (Err(error), Some(matches)) => assert!(matches(&error), "{name}: {error:?}"),
            (Ok(namespace), Some(_)) => panic!("{name}: read {namespace:?}"),
            (Err(error), None) => panic!("{name}: {error:?}"),
        }
    }
}

#[test]
fn diff_id_mismatch() {
    let archive = tar_layer(&[file("a", b"x")]);
    let mut built = build(&[archive]);
    built.files[0].2 = Digest::sha256(b"another archive");
    let result = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    );
    assert!(
        matches!(result, Err(ImageError::DiffIdMismatch { layer: 0, .. })),
        "{result:?}"
    );
}

#[test]
fn truncated_gzip() {
    let archive = tar_layer(&[file("a", &[b'x'; 4096])]);
    let compressed = gzip(&archive);
    let dir = TempDir::new();
    let path = layer_file(dir.path(), "layer", &compressed[..compressed.len() / 2]);
    let built = Built {
        dir,
        files: vec![(path, Compression::Gzip, Digest::sha256(&archive))],
    };
    let result = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    );
    assert!(
        matches!(result, Err(ImageError::Archive { layer: 0, .. })),
        "{result:?}"
    );
}

#[test]
fn cancelled() {
    // An archive with no entry: no entry's check stops it.
    let built = build(&[tar_layer(&[])]);
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = Namespace::read(&built.layers(), &ImageLimits::default(), &cancel);
    assert!(matches!(result, Err(ImageError::Cancelled)), "{result:?}");
}

#[test]
fn extract_file_takes_one_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let built = build(&[tar_layer(&[file("other", b"o"), file("Image", b"kernel")])]);
    let to = built.dir.path().join("Image");
    extract_file(
        &built.layers()[0],
        "Image",
        &to,
        &ImageLimits::default(),
        &CancelToken::new(),
    )
    .expect("the file");
    assert_eq!(fs::read(&to).expect("read"), b"kernel");
    let mode = fs::metadata(&to).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn extract_file_refusals_leave_no_file() {
    let missing = build(&[tar_layer(&[file("other", b"x")])]);
    let not_a_file = build(&[tar_layer(&[symlink("Image", "other"), file("other", b"x")])]);
    let mut wrong_diff_id = build(&[tar_layer(&[file("Image", b"kernel")])]);
    wrong_diff_id.files[0].2 = Digest::sha256(b"another archive");
    let rows: [(&str, &Built, ErrorMatch); 3] = [
        ("extract_file_missing", &missing, |e| {
            matches!(
                e,
                ImageError::EntryInvalid {
                    reason: "the artifact has no such file",
                    ..
                }
            )
        }),
        ("extract_file_missing, a link", &not_a_file, |e| {
            matches!(
                e,
                ImageError::EntryInvalid {
                    reason: "the artifact has no such file",
                    ..
                }
            )
        }),
        ("extract_file_wrong_diff_id", &wrong_diff_id, |e| {
            matches!(e, ImageError::DiffIdMismatch { .. })
        }),
    ];
    for (name, built, matches) in rows {
        let to = built.dir.path().join("Image");
        let result = extract_file(
            &built.layers()[0],
            "Image",
            &to,
            &ImageLimits::default(),
            &CancelToken::new(),
        );
        match result {
            Err(error) => assert!(matches(&error), "{name}: {error:?}"),
            Ok(()) => panic!("{name}: extracted"),
        }
        assert!(!to.exists(), "{name}: no file is left");
    }
}

#[test]
fn extract_file_cancelled_after_the_file_is_created() {
    let dir = TempDir::new();
    let archive = tar_layer(&[file("Image", b"kernel")]);
    let path = dir.path().join("layer");
    let to = dir.path().join("Image");
    let cancel = CancelToken::new();
    let server = fifo_layer(&path, gzip(&archive), to.clone(), {
        let cancel = cancel.clone();
        move || cancel.cancel()
    });
    let layer = Layer {
        path: &path,
        compression: Compression::Gzip,
        diff_id: Digest::sha256(&archive),
    };
    let result = extract_file(&layer, "Image", &to, &ImageLimits::default(), &cancel);
    server.finish();
    assert!(matches!(result, Err(ImageError::Cancelled)), "{result:?}");
    assert!(!to.exists(), "no file is left");
}

#[test]
fn cancelled_while_an_entry_is_read() {
    let dir = TempDir::new();
    let big = vec![b'x'; 256 * 1024];
    let archive = tar_layer(&[file("big", &big)]);
    let path = dir.path().join("layer");
    let status = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .expect("mkfifo can be started");
    assert!(status.success(), "mkfifo failed");
    // Frames of 16 KiB, so the decoder yields each as it arrives: a single-segment frame's
    // window is its whole content, which yields nothing before the end.
    let compressed: Vec<u8> = archive.chunks(16 * 1024).flat_map(zstd_frame).collect();
    let cancel = CancelToken::new();
    let writer = std::thread::spawn({
        let (path, cancel) = (path.clone(), cancel.clone());
        move || {
            use std::io::Write as _;

            let mut fifo = fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("open");
            // The write returns once at most a pipe's 64 KiB is left unread, so the reader is
            // inside the entry, which it cannot finish before the rest arrives, after the
            // cancellation.
            fifo.write_all(&compressed[..230 * 1024])
                .expect("the first part");
            cancel.cancel();
            let _ = fifo.write_all(&compressed[230 * 1024..]);
        }
    });
    let built = Built {
        dir,
        files: vec![(path, Compression::Zstd, Digest::sha256(&archive))],
    };
    let result = Namespace::read(&built.layers(), &ImageLimits::default(), &cancel);
    writer.join().expect("the writer");
    assert!(matches!(result, Err(ImageError::Cancelled)), "{result:?}");
}

#[test]
fn cancelled_while_a_skippable_frame_is_skipped() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    let dir = TempDir::new();
    let archive = tar_layer(&[file("a", b"x")]);
    let payload = 1 << 20;
    let mut compressed = vec![0x50, 0x2A, 0x4D, 0x18];
    compressed.extend_from_slice(&u32::try_from(payload).expect("fits").to_le_bytes());
    compressed.resize(compressed.len() + payload, 0);
    compressed.extend(zstd_frame(&archive));
    let path = dir.path().join("layer");
    let status = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .expect("mkfifo can be started");
    assert!(status.success(), "mkfifo failed");
    let cancel = CancelToken::new();
    let rest_written = Arc::new(AtomicBool::new(false));
    let (done, finished) = mpsc::channel::<()>();
    let writer = std::thread::spawn({
        let (path, cancel, rest_written) =
            (path.clone(), cancel.clone(), Arc::clone(&rest_written));
        move || {
            use std::io::Write as _;

            let mut fifo = fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("open");
            // Once this returns, the reader is inside the skippable frame.
            fifo.write_all(&compressed[..200 * 1024])
                .expect("the first part");
            cancel.cancel();
            // Enough to wake a reader blocked on the pipe; the frame goes on long after it.
            let _ = fifo.write_all(&compressed[200 * 1024..216 * 1024]);
            // A reader that skips without checking waits here for the rest.
            let _ = finished.recv_timeout(Duration::from_secs(10));
            rest_written.store(true, Ordering::SeqCst);
            let _ = fifo.write_all(&compressed[216 * 1024..]);
        }
    });
    let built = Built {
        dir,
        files: vec![(path, Compression::Zstd, Digest::sha256(&archive))],
    };
    let result = Namespace::read(&built.layers(), &ImageLimits::default(), &cancel);
    let stopped_inside_the_frame = !rest_written.load(Ordering::SeqCst);
    let _ = done.send(());
    writer.join().expect("the writer");
    assert!(matches!(result, Err(ImageError::Cancelled)), "{result:?}");
    assert!(
        stopped_inside_the_frame,
        "the skip stopped before the frame's end arrived"
    );
}
