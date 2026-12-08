//! Downloaded archives are checked as a whole before their selected content is used.

use std::io::{Cursor, Write as _};

use flate2::{Compression, write::GzEncoder};
use pandra_package::{
    FileMode, Limits, ListedEntry, ListedKind, Listing, Materialized, PackagePath, Tree,
};
use pandra_project::{
    ArchiveError, ArchiveKind, ArchiveLimits, list_archive, read_download, read_members,
};
use tar::{Builder, EntryType, Header};
use zip::{ZipWriter, write::SimpleFileOptions};

fn entry(builder: &mut Builder<Vec<u8>>, name: &str, kind: EntryType, contents: &[u8]) {
    let mut header = Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(u64::try_from(contents.len()).expect("fixture length fits u64"));
    header.set_mode(0o644);
    header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    if kind.is_symlink() || kind.is_hard_link() {
        header.set_link_name("target").expect("valid target");
    }
    header.set_cksum();
    builder
        .append(&header, contents)
        .expect("append fixture entry");
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut writer = GzEncoder::new(Vec::new(), Compression::default());
    writer.write_all(bytes).expect("write gzip fixture");
    writer.finish().expect("finish gzip fixture")
}

fn read(bytes: &[u8], path: &str, member: Option<&str>) -> Result<Materialized, ArchiveError> {
    read_download(
        bytes,
        path,
        member,
        &ArchiveLimits::default(),
        &Limits::default(),
    )
}

#[test]
fn selects_a_member_directory_and_a_file() {
    let mut builder = Builder::new(Vec::new());
    entry(
        &mut builder,
        "top/skills/review/",
        EntryType::Directory,
        b"",
    );
    entry(
        &mut builder,
        "top/skills/review/SKILL.md",
        EntryType::Regular,
        b"review",
    );
    entry(
        &mut builder,
        "./top/README.md",
        EntryType::Regular,
        b"readme",
    );
    let bytes = gzip(&builder.into_inner().unwrap());
    let mut expected = Tree::new();
    expected
        .insert_file(
            PackagePath::try_new("SKILL.md").unwrap(),
            b"review".to_vec(),
            FileMode::Regular,
        )
        .unwrap();
    assert_eq!(
        read(&bytes, "/repo.TAR.GZ", Some("top/skills/review")).unwrap(),
        Materialized::Dir(expected)
    );
    assert_eq!(
        read(&bytes, "/repo.tgz", Some("top/README.md")).unwrap(),
        Materialized::File(b"readme".to_vec())
    );
    assert!(
        matches!(read(&bytes, "/repo.tgz", Some("skills/review")), Err(ArchiveError::MemberNotFound { member }) if member == "skills/review")
    );

    // The effective path, rather than the short header name, identifies the member.
    let mut builder = Builder::new(Vec::new());
    builder
        .append_pax_extensions([("path", b"top/pax.md".as_slice())])
        .unwrap();
    entry(&mut builder, "short", EntryType::Regular, b"pax");
    let bytes = builder.into_inner().unwrap();
    assert_eq!(
        read(&bytes, "/repo.tar", Some("top/pax.md")).unwrap(),
        Materialized::File(b"pax".to_vec())
    );
}

#[test]
fn rejects_every_unsafe_entry() {
    for (case, entries, offending) in [
        ("absolute", vec![("/abs", EntryType::Regular)], "/abs"),
        ("parent", vec![("a/../b", EntryType::Regular)], "a/../b"),
        (
            "duplicate",
            vec![("a", EntryType::Regular), ("./a", EntryType::Regular)],
            "a",
        ),
        (
            "file ancestor",
            vec![("a", EntryType::Regular), ("a/b", EntryType::Regular)],
            "a/b",
        ),
        (
            "implicit directory",
            vec![("a/b", EntryType::Regular), ("a", EntryType::Regular)],
            "a",
        ),
        ("device", vec![("device", EntryType::Char)], "device"),
        (
            "non-normal segment",
            vec![("a//b", EntryType::Regular)],
            "a//b",
        ),
    ] {
        let mut builder = Builder::new(Vec::new());
        entry(&mut builder, "selected/ok", EntryType::Regular, b"ok");
        for (name, kind) in entries {
            entry(&mut builder, name, kind, b"");
        }
        let bytes = builder.into_inner().unwrap();
        let result = read(&bytes, "/repo.tar", Some("selected"));
        assert!(
            matches!(&result, Err(ArchiveError::Unsafe { entry, .. }) if entry == offending),
            "{case}: {result:?}"
        );
    }
    assert!(matches!(
        read(b"not gzip", "/repo.tgz", None),
        Err(ArchiveError::Invalid { .. })
    ));
    // ZipArchive indexes names, so an identical central-directory name must not disappear.
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("a", SimpleFileOptions::default())
        .unwrap();
    writer
        .start_file("b", SimpleFileOptions::default())
        .unwrap();
    let mut bytes = writer.finish().unwrap().into_inner();
    for index in 0..bytes.len() - 47 {
        if &bytes[index..index + 4] == b"PK\x01\x02" && bytes[index + 46] == b'b' {
            bytes[index + 46] = b'a';
        }
    }
    let result = read(&bytes, "/repo.zip", None);
    assert!(
        matches!(&result, Err(ArchiveError::Unsafe { .. })),
        "zip duplicate: {result:?}"
    );
}

