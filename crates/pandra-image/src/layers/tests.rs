use std::fmt::Write as _;
use std::path::PathBuf;

use pandra_test_support::{
    LayerEntry, LayerKind, TempDir, fifo_layer, gzip, layer_file, pax_record, tar_layer, zstd_frame,
};
use tar::{EntryType, Header};

use super::read::len64;
use super::*;

/// Layers written to files, each with the `diff_id` of its archive.
struct Built {
    dir: TempDir,
    files: Vec<(PathBuf, Compression, Digest)>,
}

impl Built {
    fn layers(&self) -> Vec<Layer<'_>> {
        self.files
            .iter()
            .map(|(path, compression, diff_id)| Layer {
                path,
                compression: *compression,
                diff_id: *diff_id,
            })
            .collect()
    }
}

/// Each archive gzipped into a file of its own.
fn build(archives: &[Vec<u8>]) -> Built {
    let dir = TempDir::new();
    let files = archives
        .iter()
        .enumerate()
        .map(|(index, archive)| {
            let path = layer_file(dir.path(), &format!("layer{index}"), &gzip(archive));
            (path, Compression::Gzip, Digest::sha256(archive))
        })
        .collect();
    Built { dir, files }
}

fn read(archives: &[Vec<u8>], limits: &ImageLimits) -> Result<Namespace, ImageError> {
    let built = build(archives);
    Namespace::read(&built.layers(), limits, &CancelToken::new())
}

/// Records what pass 2 gives, in order.
#[derive(Default)]
struct Recorder {
    contents: Vec<(NodeId, Vec<u8>)>,
}

impl EntrySink for Recorder {
    fn content(&mut self, node: NodeId, content: &mut dyn Read) -> Result<(), ImageError> {
        let mut bytes = Vec::new();
        content.read_to_end(&mut bytes).expect("read the content");
        self.contents.push((node, bytes));
        Ok(())
    }
}

/// The survivors of `built`, one line each, with the content pass 2 gave each file; and checks
/// that pass 2 gave the files in the order `entries` lists them.
fn survivors(namespace: &Namespace, built: &Built) -> Vec<String> {
    let mut recorder = Recorder::default();
    namespace
        .fill(&built.layers(), &mut recorder, &CancelToken::new())
        .expect("pass 2");
    let content: HashMap<NodeId, Vec<u8>> = recorder.contents.iter().cloned().collect();
    let mut paths: HashMap<NodeId, String> = HashMap::new();
    let mut files = Vec::new();
    let mut lines = Vec::new();
    for entry in namespace.entries() {
        let path = match paths.get(&entry.parent) {
            Some(parent) => format!("{parent}/{}", entry.name),
            None => entry.name.to_owned(),
        };
        let Metadata { mode, uid, gid, .. } = entry.meta;
        let detail = match &entry.kind {
            EntryKind::Directory => {
                paths.insert(entry.node, path.clone());
                format!("d {path} {mode:04o} {uid}:{gid}")
            }
            EntryKind::File { size } => {
                files.push(entry.node);
                let bytes = &content[&entry.node];
                assert_eq!(len64(bytes.len()), *size, "{path}: the size entries gave");
                format!("f {path} {mode:04o} {uid}:{gid} ={}", bytes.escape_ascii())
            }
            EntryKind::Symlink { target } => format!("l {path} {mode:04o} {uid}:{gid} -> {target}"),
            EntryKind::CharDevice { major, minor } => {
                format!("c {path} {mode:04o} {uid}:{gid} {major},{minor}")
            }
            EntryKind::BlockDevice { major, minor } => {
                format!("b {path} {mode:04o} {uid}:{gid} {major},{minor}")
            }
            EntryKind::Fifo => format!("p {path} {mode:04o} {uid}:{gid}"),
            EntryKind::HardLink { to } => format!("h {path} -> {}", paths[to]),
        };
        if !matches!(
            entry.kind,
            EntryKind::HardLink { .. } | EntryKind::Directory
        ) {
            paths.insert(entry.node, path);
        }
        let mut line = detail;
        for (name, value) in entry.xattrs {
            write!(line, " {name}={}", value.escape_ascii()).expect("writing to a String");
        }
        lines.push(line);
    }
    let filled: Vec<NodeId> = recorder.contents.iter().map(|(node, _)| *node).collect();
    assert_eq!(
        filled, files,
        "pass 2 gives the files in the order entries lists them"
    );
    lines
}

fn apply(archives: &[Vec<u8>]) -> Vec<String> {
    let built = build(archives);
    let namespace = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    )
    .expect("pass 1");
    survivors(&namespace, &built)
}

