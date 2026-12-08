//! The invalid archives, OCI artifacts, and package files: entries, names, headers, and paths.

use pandra_package::{
    ArchiveError, Digest, FileMode, LayoutError, Limits, Node, OciArtifact, OciError, Package,
    PathProblem, PaxProblem, Tree, TreeError, write_package_file,
};
use serde_json::{Value, json};

use super::{Case, MINIMAL, Pair, archive_error, jcs, manifest, not_canonical, tree_error};
use crate::conformance::{Input, Rejection, package_path};
use crate::raw_tar::{BLOCK, NAME_LEN, RawEntry, write_headers};

/// The entries of the canonical archive of `tree`, in the canonical order.
fn raw_entries(tree: &Tree) -> Vec<RawEntry> {
    let mut entries: Vec<RawEntry> = tree
        .iter()
        .map(|(path, node)| match node {
            Node::Directory => RawEntry {
                name: format!("{path}/").into_bytes(),
                typeflag: b'5',
                mode: 0o755,
                link: Vec::new(),
                data: Vec::new(),
            },
            Node::File(file) => RawEntry {
                name: path.as_str().as_bytes().to_vec(),
                typeflag: b'0',
                mode: if file.mode() == FileMode::Executable {
                    0o755
                } else {
                    0o644
                },
                link: Vec::new(),
                data: file.contents().to_vec(),
            },
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

/// The headers that store `entries`, in the given order: each entry, preceded by a PAX `path`
/// header when its name is longer than 100 bytes.
fn with_pax(entries: &[RawEntry]) -> Vec<RawEntry> {
    let mut headers = Vec::new();
    for entry in entries {
        if entry.name.len() > NAME_LEN {
            let rest = b" path=".len() + entry.name.len() + 1;
            // The record's length counts its own digits.
            let digits = (1..=usize::MAX.to_string().len())
                .find(|d| (rest + d).to_string().len() == *d)
                .expect("a length exists");
            let mut record = format!("{} path=", rest + digits).into_bytes();
            record.extend_from_slice(&entry.name);
            record.push(b'\n');
            headers.push(RawEntry {
                name: b"PaxHeader".to_vec(),
                typeflag: b'x',
                mode: 0o644,
                link: Vec::new(),
                data: record,
            });
        }
        headers.push(entry.clone());
    }
    headers
}

/// The canonical archive of `tree`, and the archive of its headers, PAX headers included, after
/// `change`.
fn rewritten(tree: &Tree, change: impl FnOnce(&mut Vec<RawEntry>)) -> (Vec<u8>, Vec<u8>) {
    let mut headers = with_pax(&raw_entries(tree));
    let canonical = write_headers(&headers);
    assert!(
        canonical == tree.to_archive(),
        "the generator writes canonical archives"
    );
    change(&mut headers);
    (canonical, write_headers(&headers))
}

/// [`rewritten`] as package content archives.
pub(super) fn archives(tree: &Tree, change: impl FnOnce(&mut Vec<RawEntry>)) -> Pair {
    let (accepted, rejected) = rewritten(tree, change);
    Pair {
        accepted: Input::Archive(accepted),
        rejected: Input::Archive(rejected),
    }
}

/// The canonical archive of `tree`, and the archive with the entry `from` stored as `to`, sorted
/// again, with the PAX header its new name needs.
pub(super) fn renamed(tree: &Tree, from: &str, to: &str) -> Pair {
    let mut entries = raw_entries(tree);
    entry(&mut entries, from).name = to.as_bytes().to_vec();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    archives(tree, |headers| *headers = with_pax(&entries))
}

/// The minimal package with a `LICENSE`, and the same with `LICENSE` stored as `to`.
fn license_renamed(to: &str) -> Pair {
    renamed(
        &minimal_with(&[("LICENSE", b"MIT License\n")]),
        "LICENSE",
        to,
    )
}

/// The skill `review` with the file `name` of `contents`, and the same with that file stored under
/// the skill as `to`.
fn skill_file_renamed(name: &str, contents: &[u8], to: &str) -> Pair {
    renamed(
        &with_skill("review", &[(name, contents)]),
        &format!("skills/review/{name}"),
        &format!("skills/review/{to}"),
    )
}

/// The canonical archive of `tree`, and the same bytes after `change`.
fn bytes(tree: &Tree, change: fn(&mut Vec<u8>)) -> Pair {
    let canonical = tree.to_archive();
    let mut changed = canonical.clone();
    change(&mut changed);
    Pair {
        accepted: Input::Archive(canonical),
        rejected: Input::Archive(changed),
    }
}

/// The entry `name`.
pub(super) fn entry<'a>(entries: &'a mut [RawEntry], name: &str) -> &'a mut RawEntry {
    entries
        .iter_mut()
        .find(|entry| entry.name == name.as_bytes())
        .unwrap_or_else(|| panic!("no entry {name}"))
}

/// A tree of regular files.
fn tree(files: &[(&str, &[u8])]) -> Tree {
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(package_path(path), contents.to_vec(), FileMode::Regular)
            .unwrap_or_else(|e| panic!("{e}"));
    }
    tree
}

