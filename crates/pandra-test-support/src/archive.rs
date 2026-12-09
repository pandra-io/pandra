//! Gzipped tar files built in tests, such as a vendor's harness package, and zip files, such as an
//! MCP Bundle.

use std::ffi::OsStr;
use std::io::{Cursor, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// One entry of a test archive.
#[derive(Debug, Clone)]
pub enum TarEntry<'a> {
    /// A regular file with its mode and content.
    File {
        /// The entry's name.
        path: &'a str,
        /// Its mode, such as `0o755`.
        mode: u32,
        /// Its content.
        bytes: &'a [u8],
    },
    /// A regular file whose name is any bytes, such as a name that is not UTF-8.
    RawFile {
        /// The entry's name.
        path: &'a [u8],
        /// Its mode.
        mode: u32,
        /// Its content.
        bytes: &'a [u8],
    },
    /// A directory.
    Dir {
        /// The entry's name.
        path: &'a str,
        /// Its mode.
        mode: u32,
    },
    /// A symbolic link, its target written as given, `..` included.
    Symlink {
        /// The entry's name.
        path: &'a str,
        /// What it points to.
        target: &'a str,
    },
    /// A hard link to an earlier entry, named by that entry's name.
    Hardlink {
        /// The entry's name.
        path: &'a str,
        /// The earlier entry's name.
        target: &'a str,
    },
}

/// A gzipped tar file holding `entries` in order, in GNU format.
///
/// # Panics
///
/// When an entry's name or target does not fit a header.
pub fn tar_gz(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for entry in entries {
        let mut header = Header::new_gnu();
        let (path, data): (&[u8], &[u8]) = match entry {
            TarEntry::File { path, mode, bytes } => {
                header.set_entry_type(EntryType::Regular);
                header.set_mode(*mode);
                (path.as_bytes(), bytes)
            }
            TarEntry::RawFile { path, mode, bytes } => {
                header.set_entry_type(EntryType::Regular);
                header.set_mode(*mode);
                (path, bytes)
            }
            TarEntry::Dir { path, mode } => {
                header.set_entry_type(EntryType::Directory);
                header.set_mode(*mode);
                (path.as_bytes(), &[])
            }
            TarEntry::Symlink { path, target } => {
                header.set_entry_type(EntryType::Symlink);
                header.set_mode(0o777);
                header
                    .set_link_name_literal(target)
                    .expect("the link target fits");
                (path.as_bytes(), &[])
            }
            TarEntry::Hardlink { path, target } => {
                header.set_entry_type(EntryType::Link);
                header.set_mode(0o644);
                header
                    .set_link_name_literal(target)
                    .expect("the link target fits");
                (path.as_bytes(), &[])
            }
        };
        header.set_size(u64::try_from(data.len()).expect("a test entry fits"));
        header
            .set_path(Path::new(OsStr::from_bytes(path)))
            .expect("the name fits");
        header.set_cksum();
        builder.append(&header, data).expect("append to a buffer");
    }
    builder
        .into_inner()
        .and_then(GzEncoder::finish)
        .expect("finish a buffer")
}

/// A zip file holding `entries` in order, each as [`tar_gz`] takes it, stored or deflated as the
/// writer chooses; its entries' names are written as given, `../` included.
///
/// # Panics
///
/// For a [`TarEntry::RawFile`] whose name is not UTF-8, which a zip entry's name must be, and
/// for a [`TarEntry::Hardlink`], which a zip file cannot hold.
pub fn zip_file(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        let options = |mode: u32| SimpleFileOptions::default().unix_permissions(mode);
        match entry {
            TarEntry::File { path, mode, bytes } => {
                writer
                    .start_file(*path, options(*mode))
                    .expect("start a file");
                writer.write_all(bytes).expect("write to a buffer");
            }
            TarEntry::RawFile { path, mode, bytes } => {
                let path = std::str::from_utf8(path).expect("a zip entry's name is UTF-8");
                writer
                    .start_file(path, options(*mode))
                    .expect("start a file");
                writer.write_all(bytes).expect("write to a buffer");
            }
            TarEntry::Dir { path, mode } => {
                writer
                    .add_directory(*path, options(*mode))
                    .expect("add a directory");
            }
            TarEntry::Symlink { path, target } => {
                writer
                    .add_symlink(*path, *target, SimpleFileOptions::default())
                    .expect("add a link");
            }
            TarEntry::Hardlink { .. } => panic!("zip has no hard links"),
        }
    }
    writer.finish().expect("finish a buffer").into_inner()
}
