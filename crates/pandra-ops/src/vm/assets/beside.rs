//! The guest of a build that takes none from its release: a Linux build of Pandra beside the
//! running executable, of the same version and build commit, read without running it; and the
//! check of a guest's build, which a guest from the release passes too.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use pandra_fs::{OpenMode, Opened};
use pandra_package::{Digest, Untrusted};
use pandra_protocol::{Issue, IssueCode};

use super::{Part, issue};

/// The guest's name beside the executable.
const BESIDE: &str = "pandra-guest";

/// The guest binary's name where Cargo builds it.
const GUEST_FILE: &str = "pandra";

/// The target Cargo builds the guest for, a sibling of the profile's directory.
const GUEST_TARGET: &str = "aarch64-unknown-linux-musl";

/// The text that starts every build's marker.
const PREFIX: &str = "pandra-build-id:";
/// This build's version.
pub(super) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// This build's commit, empty when it was built without one.
pub(super) const COMMIT: &str = match option_env!("PANDRA_BUILD_COMMIT") {
    Some(commit) => commit,
    None => "",
};
const MARKER_LEN: usize = PREFIX.len() + VERSION.len() + 1 + COMMIT.len() + 1;

/// This build's marker, `pandra-build-id:<version>:<commit>;`, which every build holds as these
/// bytes: the `;` ends the commit, so a build without a commit never matches a prefix of one with
/// a commit. The lookup reads it, and it is `#[used]`, which keeps it in every binary.
#[used]
static MARKER: [u8; MARKER_LEN] = marker();

/// The largest guest binary the lookup reads, and the bound of a downloaded guest's archive.
pub(crate) const MAX_GUEST_BYTES: u64 = 512 << 20;

/// The key the guest from this build's release is stored under: the SHA-256 of
/// `pandra-release-guest:` followed by this build's marker, which holds the version and the commit
/// the guest is checked against. It never equals a local guest's key, whose input starts
/// `pandra-local-guest:`.
pub(crate) fn release_guest_key() -> Digest {
    Digest::sha256(&[b"pandra-release-guest:".as_slice(), &MARKER].concat())
}

const fn marker() -> [u8; MARKER_LEN] {
    let mut out = [0; MARKER_LEN];
    let mut at = 0;
    let parts: [&[u8]; 5] = [
        PREFIX.as_bytes(),
        VERSION.as_bytes(),
        b":",
        COMMIT.as_bytes(),
        b";",
    ];
    let mut part = 0;
    while part < parts.len() {
        let bytes = parts[part];
        let mut index = 0;
        while index < bytes.len() {
            out[at] = bytes[index];
            at += 1;
            index += 1;
        }
        part += 1;
    }
    out
}

/// The guest beside `executable`, as the spec's lookup finds it: the first candidate that is a
/// 64-bit Arm Linux executable holding this build's marker.
///
/// # Errors
///
/// The `vm_asset_missing` issue when no candidate matches, naming each file it found and why it
/// was not used; an `io_error` issue when a candidate cannot be read.
pub(super) fn guest_beside(executable: &Path) -> Result<PathBuf, Issue> {
    let mut seen = Vec::new();
    let mut listed = String::new();
    for candidate in candidates(executable) {
        let unreadable = |error: &dyn std::fmt::Display| {
            issue(
                IssueCode::IoError,
                format!("{} cannot be read: {error}", Untrusted(candidate.display())),
                Part::Guest,
            )
        };
        // Opened without following a link or waiting on a FIFO, since a guest that shares a
        // checkout can write where the lookup reads.
        let opened = pandra_fs::open_regular(&candidate, OpenMode::Read)
            .map_err(|error| unreadable(&error))?;
        let why = match opened {
            Opened::Missing => continue,
            Opened::NotRegular => "is not a regular file",
            Opened::File(file) => {
                // The same file under two spellings, such as through a link to `/tmp`, is read
                // once; only a regular file counts, so a refused link hides nothing.
                let real = candidate
                    .canonicalize()
                    .map_err(|error| unreadable(&error))?;
                if seen.contains(&real) {
                    continue;
                }
                seen.push(real);
                match verdict(file).map_err(|error| unreadable(&error))? {
                    None => return Ok(candidate),
                    Some(why) => why,
                }
            }
        };
        let _ = write!(listed, "; {} {why}", Untrusted(candidate.display()));
    }
    // A release build's guest is built with the same profile, which the directory the executable
    // resolves to names.
    let resolved = executable
        .canonicalize()
        .unwrap_or_else(|_| executable.to_path_buf());
    let release = if resolved
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|profile| profile == "release")
    {
        " --release"
    } else {
        ""
    };
    let message = format!(
        "this build of pandra downloads no guest and found none of its version and commit beside {}; build one with `cargo xtask build-vm{release}` in the checkout pandra was built from, put a Linux arm64 build of the same commit beside it as {BESIDE}, or set [vm] guest to a Linux arm64 build of pandra{listed}",
        Untrusted(executable.display())
    );
    Err(issue(IssueCode::VmAssetMissing, message, Part::Guest))
}