/// The canonical archive of a tree of regular files.
pub(super) fn archive_of(files: &[(&str, &[u8])]) -> Input {
    Input::Archive(tree(files).to_archive())
}

/// The minimal package with `files` added.
pub(super) fn minimal_with(files: &[(&str, &[u8])]) -> Tree {
    tree(&[&[("agent.json", MINIMAL)][..], files].concat())
}

/// The minimal package with the skill `name`, whose directory holds its `SKILL.md` and `files`,
/// given by their paths inside it.
fn with_skill(name: &str, files: &[(&str, &[u8])]) -> Tree {
    let agent = jcs(&manifest(&json!({"skills": [name]})));
    let skill_md = format!("---\nname: {name}\ndescription: Holds the files of a case\n---\n");
    let mut tree = tree(&[("agent.json", &agent)]);
    let files = [("SKILL.md", skill_md.as_bytes())]
        .into_iter()
        .chain(files.iter().copied());
    for (path, contents) in files {
        let path = package_path(&format!("skills/{name}/{path}"));
        tree.insert_file(path, contents.to_vec(), FileMode::Regular)
            .unwrap_or_else(|e| panic!("{e}"));
    }
    tree
}

pub(super) fn entry_cases() -> Vec<Case> {
    vec![
        Case {
            name: "symlink",
            rule: "2 regular files and directories only",
            generate: || {
                // In a skill directory, where any regular file may be.
                archives(&with_skill("review", &[("link", b"")]), |entries| {
                    let link = entry(entries, "skills/review/link");
                    link.typeflag = b'2';
                    link.link = b"SKILL.md".to_vec();
                })
            },
            expect: |r| {
                archive_error(r, |e| {
                    matches!(e, ArchiveError::EntryType { path, typeflag: b'2' }
                        if path == "skills/review/link")
                })
            },
        },
        Case {
            name: "hard-link",
            rule: "2 no hard links",
            generate: || {
                // In a skill directory, where any regular file may be.
                archives(&with_skill("review", &[("link", b"")]), |entries| {
                    let link = entry(entries, "skills/review/link");
                    link.typeflag = b'1';
                    link.link = b"skills/review/SKILL.md".to_vec();
                })
            },
            expect: |r| {
                archive_error(r, |e| {
                    matches!(e, ArchiveError::EntryType { path, typeflag: b'1' }
                        if path == "skills/review/link")
                })
            },
        },
        Case {
            name: "duplicate-entry",
            rule: "2 unique paths",
            generate: || {
                archives(&minimal_with(&[("LICENSE", b"MIT License\n")]), |entries| {
                    let license = entries
                        .iter()
                        .position(|e| e.name == b"LICENSE")
                        .expect("LICENSE");
                    entries.insert(license + 1, entries[license].clone());
                })
            },
            expect: |r| {
                tree_error(
                    r,
                    |e| matches!(e, TreeError::Duplicate { path } if path == "LICENSE"),
                )
            },
        },
    ]
}

