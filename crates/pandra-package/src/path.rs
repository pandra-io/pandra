//! Package paths: relative, `/`-separated, NFC, limited to code points that Unicode 16.0.0 assigns an
//! Age, short enough for common file systems, and read as the same path by every file system.

use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

use icu_properties::CodePointSetData;
use icu_properties::props::DefaultIgnorableCodePoint;
use unicode_normalization::{UnicodeNormalization as _, is_nfc};

use crate::display::Untrusted;

/// The `DerivedAge.txt` of Unicode 16.0.0, which the specification names as the source of allowed code points.
const DERIVED_AGE: &str = include_str!("../data/DerivedAge-16.0.0.txt");

/// The `CaseFolding.txt` of Unicode 16.0.0, whose mappings with status `C` (common) and `F` (full)
/// are default case folding.
const CASE_FOLDING: &str = include_str!("../data/CaseFolding-16.0.0.txt");

/// The most bytes in one segment: the file name limit of common file systems.
const MAX_SEGMENT_BYTES: usize = 255;

/// The most bytes in a path: the path limit of common file systems.
const MAX_PATH_BYTES: usize = 4096;

/// The characters that Windows reads as a separator, a drive, or an alternate data stream.
const RESERVED_CHARACTERS: [char; 2] = ['\\', ':'];

/// The Windows device names other than the numbered ports: the console and the other single
/// devices. Device names name a device in any directory and with any extension, even with spaces
/// before the extension.
const SINGLE_DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

/// A validated package path such as `skills/review/SKILL.md`.
///
/// Paths are relative, use `/` as the separator, are in Unicode Normalization Form C, contain only
/// code points that have an Age in Unicode 16.0.0, have no empty, `.`, or `..` segments, and are
/// at most 4,096 bytes long with segments of at most 255 bytes. No segment contains a control
/// character, `\`, or `:`, ends in `.` or a space, or is a Windows device name, such as `CON` or
/// `COM1`, before its first `.` and any spaces there, as in `nul.txt` or `CON .md`. Ordering is
/// byte-wise, which is the order the archive and the tree use.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackagePath(String);

/// The reason a string is not a valid package path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("package path \"{}\" {problem}", Untrusted(.path))]
pub struct PathError {
    /// The rejected path.
    pub path: String,
    /// The rule it breaks.
    pub problem: PathProblem,
}

/// The rule a package path breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathProblem {
    /// The path is empty.
    #[error("is empty")]
    Empty,
    /// The path starts with `/`.
    #[error("must be relative")]
    Absolute,
    /// The path has an empty segment, such as `a//b` or a trailing `/`.
    #[error("has an empty segment")]
    EmptySegment,
    /// The path has a `.` or `..` segment.
    #[error("has a `.` or `..` segment")]
    DotSegment,
    /// The path is longer than 4,096 bytes.
    #[error("is longer than {MAX_PATH_BYTES} bytes")]
    TooLong,
    /// A segment is longer than 255 bytes.
    #[error("has a segment longer than {MAX_SEGMENT_BYTES} bytes")]
    SegmentTooLong,
    /// The path contains a control character, U+0000 to U+001F or U+007F to U+009F.
    #[error("contains the control character U+{:04X}", u32::from(*code_point))]
    ControlCharacter {
        /// The first control character.
        code_point: char,
    },
    /// The path contains `\` or `:`, which Windows reads as a separator, a drive, or a stream.
    #[error("contains `{character}`")]
    ReservedCharacter {
        /// The first such character.
        character: char,
    },
    /// A segment ends in `.` or a space, which Windows removes.
    #[error("has a segment that ends in `.` or a space")]
    TrailingDotOrSpace,
    /// A segment is a Windows device name before its first `.` and the spaces before it, such as
    /// `CON`, `com1.txt`, `NUL .txt`, or `CONIN$`.
    #[error("has a segment that is a Windows device name")]
    DeviceName,
    /// A segment is not in Unicode Normalization Form C.
    #[error("is not in Unicode Normalization Form C")]
    NotNfc,
    /// The path contains a code point that has no Age in Unicode 16.0.0.
    #[error("contains the unassigned code point U+{:04X}", u32::from(*code_point))]
    Unassigned {
        /// The first code point without an Age.
        code_point: char,
    },
}

/// Returns the error for `path`, which breaks `problem`.
fn error(path: &str, problem: PathProblem) -> PathError {
    PathError {
        path: path.to_owned(),
        problem,
    }
}

