//! The guest of a build that takes it from its release: the release's checksum file and archive,
//! what is refused and left behind when either cannot be used, and that a local guest never takes
//! the release guest's key.

use std::time::Duration;

use pandra_test_support::{TarEntry, tar_gz};

use super::*;
use crate::OperationLimits;

/// The download path of the fixture's release, as GitHub lays out a release's downloads.
pub(super) const RELEASE_PATH: &str = "/pandra-io/pandra/releases/download/v0.1.0";
const SUMS_PATH: &str = "/pandra-io/pandra/releases/download/v0.1.0/sha256.sum";
const ARCHIVE_PATH: &str =
    "/pandra-io/pandra/releases/download/v0.1.0/pandra-aarch64-unknown-linux-musl.tar.gz";
/// Where the archive's path redirects, as GitHub redirects to its asset host.
const ASSET_PATH: &str = "/assets/guest";

/// What the guest's release server answers for the checksum file and for the archive.
#[derive(Debug, Clone)]
pub(super) struct Release {
    sums: HttpResponse,
    archive: HttpResponse,
}

impl Release {
    /// The release as published: its checksum file lists the archive, which holds this build's
    /// guest.
    pub(super) fn published() -> Self {
        Self::listing(&archive_of(&release_binary()))
    }

    /// A release whose checksum file lists `archive` with its own SHA-256.
    fn listing(archive: &[u8]) -> Self {
        Self {
            sums: HttpResponse::new(200).body(sums_listing(archive)),
            archive: HttpResponse::new(200).body(archive.to_vec()),
        }
    }
}

/// The guest's release server: the checksum file, the archive's path redirecting to the asset,
/// the asset, and 404 for anything else.
pub(super) fn release_handler(
    release: Release,
) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
    move |request| match request.path.as_str() {
        SUMS_PATH => release.sums.clone(),
        ARCHIVE_PATH => HttpResponse::new(302).header("Location", ASSET_PATH),
        ASSET_PATH => release.archive.clone(),
        _ => HttpResponse::new(404),
    }
}

/// This build's guest as the release's archive holds it; the offset keeps the whole tag.
fn release_binary() -> Vec<u8> {
    elf(AARCH64, &own_marker(), 128, b"guest-of-the-release")
}

/// The archive as `dist/package.sh` lays it out, a README first and then `binary` as `pandra`.
fn archive_of(binary: &[u8]) -> Vec<u8> {
    tar_gz(&[
        TarEntry::File {
            path: "pandra-aarch64-unknown-linux-musl/README.md",
            mode: 0o644,
            bytes: b"readme-of-the-archive",
        },
        TarEntry::File {
            path: "pandra-aarch64-unknown-linux-musl/pandra",
            mode: 0o755,
            bytes: binary,
        },
    ])
}

/// The line of another platform's archive in `sha256sum`'s form.
fn other_line() -> String {
    format!("{}  pandra-aarch64-apple-darwin.tar.gz\n", "ab".repeat(32))
}

/// A checksum file that lists another platform's archive, then `archive` as the guest's.
fn sums_listing(archive: &[u8]) -> String {
    format!(
        "{}{}  pandra-aarch64-unknown-linux-musl.tar.gz\n",
        other_line(),
        Digest::sha256(archive).hex()
    )
}

/// Whether `bytes` hold `needle`.
fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// The names under the data directory's `vm/guest`.
fn stored_guests(cx: &Context) -> Vec<String> {
    let Ok(entries) = fs::read_dir(data(cx).join("vm/guest")) else {
        return Vec::new();
    };
    entries
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect()
}