/// A license file whose name is longer than 100 bytes, so that the archive stores it with a PAX
/// `path` header.
const LONG_LICENSE: &str = concat!(
    "LICENSE-LicenseRef-acme-internal-license-for-tools-",
    "that-acme-builds-and-uses-only-inside-its-own-network.txt",
);

pub(super) fn long_name_cases() -> Vec<Case> {
    vec![
        Case {
            name: "gnu-long-name",
            rule: "2 no other entry types",
            generate: || {
                assert!(LONG_LICENSE.len() > NAME_LEN, "the path needs a long name");
                archives(
                    &minimal_with(&[(LONG_LICENSE, b"Licensed to Acme only\n")]),
                    |headers| {
                        // GNU tar's long-name entry in place of the PAX header.
                        let long_name = entry(headers, "PaxHeader");
                        long_name.name = b"././@LongLink".to_vec();
                        long_name.typeflag = b'L';
                        long_name.data = [LONG_LICENSE.as_bytes(), b"\0"].concat();
                    },
                )
            },
            expect: |r| {
                archive_error(r, |e| {
                    matches!(e, ArchiveError::EntryType { path, typeflag: b'L' }
                        if path == "././@LongLink")
                })
            },
        },
        Case {
            name: "pax-other-record",
            rule: "8 one PAX path record",
            generate: || {
                archives(
                    &minimal_with(&[(LONG_LICENSE, b"Licensed to Acme only\n")]),
                    |headers| {
                        entry(headers, "PaxHeader")
                            .data
                            .extend_from_slice(b"11 mtime=0\n");
                    },
                )
            },
            expect: |r| {
                archive_error(r, |e| {
                    matches!(
                        e,
                        ArchiveError::Pax {
                            offset: 0,
                            reason: PaxProblem::NotOnePathRecord
                        }
                    )
                })
            },
        },
    ]
}

pub(super) fn header_cases() -> Vec<Case> {
    vec![
        Case {
            name: "bad-checksum",
            rule: "8 header checksum",
            generate: || {
                // The last digit of the checksum of the header of `agent.json`.
                bytes(&minimal_with(&[]), |archive| {
                    archive[154] = if archive[154] == b'0' { b'1' } else { b'0' };
                })
            },
            expect: |r| archive_error(r, |e| matches!(e, ArchiveError::Checksum { offset: 0 })),
        },
        Case {
            name: "trailing-data",
            rule: "8 byte-identical canonical archive",
            generate: || {
                // tar pads archives to whole records with zero blocks.
                bytes(&minimal_with(&[]), |archive| {
                    archive.extend_from_slice(&[0; BLOCK]);
                })
            },
            expect: |r| not_canonical(r, 4 * BLOCK),
        },
    ]
}

pub(super) fn archive_cases() -> Vec<Case> {
    vec![
        Case {
            name: "missing-ancestor",
            rule: "8 every ancestor has an entry",
            generate: || {
                archives(&with_skill("review", &[]), |entries| {
                    entries.retain(|e| e.name != b"skills/");
                })
            },
            // The entry after `agent.json`, a header and one block of data.
            expect: |r| not_canonical(r, 2 * BLOCK),
        },
        Case {
            name: "wrong-order",
            rule: "8 entries sorted by stored name",
            generate: || {
                // The order of paths, which puts `a/` before `a-b`, instead of the order of
                // stored names, `a-b`, `a/`, `a/c`.
                archives(
                    &with_skill("order", &[("a-b", b"a-b\n"), ("a/c", b"a/c\n")]),
                    |entries| {
                        entries
                            .sort_by(|a, b| a.name.trim_suffix(b"/").cmp(b.name.trim_suffix(b"/")));
                    },
                )
            },
            // After `agent.json`, `skills/`, `skills/order/`, and `SKILL.md`, which fill six
            // blocks, the name of the next entry differs after `skills/order/a`.
            expect: |r| not_canonical(r, 6 * BLOCK + "skills/order/a".len()),
        },
        Case {
            name: "nonzero-padding",
            rule: "8 zero padding",
            generate: || {
                assert!(
                    MINIMAL.len() < BLOCK,
                    "agent.json is padded within its first block"
                );
                bytes(&minimal_with(&[]), |archive| archive[2 * BLOCK - 1] = 1)
            },
            expect: |r| not_canonical(r, 1023),
        },
    ]
}