impl PackagePath {
    /// Validates `path` and wraps it.
    ///
    /// # Errors
    ///
    /// Returns the first rule the path breaks. The lengths are checked first, so the work spent on
    /// one path stays bounded; then every segment is checked for being empty, `.`, or `..`, for
    /// control characters, `\`, and `:`, for a trailing `.` or space, and for a device name; and
    /// last every segment for the Unicode rules: unassigned code points and NFC.
    pub fn try_new(path: &str) -> Result<Self, PathError> {
        if path.is_empty() {
            return Err(error(path, PathProblem::Empty));
        }
        if path.starts_with('/') {
            return Err(error(path, PathProblem::Absolute));
        }
        if path.len() > MAX_PATH_BYTES {
            return Err(error(path, PathProblem::TooLong));
        }
        if path
            .split('/')
            .any(|segment| segment.len() > MAX_SEGMENT_BYTES)
        {
            return Err(error(path, PathProblem::SegmentTooLong));
        }
        for segment in path.split('/') {
            check_segment(path, segment)?;
        }
        for segment in path.split('/') {
            check_unicode(path, segment)?;
        }
        Ok(Self(path.into()))
    }

    /// Returns the path as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the path without its last segment, or `None` for a single segment.
    pub fn parent(&self) -> Option<Self> {
        self.0
            .rsplit_once('/')
            .map(|(parent, _)| Self(parent.into()))
    }

    /// Returns the rest of the path after `prefix`, a directory's path followed by `/`, or `None`
    /// when the path does not start with it. Each segment of the rest is a segment of this path,
    /// so the rest is a package path too.
    pub(crate) fn strip_dir(&self, prefix: &str) -> Option<Self> {
        self.0
            .strip_prefix(prefix)
            .filter(|rest| !rest.is_empty())
            .map(|rest| Self(rest.to_owned()))
    }

    /// Returns the key under which two paths collide on a case-insensitive file system: the
    /// Unicode default case folding of the path, in NFC.
    pub fn fold_key(&self) -> String {
        fold(&self.0)
    }
}

/// The Unicode default case folding of `text`, in NFC.
fn fold(text: &str) -> String {
    let folding = case_folding();
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match folding.binary_search_by_key(&c, |&(from, _)| from) {
            Ok(index) => folded.push_str(&folding[index].1),
            Err(_) => folded.push(c),
        }
    }
    folded.nfc().collect()
}

/// Returns `name`, a path or one of its segments, as a file system that ignores case, or ignores
/// some code points in a name, may store it: without its Unicode default-ignorable code points,
/// which cover the 16 that HFS+ and Git's `core.protectHFS` drop and those that a Linux casefold
/// directory dropped before kernels stopped special-casing them, then folded as
/// [`PackagePath::fold_key`] folds a path.
pub fn file_system_key(name: &str) -> String {
    let ignorable = CodePointSetData::new::<DefaultIgnorableCodePoint>();
    let kept: String = name.chars().filter(|&c| !ignorable.contains(c)).collect();
    fold(&kept)
}

/// Returns `name` as macOS's default file systems find it when a program opens it by name:
/// folded as [`PackagePath::fold_key`] folds a path, without the 16 code points that HFS+ ignores,
/// which Git's `core.protectHFS` also drops. Unlike [`file_system_key`], it keeps the other
/// default-ignorable code points, which make a name that macOS opens as another.
pub fn hfs_key(name: &str) -> String {
    fold(name)
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200C}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{206A}'..='\u{206F}'
                    | '\u{FEFF}'
            )
        })
        .collect()
}

/// Lets an ordered map of paths be searched by a string range; the order is the string's.
impl std::borrow::Borrow<str> for PackagePath {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackagePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for PackagePath {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(s)
    }
}