fn file<'a>(path: &'a str, content: &'a [u8]) -> LayerEntry<'a> {
    LayerEntry::file(path, content)
}

fn dir(path: &str) -> LayerEntry<'_> {
    LayerEntry::dir(path)
}

fn with_mode(entry: LayerEntry<'_>, mode: u32) -> LayerEntry<'_> {
    LayerEntry { mode, ..entry }
}

fn hard_link<'a>(path: &'a str, to: &'a str) -> LayerEntry<'a> {
    LayerEntry::of(path.as_bytes(), LayerKind::HardLink(to.as_bytes()), 0o644)
}

fn symlink<'a>(path: &'a str, to: &'a str) -> LayerEntry<'a> {
    LayerEntry::of(path.as_bytes(), LayerKind::Symlink(to), 0o777)
}

/// A row's name, its layers' entries, and the survivors it expects.
type ApplicationRow<'a> = (&'a str, Vec<Vec<LayerEntry<'a>>>, Vec<&'a str>);

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn application() {
    let rows: Vec<ApplicationRow<'_>> = vec![
        (
            "replace_file",
            vec![vec![file("a", b"one")], vec![file("a", b"two")]],
            vec!["f a 0644 0:0 =two"],
        ),
        (
            "whiteout_file",
            vec![
                vec![dir("d/"), file("d/a", b"a"), file("d/b", b"b")],
                vec![file("d/.wh.a", b"")],
            ],
            vec!["d d 0755 0:0", "f d/b 0644 0:0 =b"],
        ),
        (
            "whiteout_directory",
            vec![
                vec![dir("d/"), dir("d/sub/"), file("d/sub/x", b"x")],
                vec![file("d/.wh.sub", b"")],
            ],
            vec!["d d 0755 0:0"],
        ),
        (
            "whiteout_missing",
            vec![vec![dir("d/")], vec![file("d/.wh.nothing", b"")]],
            vec!["d d 0755 0:0"],
        ),
        (
            "whiteout_same_layer",
            vec![
                vec![dir("d/")],
                vec![file("d/a", b"a"), file("d/.wh.a", b"")],
            ],
            vec!["d d 0755 0:0", "f d/a 0644 0:0 =a"],
        ),
        (
            "opaque_directory",
            vec![
                vec![dir("d/"), file("d/old", b"o")],
                vec![file("d/new", b"n"), file("d/.wh..wh..opq", b"")],
            ],
            vec!["d d 0755 0:0", "f d/new 0644 0:0 =n"],
        ),
        (
            "opaque_keeps_this_layers_nested_name",
            vec![
                vec![
                    dir("a/"),
                    with_mode(dir("a/b/"), 0o700),
                    file("a/b/old", b"o"),
                ],
                vec![file("a/b/new", b"x"), file("a/.wh..wh..opq", b"")],
            ],
            vec!["d a 0755 0:0", "d a/b 0755 0:0", "f a/b/new 0644 0:0 =x"],
        ),
        (
            "opaque_keeps_this_layers_nested_name, the whiteout first",
            vec![
                vec![
                    dir("a/"),
                    with_mode(dir("a/b/"), 0o700),
                    file("a/b/old", b"o"),
                ],
                vec![file("a/.wh..wh..opq", b""), file("a/b/new", b"x")],
            ],
            vec!["d a 0755 0:0", "d a/b 0755 0:0", "f a/b/new 0644 0:0 =x"],
        ),
        (
            "whiteout_keeps_this_layers_nested_name",
            vec![
                vec![
                    dir("a/"),
                    with_mode(dir("a/b/"), 0o700),
                    file("a/b/old", b"o"),
                ],
                vec![file("a/b/new", b"x"), file("a/.wh.b", b"")],
            ],
            vec!["d a 0755 0:0", "d a/b 0755 0:0", "f a/b/new 0644 0:0 =x"],
        ),
        (
            "whiteout_keeps_this_layers_nested_name, the whiteout first",
            vec![
                vec![
                    dir("a/"),
                    with_mode(dir("a/b/"), 0o700),
                    file("a/b/old", b"o"),
                ],
                vec![file("a/.wh.b", b""), file("a/b/new", b"x")],
            ],
            vec!["d a 0755 0:0", "d a/b 0755 0:0", "f a/b/new 0644 0:0 =x"],
        ),
        (
            "opaque_over_a_redeclared_directory",
            vec![
                vec![dir("a/"), dir("a/b/"), file("a/b/old", b"o")],
                vec![with_mode(dir("a/b/"), 0o700), file("a/.wh..wh..opq", b"")],
            ],
            vec!["d a 0755 0:0", "d a/b 0700 0:0"],
        ),
        (
            "opaque_over_a_redeclared_directory, the whiteout first",
            vec![
                vec![dir("a/"), dir("a/b/"), file("a/b/old", b"o")],
                vec![file("a/.wh..wh..opq", b""), with_mode(dir("a/b/"), 0o700)],
            ],
            vec!["d a 0755 0:0", "d a/b 0700 0:0"],
        ),
        (
            "directory_keeps_children",
            vec![
                vec![dir("d/"), file("d/a", b"a")],
                vec![with_mode(dir("d/"), 0o700)],
            ],
            vec!["d d 0700 0:0", "f d/a 0644 0:0 =a"],
        ),
        (
            "directory_replaced_by_file",
            vec![vec![dir("d/"), file("d/a", b"a")], vec![file("d", b"x")]],
            vec!["f d 0644 0:0 =x"],
        ),
        (
            "file_replaced_by_directory",
            vec![vec![file("d", b"x")], vec![dir("d/"), file("d/a", b"a")]],
            vec!["d d 0755 0:0", "f d/a 0644 0:0 =a"],
        ),
        (
            "symlink",
            vec![vec![symlink("l", "../etc/passwd")]],
            vec!["l l 0777 0:0 -> ../etc/passwd"],
        ),
        (
            "hard_link",
            vec![vec![file("a", b"x"), hard_link("b", "a")]],
            vec!["f a 0644 0:0 =x", "h b -> a"],
        ),
        (
            "hard_link_outlives_name",
            vec![
                vec![file("a", b"x"), hard_link("b", "a")],
                vec![file(".wh.a", b"")],
            ],
            vec!["f b 0644 0:0 =x"],
        ),
        (
            "hard_link_keeps_the_source_order",
            vec![
                vec![file("a", b"1"), file("c", b"2"), hard_link("b", "a")],
                vec![file(".wh.a", b"")],
            ],
            vec!["f b 0644 0:0 =1", "f c 0644 0:0 =2"],
        ),
        (
            "device_nodes",
            vec![vec![
                dir("dev/"),
                LayerEntry::of(b"dev/null", LayerKind::Char { major: 1, minor: 3 }, 0o666),
                LayerEntry::of(b"dev/sda", LayerKind::Block { major: 8, minor: 0 }, 0o660),
                LayerEntry::of(b"p", LayerKind::Fifo, 0o600),
            ]],
            vec![
                "d dev 0755 0:0",
                "c dev/null 0666 0:0 1,3",
                "b dev/sda 0660 0:0 8,0",
                "p p 0600 0:0",
            ],
        ),
        (
            "ownership_and_mode",
            vec![vec![LayerEntry {
                uid: 1000,
                gid: 50,
                ..with_mode(file("f", b""), 0o4755)
            }]],
            vec!["f f 4755 1000:50 ="],
        ),
        (
            "extended_attribute",
            vec![vec![LayerEntry {
                xattrs: &[(
                    "security.capability",
                    &[1, 0, 0, 2, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                )],
                ..file("f", b"")
            }]],
            vec![
                r"f f 0644 0:0 = security.capability=\x01\x00\x00\x02 \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
            ],
        ),
        (
            "implicit_parents",
            vec![vec![file("a/b/c", b"x")]],
            vec!["d a 0755 0:0", "d a/b 0755 0:0", "f a/b/c 0644 0:0 =x"],
        ),
        (
            "leading_slash_and_dot",
            vec![vec![
                file("/etc/x", b"x"),
                file("./etc/y", b"y"),
                file("etc//z", b"z"),
            ]],
            vec![
                "d etc 0755 0:0",
                "f etc/x 0644 0:0 =x",
                "f etc/y 0644 0:0 =y",
                "f etc/z 0644 0:0 =z",
            ],
        ),
        (
            "inner_dot_dot",
            vec![vec![dir("a/"), file("a/../b", b"x")]],
            vec!["d a 0755 0:0", "f b 0644 0:0 =x"],
        ),
        (
            "nested_whiteouts_over_a_removed_directory",
            vec![
                vec![dir("d/"), file("d/a", b"a")],
                vec![file(".wh.d", b""), file("d/.wh.a", b"")],
            ],
            vec![],
        ),
        (
            "nested_whiteouts_over_a_removed_directory, the inner one first",
            vec![
                vec![dir("d/"), file("d/a", b"a")],
                vec![file("d/.wh.a", b""), file(".wh.d", b"")],
            ],
            vec![],
        ),
        (
            "attribute_with_a_newline",
            vec![vec![LayerEntry {
                xattrs: &[("user.comment", b"a\nb")],
                ..file("f", b"")
            }]],
            vec![r"f f 0644 0:0 = user.comment=a\nb"],
        ),
        (
            "whiteout_under_a_parent_this_layer_replaced",
            vec![
                vec![dir("d/"), file("d/a", b"a")],
                vec![file("d/.wh.a", b""), file("d", b"x")],
            ],
            vec!["f d 0644 0:0 =x"],
        ),
        (
            "whiteout_under_a_parent_this_layer_replaced, the file first",
            vec![
                vec![dir("d/"), file("d/a", b"a")],
                vec![file("d", b"x"), file("d/.wh.a", b"")],
            ],
            vec!["f d 0644 0:0 =x"],
        ),
        (
            "posix_acl",
            vec![vec![LayerEntry {
                xattrs: &[(
                    "system.posix_acl_default",
                    &[
                        2, 0, 0, 0, 1, 0, 7, 0, 255, 255, 255, 255, 8, 0, 5, 0, 50, 0, 0, 0,
                    ],
                )],
                ..dir("d/")
            }]],
            vec![
                r"d d 0755 0:0 system.posix_acl_default=\x01\x00\x00\x00\x01\x00\x07\x00\x08\x00\x05\x002\x00\x00\x00",
            ],
        ),
        (
            "declaration_order",
            vec![
                vec![dir("z/"), file("z/f1", b"1")],
                vec![dir("a/"), file("a/f2", b"2")],
            ],
            vec![
                "d a 0755 0:0",
                "d z 0755 0:0",
                "f z/f1 0644 0:0 =1",
                "f a/f2 0644 0:0 =2",
            ],
        ),
    ];
    for (name, layers, expected) in rows {
        let archives: Vec<Vec<u8>> = layers.iter().map(|entries| tar_layer(entries)).collect();
        assert_eq!(apply(&archives), expected, "{name}");
    }
}