#[test]
fn links_in_the_selection_are_listed() {
    let mut builder = Builder::new(Vec::new());
    entry(&mut builder, "selected/ok", EntryType::Regular, b"ok");
    entry(&mut builder, "outside", EntryType::Symlink, b"");
    let bytes = builder.into_inner().unwrap();
    assert!(matches!(
        read(&bytes, "/repo.tar", Some("selected")),
        Ok(Materialized::Dir(_))
    ));
    assert!(
        matches!(read(&bytes, "/repo.tar", Some("outside")), Err(ArchiveError::SelectedLink { path, target }) if path == "outside" && target == "target")
    );

    let mut builder = Builder::new(Vec::new());
    entry(&mut builder, "selected/b", EntryType::Symlink, b"");
    entry(&mut builder, "selected/a", EntryType::Symlink, b"");
    entry(&mut builder, "outside", EntryType::Symlink, b"");
    let bytes = builder.into_inner().unwrap();
    let error = read(&bytes, "/repo.tar", Some("selected")).unwrap_err();
    assert!(matches!(error, ArchiveError::Links { paths } if paths == ["a", "b"]));

    let mut builder = Builder::new(Vec::new());
    entry(&mut builder, "hard", EntryType::Link, b"");
    let bytes = builder.into_inner().unwrap();
    assert!(
        matches!(read(&bytes, "/repo.tar", None), Err(ArchiveError::Links { paths }) if paths == ["hard"])
    );
}

#[test]
fn github_global_headers_are_skipped() {
    let mut plain = Builder::new(Vec::new());
    entry(&mut plain, "top/file", EntryType::Regular, b"content");
    let mut github = Builder::new(Vec::new());
    entry(
        &mut github,
        "pax_global_header",
        EntryType::XGlobalHeader,
        b"21 comment=commit-id\n",
    );
    entry(&mut github, "top/file", EntryType::Regular, b"content");
    assert_eq!(
        read(&github.into_inner().unwrap(), "/repo.tar", None).unwrap(),
        read(&plain.into_inner().unwrap(), "/repo.tar", None).unwrap()
    );
}