#[tokio::test]
async fn the_guest_comes_from_its_release() {
    let fixture = Fixture::new();
    let home = fixture.temp.path().join("home");
    fs::create_dir_all(home.join(".docker")).expect("the docker directory");
    fs::write(
        home.join(".netrc"),
        "machine localhost login u password p\n",
    )
    .expect("netrc");
    let host = fixture
        .guest_url
        .trim_start_matches("https://")
        .split('/')
        .next()
        .expect("a host")
        .to_owned();
    // `u:p`, as `docker login` writes it.
    let config = json!({"auths": {host: {"auth": "dTpw"}}});
    fs::write(home.join(".docker/config.json"), config.to_string()).expect("docker's config");
    let cx = fixture.cx(NetworkMode::Online);

    let ready = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched");

    let expected = Digest::sha256(&[b"pandra-release-guest:".as_slice(), &own_marker()].concat());
    assert_eq!(
        store(&cx).initrd(&expected).expect("lookup"),
        Some(ready.initrd.clone())
    );
    let initrd = fs::read(&ready.initrd).expect("the RAM disk");
    assert!(holds(&initrd, b"guest-of-the-release"), "the guest");
    assert!(!holds(&initrd, b"readme-of-the-archive"), "not the README");
    let requests = fixture.guest_requests();
    let paths: Vec<&str> = requests
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(paths, [SUMS_PATH, ARCHIVE_PATH, ASSET_PATH]);
    assert!(
        requests
            .iter()
            .all(|request| request.header("authorization").is_none()),
        "{requests:?}"
    );
}