/// Matches an archive entry whose path breaks `rule`, a rule of section 2.
fn path_error(r: &Rejection, rule: PathProblem) -> bool {
    tree_error(
        r,
        |e| matches!(e, TreeError::Path(error) if error.problem == rule),
    )
}

pub(super) fn escape_cases() -> Vec<Case> {
    vec![
        Case {
            name: "dot-dot-path",
            rule: "2 no . or .. segments",
            generate: || license_renamed("../LICENSE"),
            expect: |r| path_error(r, PathProblem::DotSegment),
        },
        Case {
            name: "absolute-path",
            rule: "2 relative paths",
            generate: || license_renamed("/LICENSE"),
            expect: |r| path_error(r, PathProblem::Absolute),
        },
        Case {
            name: "windows-path",
            rule: "2 no \\ or : in segments",
            generate: || {
                // One segment, in a skill directory where any file name is allowed, that Windows
                // reads as three steps up from `skills/review` and so out of the package.
                skill_file_renamed("outside", b"outside\n", "..\\..\\..\\outside")
            },
            expect: |r| path_error(r, PathProblem::ReservedCharacter { character: '\\' }),
        },
        Case {
            name: "control-character-path",
            rule: "2 no control characters",
            generate: || {
                // The escape sequence that clears a terminal.
                license_renamed("LICENSE\u{1B}[2J")
            },
            expect: |r| {
                let code_point = '\u{1B}';
                path_error(r, PathProblem::ControlCharacter { code_point })
            },
        },
    ]
}

/// The path, inside the skill `review`, of 16 nested directories of 254 bytes and the file
/// `name`: 4,094 bytes and `name` once `skills/review/` is added.
fn deep_path(name: &str) -> String {
    format!("{}{name}", format!("{}/", "a".repeat(254)).repeat(16))
}

/// The most bytes in a package path.
pub(super) const MAX_PATH_BYTES: usize = 4096;

pub(super) fn segment_cases() -> Vec<Case> {
    vec![
        Case {
            name: "device-name-path",
            rule: "2 no Windows device names",
            generate: || {
                // In a skill directory, where any file name may be. Windows drops the space
                // before the extension and opens the device NUL.
                skill_file_renamed("notes.txt", b"notes\n", "NUL .txt")
            },
            expect: |r| path_error(r, PathProblem::DeviceName),
        },
        Case {
            name: "trailing-dot-path",
            rule: "2 no segment ending in . or a space",
            generate: || license_renamed("LICENSE."),
            expect: |r| path_error(r, PathProblem::TrailingDotOrSpace),
        },
        Case {
            name: "empty-segment-path",
            rule: "2 no empty segments",
            generate: || skill_file_renamed("notes.txt", b"notes\n", "/notes.txt"),
            expect: |r| path_error(r, PathProblem::EmptySegment),
        },
        Case {
            name: "non-utf8-path",
            rule: "2 UTF-8 paths",
            generate: || {
                archives(&minimal_with(&[("NOTICE-a", b"notes\n")]), |entries| {
                    entry(entries, "NOTICE-a").name = b"NOTICE-\xff".to_vec();
                    entries.sort_by(|a, b| a.name.cmp(&b.name));
                })
            },
            expect: |r| {
                tree_error(r, |e| {
                    matches!(e, TreeError::NonUtf8Name { parent, name }
                        if parent.is_empty() && name == "NOTICE-\u{FFFD}")
                })
            },
        },
    ]
}