/// The places a guest is looked for, in order: in the directory of the path the executable was
/// started by, then in the directory its links lead to.
fn candidates(executable: &Path) -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = executable
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    if let Ok(resolved) = executable.canonicalize()
        && let Some(directory) = resolved.parent()
        && !directories.iter().any(|known| known == directory)
    {
        directories.push(directory.to_path_buf());
    }
    let mut candidates = Vec::new();
    for directory in directories {
        candidates.push(directory.join(BESIDE));
        if let (Some(target), Some(profile)) = (directory.parent(), directory.file_name()) {
            candidates.push(target.join(GUEST_TARGET).join(profile).join(GUEST_FILE));
        }
    }
    candidates
}

/// Why the regular file `file` is not used, or `None` when it is a 64-bit Arm Linux executable
/// holding this build's marker. It reads at most [`MAX_GUEST_BYTES`] and one byte more, whatever
/// the file's size becomes while it is read.
pub(super) fn verdict(file: File) -> io::Result<Option<&'static str>> {
    if file.metadata()?.len() > MAX_GUEST_BYTES {
        return Ok(Some("is larger than a guest binary may be"));
    }
    let mut file = file.take(MAX_GUEST_BYTES + 1);
    if !is_arm64_executable(&mut file)? {
        return Ok(Some("is another build"));
    }
    // Read through `black_box`, so every profile keeps the marker as bytes in the binary.
    let found = holds(&mut file, std::hint::black_box(&MARKER))?;
    if file.limit() == 0 {
        return Ok(Some("is larger than a guest binary may be"));
    }
    Ok((!found).then_some("is another build"))
}

/// Whether `file` starts with the ELF header of a 64-bit little-endian Arm executable, static or
/// position-independent, whose program header table lies in the file: the header and the table
/// Linux reads to load it. It reads the 64 bytes of the header.
fn is_arm64_executable(file: &mut io::Take<File>) -> io::Result<bool> {
    /// The size of a 64-bit ELF header, which is also its `e_ehsize`.
    const HEADER: usize = 64;
    /// The size of a 64-bit program header, `e_phentsize`.
    const PROGRAM_HEADER: u64 = 56;
    /// `ET_EXEC` and `ET_DYN`, the types of a static and of a position-independent executable.
    const ET_EXEC: u16 = 2;
    const ET_DYN: u16 = 3;
    /// `EM_AARCH64`.
    const AARCH64: u16 = 183;
    let mut header = [0; HEADER];
    let mut read = 0;
    while read < HEADER {
        match file.read(&mut header[read..])? {
            0 => return Ok(false),
            count => read += count,
        }
    }
    let half = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let mut offset = [0; 8];
    offset.copy_from_slice(&header[32..40]);
    let table_offset = u64::from_le_bytes(offset);
    let table_end = u64::from(half(56))
        .checked_mul(PROGRAM_HEADER)
        .and_then(|bytes| bytes.checked_add(table_offset));
    let size = file.get_ref().metadata()?.len();
    Ok(header[..4] == *b"\x7fELF"
        && header[4] == 2
        && header[5] == 1
        && matches!(half(16), ET_EXEC | ET_DYN)
        && half(18) == AARCH64
        && usize::from(half(52)) == HEADER
        && u64::from(half(54)) == PROGRAM_HEADER
        && half(56) > 0
        && table_end.is_some_and(|end| end <= size))
}

/// Whether the rest of `file` holds `needle`, read in blocks that keep the bytes a match could
/// span across.
fn holds(file: &mut impl Read, needle: &[u8]) -> io::Result<bool> {
    let keep = needle.len() - 1;
    let mut buffer = vec![0; (1 << 20) + keep];
    let mut filled = 0;
    loop {
        let read = file.read(&mut buffer[filled..])?;
        if read == 0 {
            return Ok(false);
        }
        filled += read;
        if find(&buffer[..filled], needle) {
            return Ok(true);
        }
        if filled > keep {
            buffer.copy_within(filled - keep..filled, 0);
            filled = keep;
        }
    }
}

/// Whether `haystack` holds `needle`, looking only where its first byte is.
fn find(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    let mut from = 0;
    while let Some(offset) = haystack[from..].iter().position(|&byte| byte == first) {
        let at = from + offset;
        if haystack[at + 1..].starts_with(rest) {
            return true;
        }
        from = at + 1;
    }
    false
}