/// Checks one segment of `path` against the rules other than the Unicode ones, reporting the first
/// problem.
fn check_segment(path: &str, segment: &str) -> Result<(), PathError> {
    let fail = |problem| Err(error(path, problem));
    match segment {
        "" => return fail(PathProblem::EmptySegment),
        "." | ".." => return fail(PathProblem::DotSegment),
        _ => {}
    }
    // `char::is_control` is exactly the general category Cc: U+0000 to U+001F and U+007F to
    // U+009F.
    if let Some(code_point) = segment.chars().find(|c| c.is_control()) {
        return fail(PathProblem::ControlCharacter { code_point });
    }
    if let Some(character) = segment.chars().find(|c| RESERVED_CHARACTERS.contains(c)) {
        return fail(PathProblem::ReservedCharacter { character });
    }
    if segment.ends_with(['.', ' ']) {
        return fail(PathProblem::TrailingDotOrSpace);
    }
    // Windows drops the spaces before an extension, so `NUL .txt` opens the device too.
    let stem = segment.split('.').next().unwrap_or(segment);
    if is_device_name(stem.trim_end_matches(' ')) {
        return fail(PathProblem::DeviceName);
    }
    Ok(())
}

/// Reports whether `name` is a Windows device name in any letter case, such as `CON` or `com1`:
/// one of [`SINGLE_DEVICE_NAMES`], or `COM` or `LPT` followed by a digit or by the superscript
/// one, two, or three.
pub(crate) fn is_device_name(name: &str) -> bool {
    let numbered_port = name.split_at_checked(3).is_some_and(|(port, number)| {
        (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
            && (matches!(number.as_bytes(), [b'0'..=b'9'])
                || matches!(number, "\u{B9}" | "\u{B2}" | "\u{B3}"))
    });
    numbered_port
        || SINGLE_DEVICE_NAMES
            .iter()
            .any(|device| name.eq_ignore_ascii_case(device))
}

/// Checks one segment of `path` against the Unicode rules: every code point has an Age, and the
/// segment is in NFC.
fn check_unicode(path: &str, segment: &str) -> Result<(), PathError> {
    if let Some(code_point) = segment.chars().find(|&c| !has_age(c)) {
        return Err(error(path, PathProblem::Unassigned { code_point }));
    }
    if !is_nfc(segment) {
        return Err(error(path, PathProblem::NotNfc));
    }
    Ok(())
}

/// Reports whether `c` has an Age in Unicode 16.0.0.
fn has_age(c: char) -> bool {
    let code = u32::from(c);
    let ranges = age_ranges();
    let after = ranges.partition_point(|&(_, last)| last < code);
    ranges.get(after).is_some_and(|&(first, _)| first <= code)
}

/// The default case folding of `CASE_FOLDING`, as each changed code point and what it folds to,
/// sorted by code point and parsed on first use.
fn case_folding() -> &'static [(char, String)] {
    static FOLDING: OnceLock<Vec<(char, String)>> = OnceLock::new();
    FOLDING.get_or_init(|| {
        let parse = |hex: &str| {
            u32::from_str_radix(hex, 16)
                .ok()
                .and_then(char::from_u32)
                .expect("vendored CaseFolding data is well formed")
        };
        let mut folding: Vec<(char, String)> = CASE_FOLDING
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('#').next()?.split(';').map(str::trim);
                let (code, status, mapping) = (fields.next()?, fields.next()?, fields.next()?);
                matches!(status, "C" | "F")
                    .then(|| (parse(code), mapping.split(' ').map(parse).collect()))
            })
            .collect();
        folding.sort_unstable();
        folding
    })
}

