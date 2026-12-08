//! The initial RAM disk: an uncompressed `newc` cpio archive whose `/init` is the guest's Pandra,
//! which the kernel starts as process 1, beside the two device nodes it needs before it mounts
//! anything (the kernel's `Documentation/driver-api/early-userspace/buffer-format.rst`).

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use crate::ImageError;

/// Writes the RAM disk with `guest_pandra` as `/init` to `to`, created new with mode 0600 and
/// synced; on every error `to` is removed again. The binary is streamed, never held in memory.
///
/// # Errors
///
/// [`ImageError::Io`] when the binary cannot be read, is 4 GiB or more, or changes length while
/// it is copied, and when `to` exists or cannot be written.
pub fn write_initrd(guest_pandra: &Path, to: &Path) -> Result<(), ImageError> {
    let binary_error = |source| ImageError::Io {
        path: guest_pandra.to_path_buf(),
        source,
    };
    let binary = File::open(guest_pandra).map_err(binary_error)?;
    let len = binary.metadata().map_err(binary_error)?.len();
    let len = u32::try_from(len).map_err(|_| {
        binary_error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the guest binary is 4 GiB or more",
        ))
    })?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(|source| ImageError::Io {
            path: to.to_path_buf(),
            source,
        })?;
    let mut archive = Archive {
        out: BufWriter::new(file),
        written: 0,
    };
    let written = archive.write(binary, len, guest_pandra, to);
    if written.is_err() {
        // The error is the one reported; a file left behind lies in the caller's directory.
        let _ = fs::remove_file(to);
    }
    written
}

/// A `newc` archive being written, and how many bytes it holds so far.
struct Archive {
    out: BufWriter<File>,
    written: u64,
}

/// One member's header fields that differ between members: `ino`, `mode`, `nlink`, `filesize`,
/// `rdevmajor`, `rdevminor`.
type Fields = (u32, u32, u32, u32, u32, u32);

impl Archive {
    fn write(&mut self, binary: File, len: u32, guest: &Path, to: &Path) -> Result<(), ImageError> {
        let out_error = |source| ImageError::Io {
            path: to.to_path_buf(),
            source,
        };
        self.member("dev", (1, 0o40755, 2, 0, 0, 0))
            .map_err(out_error)?;
        self.member("dev/console", (2, 0o20600, 1, 0, 5, 1))
            .map_err(out_error)?;
        self.member("dev/null", (3, 0o20666, 1, 0, 1, 3))
            .map_err(out_error)?;
        self.member("init", (4, 0o100_755, 1, len, 0, 0))
            .map_err(out_error)?;
        let mut source = Exact {
            inner: binary,
            remaining: u64::from(len),
            error: None,
        };
        let copied = io::copy(&mut source, &mut self.out);
        if let Some(error) = source.error {
            return Err(ImageError::Io {
                path: guest.to_path_buf(),
                source: error,
            });
        }
        self.written += copied.map_err(out_error)?;
        self.pad(4).map_err(out_error)?;
        self.member("TRAILER!!!", (0, 0, 1, 0, 0, 0))
            .map_err(out_error)?;
        self.pad(512).map_err(out_error)?;
        self.out.flush().map_err(out_error)?;
        self.out.get_ref().sync_all().map_err(out_error)
    }

    /// A member's header and name, padded to 4 bytes; its data, if any, follows.
    fn member(&mut self, name: &str, fields: Fields) -> io::Result<()> {
        let (ino, mode, nlink, filesize, rdev_major, rdev_minor) = fields;
        let name_size = u32::try_from(name.len() + 1).expect("a member's name is short");
        // ino, mode, uid, gid, nlink, mtime, filesize, devmajor, devminor, rdevmajor, rdevminor,
        // namesize, check.
        let header = format!(
            "070701{ino:08X}{mode:08X}{:08X}{:08X}{nlink:08X}{:08X}{filesize:08X}{:08X}{:08X}\
             {rdev_major:08X}{rdev_minor:08X}{name_size:08X}{:08X}",
            0, 0, 0, 0, 0, 0
        );
        self.put(header.as_bytes())?;
        self.put(name.as_bytes())?;
        self.put(&[0])?;
        self.pad(4)
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += u64::try_from(bytes.len()).expect("a length fits u64");
        Ok(())
    }

    /// Zeros up to the next multiple of `to` bytes from the archive's start.
    fn pad(&mut self, to: u64) -> io::Result<()> {
        let zeros = self.written.next_multiple_of(to) - self.written;
        self.put(&vec![0; usize::try_from(zeros).expect("padding is short")])
    }
}

/// The binary's bytes, exactly as many as its length said: a binary that ends early or grows is an
/// error, kept apart from the archive's own write errors.
struct Exact {
    inner: File,
    remaining: u64,
    error: Option<io::Error>,
}

impl Read for Exact {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let changed = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the guest binary changed length",
            )
        };
        let result = if self.remaining == 0 {
            match self.inner.read(&mut [0]) {
                Ok(0) => Ok(0),
                Ok(_) => Err(changed()),
                Err(error) => Err(error),
            }
        } else {
            let want = usize::try_from(self.remaining)
                .unwrap_or(usize::MAX)
                .min(buf.len());
            match self.inner.read(&mut buf[..want]) {
                Ok(0) => Err(changed()),
                Ok(read) => {
                    self.remaining -= u64::try_from(read).expect("a length fits u64");
                    Ok(read)
                }
                Err(error) => Err(error),
            }
        };
        result.inspect_err(|error| {
            self.error = Some(io::Error::new(error.kind(), error.to_string()));
        })
    }
}