#[test]
fn root_entry() {
    let archive = tar_layer(&[LayerEntry {
        uid: 7,
        xattrs: &[("user.pandra.test", b"v")],
        ..with_mode(dir("./"), 0o750)
    }]);
    let built = build(&[archive]);
    let namespace = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    )
    .expect("pass 1");
    let (meta, attributes) = namespace.root();
    assert_eq!(
        (meta.mode, meta.uid, meta.gid, attributes),
        (
            0o750,
            7,
            0,
            &[("user.pandra.test".to_owned(), b"v".to_vec())][..]
        )
    );
    assert_eq!(survivors(&namespace, &built), Vec::<String>::new());
}

#[test]
fn ensure_directory() {
    let archive = tar_layer(&[
        file("tmp", b"x"),
        hard_link("l", "tmp"),
        with_mode(dir("home/"), 0o700),
    ]);
    let built = build(&[archive]);
    let mut namespace = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    )
    .expect("pass 1");
    let meta = |mode| Metadata { mode, ..IMPLICIT };
    namespace.ensure_directory("tmp", meta(0o1777));
    namespace.ensure_directory("home", meta(0o755));
    namespace.ensure_directory("run/lock", meta(0o755));
    assert_eq!(
        survivors(&namespace, &built),
        [
            "d home 0700 0:0",
            "d run 0755 0:0",
            "d run/lock 0755 0:0",
            "d tmp 1777 0:0",
            "f l 0644 0:0 =x",
        ]
    );
}