/// One way a release's guest cannot be used, and what its refusal holds.
struct Refused {
    name: &'static str,
    release: Release,
    /// The archive's bound, when the row sets one below the real bound.
    archive_bytes: Option<u64>,
    code: ErrorCode,
    /// What the message holds, each a path on the guest server or a word.
    holds: &'static [&'static str],
    /// Whether the archive was requested.
    archive_requested: bool,
    /// The error's `details`.
    details: Option<Value>,
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn a_release_guest_that_cannot_be_used_is_not_kept() {
    let published = Release::published();
    let other = archive_of(&elf(AARCH64, &own_marker(), 128, b"another-archive"));
    let linked_binary = tar_gz(&[
        TarEntry::File {
            path: "pandra-aarch64-unknown-linux-musl/real-pandra",
            mode: 0o755,
            bytes: &release_binary(),
        },
        TarEntry::Symlink {
            path: "pandra-aarch64-unknown-linux-musl/pandra",
            target: "real-pandra",
        },
    ]);
    let hard_linked_binary = tar_gz(&[
        TarEntry::File {
            path: "pandra-aarch64-unknown-linux-musl/real-pandra",
            mode: 0o755,
            bytes: &release_binary(),
        },
        TarEntry::Hardlink {
            path: "pandra-aarch64-unknown-linux-musl/pandra",
            target: "pandra-aarch64-unknown-linux-musl/real-pandra",
        },
    ]);
    let dangling_link = tar_gz(&[TarEntry::Hardlink {
        path: "pandra-aarch64-unknown-linux-musl/pandra",
        target: "pandra-aarch64-unknown-linux-musl/real-pandra",
    }]);
    let linked_directory = tar_gz(&[
        TarEntry::File {
            path: "elsewhere/pandra",
            mode: 0o755,
            bytes: &release_binary(),
        },
        TarEntry::Symlink {
            path: "pandra-aarch64-unknown-linux-musl",
            target: "elsewhere",
        },
    ]);
    let rows = [
        Refused {
            name: "sums missing",
            release: Release {
                sums: HttpResponse::new(404),
                ..published.clone()
            },
            archive_bytes: None,
            code: ErrorCode::SourceUnreachable,
            holds: &[SUMS_PATH],
            archive_requested: false,
            details: Some(json!({"status": 404})),
        },
        Refused {
            name: "sums endless",
            release: Release {
                sums: HttpResponse::endless(),
                ..published.clone()
            },
            archive_bytes: None,
            code: ErrorCode::SourceTooLarge,
            holds: &[SUMS_PATH],
            archive_requested: false,
            details: None,
        },
        Refused {
            name: "no line",
            release: Release {
                sums: HttpResponse::new(200).body(other_line()),
                ..published.clone()
            },
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[SUMS_PATH, "[vm] guest"],
            archive_requested: false,
            details: None,
        },
        Refused {
            name: "differs",
            release: Release {
                archive: HttpResponse::new(200).body(other.clone()),
                ..published.clone()
            },
            archive_bytes: None,
            code: ErrorCode::DigestMismatch,
            holds: &[ARCHIVE_PATH],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "endless archive",
            release: Release {
                archive: HttpResponse::endless(),
                ..published.clone()
            },
            archive_bytes: Some(1 << 20),
            code: ErrorCode::SourceTooLarge,
            holds: &[ARCHIVE_PATH],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "not an archive",
            release: Release::listing(b"not a gzipped tar file"),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "cannot be unpacked", "[vm] guest"],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "linked binary",
            release: Release::listing(&linked_binary),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "[vm] guest"],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "hard-linked binary",
            release: Release::listing(&hard_linked_binary),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "[vm] guest"],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "dangling hard link",
            release: Release::listing(&dangling_link),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "[vm] guest"],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "linked directory",
            release: Release::listing(&linked_directory),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "[vm] guest"],
            archive_requested: true,
            details: None,
        },
        Refused {
            name: "another build",
            release: Release::listing(&archive_of(&elf(
                AARCH64,
                &marker("0.0.1", "0123"),
                64,
                b"other",
            ))),
            archive_bytes: None,
            code: ErrorCode::VmAssetMissing,
            holds: &[ARCHIVE_PATH, "another build", "[vm] guest"],
            archive_requested: true,
            details: None,
        },
    ];
    for row in rows {
        let name = row.name;
        let fixture = Fixture::with_release(row.release);
        let cx = fixture.cx_limited(OperationLimits {
            guest_download_bytes: row.archive_bytes.unwrap_or(512 << 20),
            ..OperationLimits::default()
        });

        let error = tokio::time::timeout(
            Duration::from_secs(30),
            ensure_with(&cx, &fixture.want(), &fixture.pins()),
        )
        .await
        .unwrap_or_else(|_| panic!("{name}: timed out"))
        .expect_err(name);

        let object = error.to_error_object();
        assert_eq!(object.code, row.code, "{name}: {error:?}");
        for held in row.holds {
            assert!(
                object.message.contains(held),
                "{name}: {held}: {}",
                object.message
            );
        }
        assert_eq!(object.remediation, Vec::new(), "{name}");
        assert_eq!(object.details, row.details, "{name}");
        let paths: Vec<String> = fixture
            .guest_requests()
            .into_iter()
            .map(|request| request.path)
            .collect();
        assert_eq!(
            paths.iter().any(|path| path == ARCHIVE_PATH),
            row.archive_requested,
            "{name}: {paths:?}"
        );
        assert_eq!(stored_guests(&cx), Vec::<String>::new(), "{name}");
        assert_eq!(tmp(&cx, "vm-"), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn a_local_guest_never_takes_the_release_guest_s_place() {
    let fixture = Fixture::new();
    let local = fixture.temp.path().join("pandra-linux");
    // The input of the release guest's key, so a local key of the file's plain SHA-256 is that key.
    fs::write(
        &local,
        [b"pandra-release-guest:".as_slice(), &own_marker()].concat(),
    )
    .expect("write");
    let cx = fixture.cx(NetworkMode::Online);
    let configured = VmAssets {
        guest_override: Some(local),
        ..fixture.want()
    };
    let first = ensure_with(&cx, &configured, &fixture.pins())
        .await
        .expect("the local guest");
    let before = fixture.marks();

    let second = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("the release's guest");

    let requests = fixture.requests_since(before);
    assert!(
        requests.iter().any(|path| path == SUMS_PATH),
        "{requests:?}"
    );
    assert_ne!(first.initrd, second.initrd);
}
