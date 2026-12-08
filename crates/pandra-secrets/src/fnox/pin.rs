//! The pinned fnox release: its version, the archives for each host, and their digests. The
//! provenance and the update procedure are in `data/fnox/README.md`.

/// The pinned version.
pub const FNOX_VERSION: &str = "1.48.0";
/// The oldest version a `[fnox] path` binary may have: the first that streams proxy responses and
/// keeps trailing newlines.
pub(crate) const MIN_FNOX_VERSION: (u64, u64, u64) = (1, 48, 0);

/// One release archive of the pinned version.
#[derive(Debug)]
pub(crate) struct FnoxAsset {
    /// The Rust target the archive is built for.
    pub(crate) target: &'static str,
    /// The archive's SHA-256, 64 lower-case hex digits.
    pub(crate) sha256: &'static str,
}

/// The archives of the pinned version, one per supported host.
pub(crate) const ASSETS: [FnoxAsset; 4] = [
    FnoxAsset {
        target: "aarch64-apple-darwin",
        sha256: "1b81153805a485072ecbeb14b2b2aaa24a9bfeb467002a7d725cbfc01cbb1811",
    },
    FnoxAsset {
        target: "x86_64-apple-darwin",
        sha256: "9c6f18cd64036d29d960b076aa635b637260c6b4b21a7bef92fb8ce06c4bc34c",
    },
    FnoxAsset {
        target: "aarch64-unknown-linux-musl",
        sha256: "1138ba8b1b51d8a5f842c7f67ecf1f758e4b8be66e296260df9e99e9b466c65f",
    },
    FnoxAsset {
        target: "x86_64-unknown-linux-musl",
        sha256: "d9da29473e94a3b9f3b65109657c6980d6a2c7c6fa59e10703dc5b713a5d9ce7",
    },
];

impl FnoxAsset {
    /// The digest as bytes.
    pub(crate) fn sha256_bytes(&self) -> [u8; 32] {
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(self.sha256.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).expect("the pinned digest is ASCII");
            *byte = u8::from_str_radix(pair, 16).expect("the pinned digest is hex");
        }
        bytes
    }
}

/// The archive for this host; Linux always takes the static musl build.
pub(crate) fn asset_for_host() -> Option<&'static FnoxAsset> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        _ => return None,
    };
    ASSETS.iter().find(|asset| asset.target == target)
}

/// Where the archive is downloaded from: `fnox-<target>.tar.gz` of the pinned release.
pub(crate) fn download_url(asset: &FnoxAsset) -> String {
    format!(
        "https://github.com/jdx/fnox/releases/download/v{FNOX_VERSION}/fnox-{}.tar.gz",
        asset.target
    )
}

/// The version `fnox --version` printed: the token after `fnox`, with a `-` or `+` suffix
/// ignored.
pub(crate) fn parse_version(output: &[u8]) -> Option<(u64, u64, u64)> {
    let text = std::str::from_utf8(output).ok()?;
    let mut tokens = text.split_whitespace();
    tokens.find(|&token| token == "fnox")?;
    let version = tokens.next()?;
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(str::parse::<u64>);
    let parsed = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing_rows() {
        for (output, expected) in [
            (&b"fnox 1.48.0\n"[..], Some((1, 48, 0))),
            (b"fnox 1.50.2-rc1\n", Some((1, 50, 2))),
            (b"fnox 2.0.1+build.5\n", Some((2, 0, 1))),
            (b"fnox 1.48\n", None),
            (b"fnox 1.48.0.1\n", None),
            (b"other 1.48.0\n", None),
            (b"garbage", None),
        ] {
            assert_eq!(
                parse_version(output),
                expected,
                "{}",
                String::from_utf8_lossy(output)
            );
        }
    }
}