/// The survivors of one layer of `compression` whose file holds `compressed`.
fn apply_compressed(archive: &[u8], compressed: &[u8], compression: Compression) -> Vec<String> {
    let dir = TempDir::new();
    let path = layer_file(dir.path(), "layer", compressed);
    let built = Built {
        dir,
        files: vec![(path, compression, Digest::sha256(archive))],
    };
    let namespace = Namespace::read(
        &built.layers(),
        &ImageLimits::default(),
        &CancelToken::new(),
    )
    .expect("pass 1");
    survivors(&namespace, &built)
}

#[test]
fn compressed_streams() {
    let archive = tar_layer(&[file("a", b"x"), file("b", b"y")]);
    let (head, tail) = archive.split_at(700);
    let skippable = [&[0x50, 0x2A, 0x4D, 0x18, 3, 0, 0, 0][..], b"abc"].concat();
    let rows = [
        ("zstd_layer", zstd_frame(&archive), Compression::Zstd),
        (
            "zstd frames with a skippable frame between them",
            [zstd_frame(head), skippable, zstd_frame(tail)].concat(),
            Compression::Zstd,
        ),
        (
            "gzip members",
            [gzip(head), gzip(tail)].concat(),
            Compression::Gzip,
        ),
    ];
    for (name, compressed, compression) in rows {
        assert_eq!(
            apply_compressed(&archive, &compressed, compression),
            ["f a 0644 0:0 =x", "f b 0644 0:0 =y"],
            "{name}"
        );
    }
}

mod hostile;