/// The code point ranges of `DERIVED_AGE`, sorted and disjoint, parsed on first use.
fn age_ranges() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let mut ranges: Vec<(u32, u32)> = DERIVED_AGE
            .lines()
            .filter_map(|line| line.split('#').next()?.split(';').next())
            .map(str::trim)
            .filter(|range| !range.is_empty())
            .map(|range| {
                let (first, last) = range.split_once("..").unwrap_or((range, range));
                let parse = |hex| {
                    u32::from_str_radix(hex, 16).expect("vendored DerivedAge data is well formed")
                };
                (parse(first), parse(last))
            })
            .collect();
        ranges.sort_unstable();
        ranges
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PackagePath {
        PackagePath::try_new(path).expect("valid test path")
    }

    /// A path of 16 segments of 240 bytes and a last one of `last` bytes: 4,096 bytes when
    /// `last` is 240.
    fn long_path(last: usize) -> String {
        format!(
            "{}/{}",
            vec!["a".repeat(240); 16].join("/"),
            "a".repeat(last)
        )
    }

    #[test]
    fn accepts_valid_paths() {
        for ok in [
            "skills/review/SKILL.md".to_owned(),
            "caf\u{E9}.md".to_owned(),
            "a\u{FDD0}".to_owned(),
            "a\u{E000}".to_owned(),
            "\u{1F600}".to_owned(),
            // Not a device name: the name before the first `.` is longer.
            "COM10".to_owned(),
            "CONFIG.md".to_owned(),
            // 255 bytes in 254 characters.
            format!("{}\u{E9}", "a".repeat(253)),
            long_path(240),
        ] {
            assert!(PackagePath::try_new(&ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn rejects_invalid_paths() {
        use PathProblem::*;
        let reserved = |character| ReservedCharacter { character };
        for (bad, want) in [
            (String::new(), Empty),
            // Both ranges of control characters.
            ("a\0b".to_owned(), ControlCharacter { code_point: '\0' }),
            (
                "a/b\u{85}".to_owned(),
                ControlCharacter {
                    code_point: '\u{85}',
                },
            ),
            ("..\\x".to_owned(), reserved('\\')),
            ("C:/x".to_owned(), reserved(':')),
            ("a./b".to_owned(), TrailingDotOrSpace),
            ("a/b ".to_owned(), TrailingDotOrSpace),
            ("a/Com1.tar.gz".to_owned(), DeviceName),
            ("lpt\u{B9}.txt".to_owned(), DeviceName),
            // Characters other file systems read differently are checked in every segment before
            // the Unicode rules.
            ("cafe\u{301}/a:b".to_owned(), reserved(':')),
            (
                "a\u{E0000}".to_owned(),
                Unassigned {
                    code_point: '\u{E0000}',
                },
            ),
            // 256 bytes in 255 characters, the last unassigned: lengths are checked first.
            (format!("{}\u{378}", "a".repeat(254)), SegmentTooLong),
        ] {
            let err = PackagePath::try_new(&bad).unwrap_err();
            assert_eq!(err.problem, want, "{bad:?}");
        }
    }

    #[test]
    fn fold_key_matches_case_variants_only() {
        // `I` folds to `i`, not to the dotless `\u{131}` of the Turkic mappings (status T).
        assert_eq!(p("INDEX.md").fold_key(), p("index.md").fold_key());
        assert_eq!(p("Stra\u{DF}e").fold_key(), p("STRASSE").fold_key());
        assert_ne!(p("a").fold_key(), p("b").fold_key());
        // Case folding turns U+01F0 into `j` and a combining caron, which NFC composes again.
        assert_eq!(p("\u{01F0}").fold_key(), "\u{01F0}");
        // Full folding (status F), not simple folding (status S), which would give `\u{DF}`.
        assert_eq!(p("\u{1E9E}").fold_key(), "ss");
    }

    #[test]
    fn file_system_key_folds_case_and_drops_default_ignorables() {
        let rows = [
            ("ASCII case", ".GIT", ".git"),
            ("a long s", "ref\u{17F}", "refs"),
            ("a zero-width non-joiner", ".g\u{200C}it", ".git"),
            ("a right-to-left override", ".G\u{202E}IT", ".git"),
            ("an inhibit symmetric swapping", ".git\u{206A}", ".git"),
            ("a byte order mark", "\u{FEFF}.git", ".git"),
            ("a soft hyphen", ".g\u{AD}it", ".git"),
            ("a zero-width space", "HE\u{200B}AD", "head"),
            // Dropped before NFC, which the joiner would otherwise keep from composing `é`.
            (
                "a grapheme joiner before an accent",
                "e\u{34F}\u{301}",
                "\u{E9}",
            ),
            ("a code point HFS+ keeps", ".g\u{2010}it", ".g\u{2010}it"),
        ];
        for (case, name, key) in rows {
            assert_eq!(file_system_key(name), key, "{case}");
        }
    }

    #[test]
    fn hfs_key_folds_case_and_drops_only_what_hfs_ignores() {
        let rows = [
            ("ASCII case", ".AGENTS/Rules", ".agents/rules"),
            ("a zero-width non-joiner", "ru\u{200C}les", "rules"),
            (
                "a soft hyphen, which HFS+ keeps",
                "ru\u{AD}les",
                "ru\u{AD}les",
            ),
        ];
        for (case, name, key) in rows {
            assert_eq!(hfs_key(name), key, "{case}");
        }
    }

    #[test]
    fn parent_drops_the_last_segment() {
        assert_eq!(p("a/b/c").parent(), Some(p("a/b")));
        assert_eq!(p("a").parent(), None);
    }
}
