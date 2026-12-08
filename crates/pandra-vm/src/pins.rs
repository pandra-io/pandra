//! The pins of a VM's parts: the committed `PIN` files and the guest's build variable, each checked
//! to name a package of the repository owner's `ghcr.io` namespace by digest.

/// A part pinned as an OCI reference by digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OciPin {
    /// The part's version: the kernel's, or Pandra's for the guest.
    pub version: &'static str,
    /// `ghcr.io/<owner>/<package>@sha256:<64 lowercase hexadecimal digits>`.
    pub reference: &'static str,
}

/// What this build of Pandra pins for a VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmPins {
    /// The kernel, `vm-kernel`.
    pub kernel: OciPin,
    /// The guest's Pandra, `pandra-guest`, pinned only in a release build.
    pub guest: Option<OciPin>,
    /// `ghcr.io/<owner>/vm-base@sha256:<64 lowercase hexadecimal digits>`.
    pub base_image: &'static str,
}

/// Why a pin does not parse, naming the key that is missing or invalid.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParsePinError {
    Missing { key: &'static str },
    Invalid { key: &'static str },
}

/// The registry every pin names.
const REGISTRY: &[u8] = b"ghcr.io/";
/// What precedes the digest of a reference by digest.
const DIGEST: &[u8] = b"@sha256:";
/// The number of lowercase hexadecimal digits of a SHA-256 digest.
const DIGEST_DIGITS: usize = 64;

/// Parses the kernel's `PIN` text, the base image's, and the guest's variable.
pub(crate) fn parse(
    repository: &str,
    kernel: &'static str,
    base: &'static str,
    guest: Option<&'static str>,
) -> Result<VmPins, ParsePinError> {
    let owner = owner(repository.as_bytes());
    let names = |value: &str, package: &[u8]| match owner {
        Some(owner) => is_reference(value.as_bytes(), owner, package),
        None => false,
    };

    let mut version = None;
    let mut image = None;
    for line in kernel.lines() {
        let (key, value, slot, valid) = match line.split_once('=') {
            Some(("version", value)) => (
                "version",
                value,
                &mut version,
                !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            ),
            Some(("image", value)) => ("image", value, &mut image, names(value, b"vm-kernel")),
            _ => return Err(ParsePinError::Invalid { key: "line" }),
        };
        if !valid || slot.is_some() {
            return Err(ParsePinError::Invalid { key });
        }
        *slot = Some(value);
    }
    let kernel = OciPin {
        version: version.ok_or(ParsePinError::Missing { key: "version" })?,
        reference: image.ok_or(ParsePinError::Missing { key: "image" })?,
    };

    let mut lines = base.lines();
    let base_image = match (lines.next(), lines.next()) {
        (Some(line), None) if names(line, b"vm-base") => line,
        _ => return Err(ParsePinError::Invalid { key: "image" }),
    };

    if !guest_image_is_valid(guest, repository) {
        return Err(ParsePinError::Invalid {
            key: "PANDRA_GUEST_IMAGE",
        });
    }
    let guest = guest.map(|reference| OciPin {
        version: env!("CARGO_PKG_VERSION"),
        reference,
    });

    Ok(VmPins {
        kernel,
        guest,
        base_image,
    })
}

/// Whether the guest's variable is unset, or the guest's package of `repository`'s owner by digest.
pub(crate) const fn guest_image_is_valid(value: Option<&str>, repository: &str) -> bool {
    match (value, owner(repository.as_bytes())) {
        (None, _) => true,
        (Some(value), Some(owner)) => is_reference(value.as_bytes(), owner, b"pandra-guest"),
        (Some(_), None) => false,
    }
}

/// The owner of `https://github.com/<owner>/<name>`, or `None` for any other form.
const fn owner(repository: &[u8]) -> Option<&[u8]> {
    let Some(path) = strip_prefix(repository, b"https://github.com/") else {
        return None;
    };
    let (owner, rest) = path.split_at(position(path, b'/'));
    let Some(name) = strip_prefix(rest, b"/") else {
        return None;
    };
    if owner.is_empty() || name.is_empty() || position(name, b'/') < name.len() {
        return None;
    }
    Some(owner)
}

/// The index of the first `byte` in `bytes`, or its length when there is none.
const fn position(bytes: &[u8], byte: u8) -> usize {
    let mut i = 0;
    while i < bytes.len() && bytes[i] != byte {
        i += 1;
    }
    i
}

/// Whether `value` is exactly `ghcr.io/<owner>/<package>@sha256:<64 lowercase hexadecimal
/// digits>`, with `owner` in lowercase: the repository's owner may have capitals, which an OCI
/// repository name may not.
const fn is_reference(value: &[u8], owner: &[u8], package: &[u8]) -> bool {
    let Some(rest) = strip_prefix(value, REGISTRY) else {
        return false;
    };
    let Some((named, rest)) = rest.split_at_checked(owner.len()) else {
        return false;
    };
    let mut i = 0;
    while i < named.len() {
        if named[i] != owner[i].to_ascii_lowercase() {
            return false;
        }
        i += 1;
    }
    let Some(rest) = strip_prefix(rest, b"/") else {
        return false;
    };
    let Some(rest) = strip_prefix(rest, package) else {
        return false;
    };
    let Some(digits) = strip_prefix(rest, DIGEST) else {
        return false;
    };
    if digits.len() != DIGEST_DIGITS {
        return false;
    }
    let mut i = 0;
    while i < digits.len() {
        if !matches!(digits[i], b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        i += 1;
    }
    true
}

/// `value` without `prefix`, or `None` when it does not start with it.
const fn strip_prefix<'value>(value: &'value [u8], prefix: &[u8]) -> Option<&'value [u8]> {
    let Some((head, rest)) = value.split_at_checked(prefix.len()) else {
        return None;
    };
    let mut i = 0;
    while i < head.len() {
        if head[i] != prefix[i] {
            return None;
        }
        i += 1;
    }
    Some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPOSITORY: &str = "https://github.com/Example/pandra";
    const KERNEL: &str = "version=6.18.60\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const BASE: &str = "ghcr.io/example/vm-base@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\n";
    const GUEST: &str = "ghcr.io/example/pandra-guest@sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    struct Row {
        name: &'static str,
        repository: &'static str,
        kernel: &'static str,
        base: &'static str,
        guest: Option<&'static str>,
        expected: Result<VmPins, ParsePinError>,
    }

    const KERNEL_PIN: OciPin = OciPin {
        version: "6.18.60",
        reference: "ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    };
    const BASE_IMAGE: &str = "ghcr.io/example/vm-base@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// The valid row, which every other row changes in one input.
    const fn valid(name: &'static str) -> Row {
        Row {
            name,
            repository: REPOSITORY,
            kernel: KERNEL,
            base: BASE,
            guest: None,
            expected: Ok(VmPins {
                kernel: KERNEL_PIN,
                guest: None,
                base_image: BASE_IMAGE,
            }),
        }
    }

    const IMAGE_INVALID: ParsePinError = ParsePinError::Invalid { key: "image" };
    const GUEST_INVALID: ParsePinError = ParsePinError::Invalid {
        key: "PANDRA_GUEST_IMAGE",
    };

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table of rows")]
    fn parse_rows() {
        let rows = [
            valid("valid"),
            Row {
                kernel: "version=6.18.60\n",
                expected: Err(ParsePinError::Missing { key: "image" }),
                ..valid("kernel without image")
            },
            Row {
                kernel: "image=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(ParsePinError::Missing { key: "version" }),
                ..valid("kernel without version")
            },
            Row {
                kernel: "version=6.18.60-rc1\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(ParsePinError::Invalid { key: "version" }),
                ..valid("kernel version not digits and dots")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel with image twice")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-kernel:6.18.60-1\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel by tag")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel digest of 63 digits")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-kernel@sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel digest in uppercase")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/other/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel of another owner")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/Example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel owner in uppercase")
            },
            Row {
                kernel: "version=6.18.60\nimage=docker.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel on another registry")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-base@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                expected: Err(IMAGE_INVALID),
                ..valid("kernel of another package")
            },
            Row {
                kernel: "version=6.18.60\nimage=ghcr.io/example/vm-kernel@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\nextra=1\n",
                expected: Err(ParsePinError::Invalid { key: "line" }),
                ..valid("kernel with a third line")
            },
            Row {
                base: "ghcr.io/example/vm-base:2026.11.30\n",
                expected: Err(IMAGE_INVALID),
                ..valid("base by tag")
            },
            Row {
                base: "ghcr.io/other/vm-base@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\n",
                expected: Err(IMAGE_INVALID),
                ..valid("base of another owner")
            },
            Row {
                base: "ghcr.io/example/vm-base@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\nghcr.io/example/vm-base@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\n",
                expected: Err(IMAGE_INVALID),
                ..valid("base with a second line")
            },
            Row {
                guest: Some(GUEST),
                expected: Ok(VmPins {
                    kernel: KERNEL_PIN,
                    guest: Some(OciPin {
                        version: env!("CARGO_PKG_VERSION"),
                        reference: "ghcr.io/example/pandra-guest@sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
                    }),
                    base_image: BASE_IMAGE,
                }),
                ..valid("guest")
            },
            Row {
                guest: Some(""),
                expected: Err(GUEST_INVALID),
                ..valid("guest empty")
            },
            Row {
                guest: Some("abc"),
                expected: Err(GUEST_INVALID),
                ..valid("guest not a reference")
            },
            Row {
                guest: Some(
                    "ghcr.io/other/pandra-guest@sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
                ),
                expected: Err(GUEST_INVALID),
                ..valid("guest of another owner")
            },
            Row {
                guest: Some("ghcr.io/example/pandra-guest:0.1.0"),
                expected: Err(GUEST_INVALID),
                ..valid("guest by tag")
            },
            Row {
                guest: Some(
                    "ghcr.io/example/pandra-guest@sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff0",
                ),
                expected: Err(GUEST_INVALID),
                ..valid("guest digest of 65 digits")
            },
            Row {
                repository: "https://example.com/x",
                expected: Err(IMAGE_INVALID),
                ..valid("repository not on GitHub")
            },
        ];
        for row in rows {
            assert_eq!(
                parse(row.repository, row.kernel, row.base, row.guest),
                row.expected,
                "row {}",
                row.name
            );
        }
    }
}