pub(super) fn path_cases() -> Vec<Case> {
    vec![
        Case {
            name: "path-too-long",
            rule: "2 paths of at most 4,096 bytes",
            generate: || {
                let longest = format!("skills/review/{}", deep_path("ab"));
                assert_eq!(longest.len(), MAX_PATH_BYTES, "the longest path");
                skill_file_renamed(&deep_path("ab"), b"4,096 bytes\n", &deep_path("abc"))
            },
            expect: |r| path_error(r, PathProblem::TooLong),
        },
        Case {
            name: "case-collision",
            rule: "2 unique paths after case folding",
            generate: || {
                renamed(
                    &minimal_with(&[("LICENSE.md", b"License\n"), ("LICENSE.txt", b"license\n")]),
                    "LICENSE.txt",
                    "LICENSE.MD",
                )
            },
            expect: |r| {
                tree_error(r, |e| {
                    matches!(e, TreeError::CaseCollision { path, existing }
                        if path == "LICENSE.md" && existing == "LICENSE.MD")
                })
            },
        },
        Case {
            name: "non-nfc-path",
            rule: "2 Normalization Form C",
            generate: || {
                let tree = minimal_with(&[("NOTICE-caf\u{E9}", b"menu\n")]);
                renamed(&tree, "NOTICE-caf\u{E9}", "NOTICE-cafe\u{301}")
            },
            expect: |r| path_error(r, PathProblem::NotNfc),
        },
        Case {
            name: "unassigned-code-point",
            rule: "2 code points with an Age",
            generate: || {
                let tree = minimal_with(&[("NOTICE-\u{377}", b"notes\n")]);
                renamed(&tree, "NOTICE-\u{377}", "NOTICE-\u{378}")
            },
            expect: |r| {
                let code_point = '\u{378}';
                path_error(r, PathProblem::Unassigned { code_point })
            },
        },
        Case {
            name: "path-segment-too-long",
            rule: "2 segments of at most 255 bytes",
            generate: || {
                let longest = format!("LICENSE-{}", "a".repeat(247));
                renamed(
                    &minimal_with(&[(&longest, b"255 bytes\n")]),
                    &longest,
                    &format!("{longest}a"),
                )
            },
            expect: |r| path_error(r, PathProblem::SegmentTooLong),
        },
    ]
}

/// The OCI artifact of the minimal package.
fn minimal_oci() -> OciArtifact {
    Package::from_tree(minimal_with(&[]))
        .expect("the minimal package")
        .to_oci()
}

/// The OCI artifact of the minimal package, and the same with its manifest and layer after
/// `change`.
fn oci_artifacts(change: fn(&mut Value, &mut Vec<u8>)) -> Pair {
    let artifact = minimal_oci();
    let mut manifest: Value = serde_json::from_slice(artifact.manifest_bytes()).expect("JSON");
    let mut layer = artifact.layer().to_vec();
    change(&mut manifest, &mut layer);
    Pair {
        accepted: Input::Oci {
            manifest: artifact.manifest_bytes().to_vec(),
            config: artifact.config().to_vec(),
            layer: artifact.layer().to_vec(),
        },
        rejected: Input::Oci {
            manifest: jcs(&manifest),
            config: artifact.config().to_vec(),
            layer,
        },
    }
}

/// The package file of the minimal package written with `tag`, and the package file of its
/// entries after `change`.
fn package_files(tag: Option<&str>, change: fn(&mut Vec<RawEntry>)) -> Pair {
    let canonical = write_package_file(&minimal_oci(), tag).expect("a valid tag");
    let tree = Tree::from_archive(&canonical, &Limits::default()).expect("canonical");
    let (accepted, rejected) = rewritten(&tree, change);
    Pair {
        accepted: Input::PackageFile(accepted),
        rejected: Input::PackageFile(rejected),
    }
}