#[test]
fn bombs_stop_at_the_walk_limits() {
    let mut builder = Builder::new(Vec::new());
    entry(
        &mut builder,
        "outside",
        EntryType::Regular,
        &vec![0; 2 * 1024 * 1024],
    );
    let bytes = gzip(&builder.into_inner().unwrap());
    let limits = ArchiveLimits {
        max_walk_bytes: 1024 * 1024,
        ..ArchiveLimits::default()
    };
    assert!(matches!(
        read_download(
            &bytes,
            "/repo.tgz",
            Some("missing"),
            &limits,
            &Limits::default()
        ),
        Err(ArchiveError::TooLarge)
    ));

    let mut builder = Builder::new(Vec::new());
    for index in 0..101 {
        entry(
            &mut builder,
            &format!("file{index}"),
            EntryType::Regular,
            b"",
        );
    }
    let bytes = builder.into_inner().unwrap();
    let limits = ArchiveLimits {
        max_walk_entries: 100,
        ..ArchiveLimits::default()
    };
    assert!(matches!(
        list_archive(&bytes, ArchiveKind::Tar, &limits),
        Err(ArchiveError::TooManyEntries)
    ));
    let mut metadata = Builder::new(Vec::new());
    for _ in 0..3 {
        entry(
            &mut metadata,
            "pax_global_header",
            EntryType::XGlobalHeader,
            b"",
        );
    }
    let result = list_archive(
        &metadata.into_inner().unwrap(),
        ArchiveKind::Tar,
        &ArchiveLimits {
            max_walk_entries: 2,
            ..ArchiveLimits::default()
        },
    );
    assert!(
        matches!(result, Err(ArchiveError::TooManyEntries)),
        "metadata headers: {result:?}"
    );
    // The declared count is rejected before parsing even the first central header.
    let mut zip = vec![0; 22];
    zip[..4].copy_from_slice(b"PK\x05\x06");
    zip[8..10].copy_from_slice(&101u16.to_le_bytes());
    zip[10..12].copy_from_slice(&101u16.to_le_bytes());
    assert!(matches!(
        list_archive(&zip, ArchiveKind::Zip, &limits),
        Err(ArchiveError::TooManyEntries)
    ));
    // The zip reader finds a record as far back as 32 + 4 + 65,536 bytes from the end, followed
    // by any bytes, and its central directory here cannot be read.
    zip.resize(65_572, 0);
    let result = list_archive(&zip, ArchiveKind::Zip, &limits);
    assert!(
        matches!(result, Err(ArchiveError::TooManyEntries)),
        "a record at the reader's furthest position: {result:?}"
    );
    let mut builder = Builder::new(Vec::new());
    for index in 0..70 {
        let path = format!("{index}/{}file", "a/".repeat(1000));
        builder
            .append_pax_extensions([("path", path.as_bytes())])
            .expect("pax path");
        entry(&mut builder, "short", EntryType::Regular, b"");
    }
    let bytes = builder.into_inner().expect("tar");
    let limits = ArchiveLimits::default();
    assert!(matches!(
        list_archive(&bytes, ArchiveKind::Tar, &limits),
        Err(ArchiveError::TooLarge)
    ));
}

#[test]
fn a_record_the_reader_passes_over_does_not_end_the_search() {
    // A record declaring 101 entries, whose comment holds a central header's signature and then
    // a record of one entry whose 4-byte directory is that signature: the reader settles on the
    // later record, and passes it over once any of its fields says otherwise.
    let limits = ArchiveLimits {
        max_walk_entries: 100,
        ..ArchiveLimits::default()
    };
    for (row, field, value, expected) in [
        ("a record the reader settles on", 0, &b"PK"[..], "invalid"),
        ("on another disk", 4, &[1, 0], "entries"),
        ("its directory on another disk", 6, &[1, 0], "entries"),
        ("other entries on this disk", 8, &[2, 0], "entries"),
        ("no entries but a directory", 8, &[0, 0, 0, 0], "entries"),
        (
            "no entries and an offset past the record",
            8,
            &[0, 0, 0, 0, 0, 0, 0, 0, 30, 0, 0, 0],
            "entries",
        ),
        (
            "no central header where its directory starts",
            12,
            &[0; 4],
            "entries",
        ),
        (
            "an offset past where its directory starts",
            16,
            &[23, 0, 0, 0],
            "entries",
        ),
        ("a comment past the end", 20, &[1, 0], "entries"),
    ] {
        let mut stray = vec![0; 22];
        stray[..4].copy_from_slice(b"PK\x05\x06");
        stray[8..10].copy_from_slice(&1u16.to_le_bytes());
        stray[10..12].copy_from_slice(&1u16.to_le_bytes());
        stray[12..16].copy_from_slice(&4u32.to_le_bytes());
        stray[field..field + value.len()].copy_from_slice(value);
        let mut bytes = vec![0; 22];
        bytes[..4].copy_from_slice(b"PK\x05\x06");
        bytes[8..10].copy_from_slice(&101u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&101u16.to_le_bytes());
        bytes[20..22].copy_from_slice(&26u16.to_le_bytes());
        bytes.extend_from_slice(b"PK\x01\x02");
        bytes.extend_from_slice(&stray);
        let got = match list_archive(&bytes, ArchiveKind::Zip, &limits) {
            Err(ArchiveError::TooManyEntries) => "entries",
            Err(ArchiveError::Invalid { .. }) => "invalid",
            other => panic!("{row}: {other:?}"),
        };
        assert_eq!(got, expected, "{row}");
    }
}

