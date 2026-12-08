//! Image layers built in tests from literal entry lists: tar archives whose names are written as
//! raw bytes, so `..` and absolute names survive, compressed with gzip or as a zstd frame.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{EntryType, Header};

/// One entry of a test layer.
#[derive(Debug, Clone, Copy)]
pub struct LayerEntry<'a> {
    /// The name as the archive has it.
    pub path: &'a [u8],
    /// What it is.
    pub kind: LayerKind<'a>,
    /// The mode bits.
    pub mode: u32,
    /// The owner.
    pub uid: u64,
    /// The group.
    pub gid: u64,
    /// Extended attributes, written as pax records `SCHILY.xattr.<name>`.
    pub xattrs: &'a [(&'a str, &'a [u8])],
}

/// The kind of a [`LayerEntry`].
#[derive(Debug, Clone, Copy)]
pub enum LayerKind<'a> {
    /// A regular file with its content.
    File(&'a [u8]),
    /// A directory.
    Dir,
    /// A symbolic link to the target, written as given.
    Symlink(&'a str),
    /// A hard link to the name given.
    HardLink(&'a [u8]),
    /// A character device.
    Char {
        /// The major number.
        major: u32,
        /// The minor number.
        minor: u32,
    },
    /// A block device.
    Block {
        /// The major number.
        major: u32,
        /// The minor number.
        minor: u32,
    },
    /// A FIFO.
    Fifo,
    /// An entry with this raw type flag and no content.
    Other(u8),
}

impl<'a> LayerEntry<'a> {
    /// A regular file, 0644, owned by 0:0, without attributes.
    pub fn file(path: &'a str, content: &'a [u8]) -> Self {
        Self::of(path.as_bytes(), LayerKind::File(content), 0o644)
    }

    /// A directory, 0755, owned by 0:0, without attributes.
    pub fn dir(path: &'a str) -> Self {
        Self::of(path.as_bytes(), LayerKind::Dir, 0o755)
    }

    /// An entry of `kind`, 0644 for every kind but a directory, owned by 0:0.
    pub fn of(path: &'a [u8], kind: LayerKind<'a>, mode: u32) -> Self {
        Self {
            path,
            kind,
            mode,
            uid: 0,
            gid: 0,
            xattrs: &[],
        }
    }
}

/// The tar archive of `entries`, ended by two zero blocks; a name or a link's target past 100 bytes
/// is written as a GNU long name or long link.
///
/// # Panics
///
/// When a field does not fit its header, which a test chooses.
pub fn tar_layer(entries: &[LayerEntry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        if !entry.xattrs.is_empty() {
            let mut records = Vec::new();
            for (name, value) in entry.xattrs {
                records.extend(pax_record(&format!("SCHILY.xattr.{name}"), value));
            }
            push_entry(&mut out, b"././@PaxHeader", EntryType::XHeader, &records);
        }
        if entry.path.len() > 100 {
            let mut name = entry.path.to_vec();
            name.push(0);
            push_entry(&mut out, b"././@LongLink", EntryType::GNULongName, &name);
        }
        let link = match entry.kind {
            LayerKind::Symlink(target) => Some(target.as_bytes()),
            LayerKind::HardLink(target) => Some(target),
            _ => None,
        };
        if let Some(target) = link
            && target.len() > 100
        {
            let mut target = target.to_vec();
            target.push(0);
            push_entry(&mut out, b"././@LongLink", EntryType::GNULongLink, &target);
        }
        let mut header = Header::new_gnu();
        let (kind, content): (EntryType, &[u8]) = match entry.kind {
            LayerKind::File(content) => (EntryType::Regular, content),
            LayerKind::Dir => (EntryType::Directory, &[]),
            LayerKind::Symlink(target) => {
                set_link(&mut header, target.as_bytes());
                (EntryType::Symlink, &[])
            }
            LayerKind::HardLink(target) => {
                set_link(&mut header, target);
                (EntryType::Link, &[])
            }
            LayerKind::Char { major, minor } => {
                set_device(&mut header, major, minor);
                (EntryType::Char, &[])
            }
            LayerKind::Block { major, minor } => {
                set_device(&mut header, major, minor);
                (EntryType::Block, &[])
            }
            LayerKind::Fifo => (EntryType::Fifo, &[]),
            LayerKind::Other(flag) => (EntryType::new(flag), &[]),
        };
        header.set_mode(entry.mode);
        header.set_uid(entry.uid);
        header.set_gid(entry.gid);
        header.set_mtime(0);
        let name = &mut header.as_old_mut().name;
        let len = entry.path.len().min(name.len());
        name[..len].copy_from_slice(&entry.path[..len]);
        push_header(&mut out, header, kind, content);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// One pax record, `<length> <key>=<value>\n`, whose length counts itself.
pub fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    let body = key.len() + value.len() + 3;
    let mut len = body + 1;
    while body + len.to_string().len() != len {
        len = body + len.to_string().len();
    }
    let mut record = format!("{len} {key}=").into_bytes();
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

/// The link field, cut at its 100 bytes: a longer target goes in a GNU long link before it.
fn set_link(header: &mut Header, target: &[u8]) {
    let field = &mut header.as_old_mut().linkname;
    let len = target.len().min(field.len());
    field[..len].copy_from_slice(&target[..len]);
}

fn set_device(header: &mut Header, major: u32, minor: u32) {
    header.set_device_major(major).expect("a device major");
    header.set_device_minor(minor).expect("a device minor");
}

/// An entry of `kind` named `name` with `content`.
fn push_entry(out: &mut Vec<u8>, name: &[u8], kind: EntryType, content: &[u8]) {
    let mut header = Header::new_gnu();
    header.set_mode(0o644);
    header.set_mtime(0);
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    push_header(out, header, kind, content);
}

fn push_header(out: &mut Vec<u8>, mut header: Header, kind: EntryType, content: &[u8]) {
    header.set_entry_type(kind);
    header.set_size(u64::try_from(content.len()).expect("a size fits u64"));
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(content);
    out.resize(out.len().next_multiple_of(512), 0);
}

/// `bytes` gzipped.
///
/// # Panics
///
/// Never: the encoder writes to memory.
pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).expect("gzip in memory");
    encoder.finish().expect("gzip in memory")
}

/// `bytes` as one zstd frame of raw blocks, so no encoder is needed (RFC 8878): the magic, a
/// single-segment header with a 4-byte content size, blocks of at most 128 KiB each after a
/// 3-byte header, and no checksum.
///
/// # Panics
///
/// When `bytes` is 4 GiB or more.
pub fn zstd_frame(bytes: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 128 * 1024;
    let mut out = vec![0x28, 0xB5, 0x2F, 0xFD, 0xA0];
    out.extend_from_slice(
        &u32::try_from(bytes.len())
            .expect("a frame under 4 GiB")
            .to_le_bytes(),
    );
    let mut chunks: Vec<&[u8]> = bytes.chunks(BLOCK).collect();
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    let last_index = chunks.len() - 1;
    for (index, chunk) in chunks.into_iter().enumerate() {
        let last = u32::from(index == last_index);
        let len = u32::try_from(chunk.len()).expect("a block under 128 KiB");
        let header = (len << 3) | last;
        out.extend_from_slice(&header.to_le_bytes()[..3]);
        out.extend_from_slice(chunk);
    }
    out
}

/// Writes `bytes` to `dir/name` and returns the path.
///
/// # Panics
///
/// When the file cannot be written.
pub fn layer_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write a layer file");
    path
}

/// A layer served through a FIFO by [`fifo_layer`].
#[derive(Debug)]
pub struct FifoLayer {
    done: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

impl FifoLayer {
    /// Stops waiting for a reader the unpack never opened, and waits for the server to end.
    ///
    /// # Panics
    ///
    /// When the server panicked.
    pub fn finish(self) {
        self.done.store(true, Ordering::SeqCst);
        self.thread.join().expect("the layer's server");
    }
}

/// Serves `bytes` through a FIFO made at `path` to the two readers an unpack opens, one pass
/// each: after the first has read them all, waits until `created` exists, the file the unpack
/// creates between its passes, and runs `between` before it serves the second. Call
/// [`FifoLayer::finish`] once the unpack has returned, which also ends a wait for a reader the
/// unpack never opened.
///
/// # Panics
///
/// When the FIFO cannot be made.
pub fn fifo_layer(
    path: &Path,
    bytes: Vec<u8>,
    created: PathBuf,
    between: impl FnOnce() + Send + 'static,
) -> FifoLayer {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo can be started");
    assert!(status.success(), "mkfifo failed: {status}");
    let path = path.to_path_buf();
    let done = Arc::new(AtomicBool::new(false));
    let thread = thread::spawn({
        let done = Arc::clone(&done);
        move || {
            serve_once(&path, &bytes, &done);
            while !created.exists() {
                if done.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            between();
            serve_once(&path, &bytes, &done);
        }
    });
    FifoLayer { done, thread }
}

/// Writes `bytes` to the next reader of the FIFO, or gives up once `done` is set; a reader that
/// stops early closes its end, and what is left unwritten does not matter.
fn serve_once(path: &Path, bytes: &[u8], done: &AtomicBool) {
    use rustix::fs::{Mode, OFlags, fcntl_setfl, open};

    // Opened without blocking, so a reader that never comes cannot hold the server.
    let fd = loop {
        match open(
            path,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => break fd,
            Err(_) if done.load(Ordering::SeqCst) => return,
            Err(_) => thread::sleep(Duration::from_millis(5)),
        }
    };
    if fcntl_setfl(&fd, OFlags::empty()).is_ok() {
        let _ = fs::File::from(fd).write_all(bytes);
    }
}