pub(super) fn oci_cases() -> Vec<Case> {
    vec![
        Case {
            name: "config-differs",
            rule: "9 config equals agent.json",
            generate: || {
                let artifact = minimal_oci();
                // A valid manifest other than the layer's, with a matching descriptor, and an
                // annotation-free change so that the OCI manifest is otherwise the derived one.
                let config = jcs(&manifest(&json!({"homepage": "https://acme.example"})));
                let mut oci: Value =
                    serde_json::from_slice(artifact.manifest_bytes()).expect("JSON");
                oci["config"]["digest"] = json!(Digest::sha256(&config).to_string());
                oci["config"]["size"] = json!(config.len());
                Pair {
                    accepted: Input::Oci {
                        manifest: artifact.manifest_bytes().to_vec(),
                        config: artifact.config().to_vec(),
                        layer: artifact.layer().to_vec(),
                    },
                    rejected: Input::Oci {
                        manifest: jcs(&oci),
                        config,
                        layer: artifact.layer().to_vec(),
                    },
                }
            },
            expect: |r| matches!(r, Rejection::Oci(OciError::ConfigDiffers)),
        },
        Case {
            name: "oci-layer-digest-mismatch",
            rule: "9 blobs match their descriptors",
            generate: || {
                oci_artifacts(|_, layer| {
                    // A byte of the end blocks, so that the layer keeps its size.
                    *layer.last_mut().expect("a layer") = 1;
                })
            },
            expect: |r| {
                matches!(
                    r,
                    Rejection::Oci(OciError::DigestMismatch { blob: "layer" })
                )
            },
        },
        Case {
            name: "oci-annotation-not-derived",
            rule: "9 annotations derived from the manifest",
            generate: || {
                oci_artifacts(|manifest, _| {
                    // The annotation section 9 names as one a producer must not set.
                    manifest["annotations"]["org.opencontainers.image.created"] =
                        json!("2026-11-08T00:00:00Z");
                })
            },
            expect: |r| matches!(r, Rejection::Oci(OciError::NotDerived)),
        },
    ]
}

pub(super) fn package_file_cases() -> Vec<Case> {
    vec![
        Case {
            name: "package-file-executable-entry",
            rule: "10 files 0644",
            generate: || {
                // Seven entries, as the layout has, so that the entry limit does not fire.
                package_files(None, |entries| entry(entries, "oci-layout").mode = 0o755)
            },
            expect: |r| matches!(r, Rejection::Layout(LayoutError::NotCanonical)),
        },
        Case {
            name: "package-file-bad-tag",
            rule: "10 the tag is an OCI tag",
            generate: || {
                package_files(Some("1.0.0"), |entries| {
                    let index = entry(entries, "index.json");
                    let text = String::from_utf8(index.data.clone()).expect("UTF-8");
                    index.data = text.replace(r#""1.0.0""#, r#""-1.0.0""#).into_bytes();
                })
            },
            expect: |r| matches!(r, Rejection::Layout(LayoutError::Tag { tag }) if tag == "-1.0.0"),
        },
        Case {
            name: "package-file-eighth-entry",
            rule: "10 exactly seven entries",
            generate: || {
                let artifact = minimal_oci();
                let canonical = write_package_file(&artifact, None).expect("no tag");
                // `docker save` writes a `manifest.json` next to `index.json`.
                let mut tree =
                    Tree::from_archive(&canonical, &Limits::default()).expect("canonical");
                tree.insert_file(
                    package_path("manifest.json"),
                    b"[]".to_vec(),
                    FileMode::Regular,
                )
                .expect("a new path");
                Pair {
                    accepted: Input::PackageFile(canonical),
                    rejected: Input::PackageFile(tree.to_archive()),
                }
            },
            expect: |r| {
                matches!(
                    r,
                    Rejection::Layout(LayoutError::Archive(ArchiveError::TooManyEntries))
                )
            },
        },
    ]
}