#[test]
fn a_stored_footer_before_the_archive_record_is_not_read() {
    // A stored member that is itself a zip archive ends in an end of central directory record
    // which the reader never reaches, since the outer archive's record comes after it.
    for (row, count) in [("over the entry limit", 101u16), ("zip64", u16::MAX)] {
        let mut footer = vec![0; 22];
        footer[..4].copy_from_slice(b"PK\x05\x06");
        footer[8..10].copy_from_slice(&count.to_le_bytes());
        footer[10..12].copy_from_slice(&count.to_le_bytes());
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "inner.zip",
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&footer).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let limits = ArchiveLimits {
            max_walk_entries: 100,
            ..ArchiveLimits::default()
        };
        assert_eq!(
            list_archive(&bytes, ArchiveKind::Zip, &limits).expect(row),
            Listing {
                entries: vec![ListedEntry {
                    path: "inner.zip".into(),
                    kind: ListedKind::File
                }]
            },
            "{row}"
        );
    }
}

#[test]
fn zip_entries_are_read() {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            "bin/run",
            SimpleFileOptions::default().unix_permissions(0o755),
        )
        .unwrap();
    writer.write_all(b"run").unwrap();
    writer
        .add_symlink("outside", "bin/run", SimpleFileOptions::default())
        .unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let Materialized::Dir(tree) = read(&bytes, "/repo.zip", Some("bin")).unwrap() else {
        panic!("expected a directory");
    };
    assert_eq!(tree.file("run").unwrap().mode(), FileMode::Executable);
    assert_eq!(
        list_archive(&bytes, ArchiveKind::Zip, &ArchiveLimits::default()).unwrap(),
        Listing {
            entries: vec![
                ListedEntry {
                    path: "bin".into(),
                    kind: ListedKind::Dir
                },
                ListedEntry {
                    path: "bin/run".into(),
                    kind: ListedKind::File
                },
                ListedEntry {
                    path: "outside".into(),
                    kind: ListedKind::Link
                },
            ]
        }
    );
}

#[test]
fn single_files_are_downloads() {
    assert_eq!(
        read(b"prompt", "/prompt.md", None).unwrap(),
        Materialized::File(b"prompt".to_vec())
    );
    assert!(matches!(
        read(b"prompt", "/prompt.md", Some("x")),
        Err(ArchiveError::MemberWithFile)
    ));
}

#[test]
fn long_names_are_refused_before_registration() {
    for (name, kind, body) in [
        ("GNU long name", EntryType::GNULongName, "a".repeat(4097)),
        (
            "deep pax name",
            EntryType::XHeader,
            format!("92013 path={}f\n", "a/".repeat(46_000)),
        ),
    ] {
        let mut builder = Builder::new(Vec::new());
        for (path, kind, contents) in [
            ("", kind, body.as_bytes()),
            ("short", EntryType::new(0), b"x".as_slice()),
        ] {
            let mut header = Header::new_ustar();
            header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_entry_type(kind);
            header.set_size(u64::try_from(contents.len()).expect("fixture length fits u64"));
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, contents).expect("tar entry");
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder
            .write_all(&builder.into_inner().expect("tar"))
            .expect("gzip");
        let bytes = encoder.finish().expect("gzip");
        let result = list_archive(&bytes, ArchiveKind::TarGz, &ArchiveLimits::default());
        assert!(
            matches!(result, Err(ArchiveError::Unsafe { .. })),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn selected_content_stays_within_limits() {
    for (name, files, limits, expected) in [
        (
            "bytes",
            vec![("selected/a", b"12345678901".as_slice())],
            Limits {
                max_bytes: 10,
                ..Limits::default()
            },
            "bytes",
        ),
        (
            "entries",
            vec![
                ("selected/a", b"".as_slice()),
                ("selected/b", b""),
                ("selected/c", b""),
            ],
            Limits {
                max_entries: 2,
                ..Limits::default()
            },
            "entries",
        ),
    ] {
        let mut builder = Builder::new(Vec::new());
        for (path, bytes) in files {
            entry(&mut builder, path, EntryType::Regular, bytes);
        }
        let result = read_download(
            &builder.into_inner().expect("tar"),
            "/repo.tar",
            Some("selected"),
            &ArchiveLimits::default(),
            &limits,
        );
        let actual = match result {
            Err(ArchiveError::TooLarge) => "bytes",
            Err(ArchiveError::TooManyEntries) => "entries",
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(actual, expected, "{name}");
    }
}

#[test]
fn members_share_the_content_budget() {
    for (name, content, expected) in [
        (
            "independent bytes",
            Limits {
                max_bytes: 6,
                ..Limits::default()
            },
            "ok",
        ),
        (
            "bytes",
            Limits {
                max_bytes: 3,
                ..Limits::default()
            },
            "bytes",
        ),
        (
            "entries",
            Limits {
                max_entries: 1,
                ..Limits::default()
            },
            "entries",
        ),
    ] {
        let mut builder = Builder::new(Vec::new());
        entry(&mut builder, "a/first", EntryType::Regular, b"12");
        entry(&mut builder, "b/file", EntryType::Regular, b"ok");
        entry(&mut builder, "a/second", EntryType::Regular, b"34");
        entry(&mut builder, "a/third", EntryType::Regular, b"56");
        let results = read_members(
            &builder.into_inner().expect("tar"),
            "/repo.tar",
            &["a".into(), "b".into()],
            &ArchiveLimits::default(),
            &content,
        )
        .expect("member limits do not fail the archive");
        let actual = match &results[0] {
            Ok(Materialized::Dir(_)) => "ok",
            Err(ArchiveError::TooLarge) => "bytes",
            Err(ArchiveError::TooManyEntries) => "entries",
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(actual, expected, "{name}");
        let mut expected = Tree::new();
        expected
            .insert_file(
                PackagePath::try_new("file").unwrap(),
                b"ok".to_vec(),
                FileMode::Regular,
            )
            .unwrap();
        assert_eq!(
            results[1].as_ref().unwrap(),
            &Materialized::Dir(expected),
            "{name}"
        );
    }
}

#[test]
fn overlapping_members_are_refused() {
    for members in [
        vec!["a".into(), "a/file".into()],
        vec!["a/file".into(), "a".into()],
        vec![String::new(), "a".into()],
        vec!["a".into(), "a".into()],
    ] {
        let mut builder = Builder::new(Vec::new());
        entry(&mut builder, "a/file", EntryType::Regular, b"ok");
        assert!(
            matches!(
                read_members(
                    &builder.into_inner().unwrap(),
                    "/repo.tar",
                    &members,
                    &ArchiveLimits::default(),
                    &Limits::default()
                ),
                Err(ArchiveError::Invalid { .. })
            ),
            "{members:?}"
        );
    }
}

#[test]
fn pax_size_keeps_the_outer_walk_aligned() {
    let mut builder = Builder::new(Vec::new());
    builder
        .append_pax_extensions([("size", b"3".as_slice())])
        .unwrap();
    entry(&mut builder, "first", EntryType::Regular, b"one");
    entry(&mut builder, "second", EntryType::Regular, b"two");
    let mut bytes = builder.into_inner().unwrap();
    let header = Header::from_byte_slice(&bytes[1024..1536]);
    let mut header = header.clone();
    header.set_size(0);
    header.set_cksum();
    bytes[1024..1536].copy_from_slice(header.as_bytes());
    let results = read_members(
        &bytes,
        "/repo.tar",
        &["first".into(), "second".into()],
        &ArchiveLimits::default(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(
        results[0].as_ref().unwrap(),
        &Materialized::File(b"one".to_vec())
    );
    assert_eq!(
        results[1].as_ref().unwrap(),
        &Materialized::File(b"two".to_vec())
    );
}

#[test]
fn a_members_links_do_not_fail_its_sibling() {
    let mut builder = Builder::new(Vec::new());
    entry(&mut builder, "a/link", EntryType::Symlink, b"");
    entry(&mut builder, "b/file", EntryType::Regular, b"ok");
    let results = read_members(
        &builder.into_inner().expect("tar"),
        "/repo.tar",
        &["a".into(), "b".into()],
        &ArchiveLimits::default(),
        &Limits::default(),
    )
    .expect("safe archive");
    assert!(matches!(&results[0], Err(ArchiveError::Links { paths }) if paths == &["link"]));
    assert!(matches!(&results[1], Ok(Materialized::Dir(tree)) if tree.file("file").is_some()));
}

#[test]
fn reads_many_one_file_members_in_one_call() {
    let members: Vec<String> = (0..20_000)
        .map(|index| format!("skills/skill-{index}"))
        .collect();
    let mut builder = Builder::new(Vec::new());
    for member in &members {
        entry(
            &mut builder,
            &format!("{member}/SKILL.md"),
            EntryType::Regular,
            b"review",
        );
    }
    let bytes = builder.into_inner().unwrap();
    let results = read_members(
        &bytes,
        "/repo.tar",
        &members,
        &ArchiveLimits::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut expected = Tree::new();
    expected
        .insert_file(
            PackagePath::try_new("SKILL.md").unwrap(),
            b"review".to_vec(),
            FileMode::Regular,
        )
        .unwrap();
    assert_eq!(results.len(), 20_000);
    for result in results {
        assert_eq!(result.unwrap(), Materialized::Dir(expected.clone()));
    }
}
