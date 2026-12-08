//! The helpers for vendors that publish their releases on GitHub: the newest stable tag and a
//! line of a `SHA256SUMS` file.

use pandra_harness::managed::github::{expected, latest_tag};
use pandra_harness::managed::{ArtifactDigest, Expected};

/// The digest `[0xab; 32]` in hex.
const DIGEST: &str = "abababababababababababababababababababababababababababababababab";
/// Another asset's digest.
const OTHER: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

#[test]
fn github_release_helpers() {
    let tag = latest_tag(
        br#"{"tag_name":"rust-v0.167.1","name":"0.167.1"}"#,
        "rust-v",
    )
    .expect("a tag with the prefix");
    assert_eq!(tag.as_str(), "0.167.1");

    // Valid answers of exactly 1 MiB and of one byte more.
    let sized = |len: usize| {
        let head = r#"{"tag_name":"rust-v0.167.1","body":""#;
        let tail = r#""}"#;
        format!("{head}{}{tail}", "x".repeat(len - head.len() - tail.len()))
    };
    let at_bound = sized(1024 * 1024);
    let over = sized(1024 * 1024 + 1);
    assert_eq!(
        latest_tag(at_bound.as_bytes(), "rust-v")
            .expect("an answer of 1 MiB")
            .as_str(),
        "0.167.1"
    );
    let refused: [(&str, &[u8]); 5] = [
        ("another prefix", br#"{"tag_name":"v0.167.1"}"#),
        ("no tag_name", br#"{"name":"0.167.1"}"#),
        (
            "a tag that is not a version",
            br#"{"tag_name":"rust-v0.167.1-alpha.2"}"#,
        ),
        ("not JSON", b"rust-v0.167.1"),
        ("over 1 MiB", over.as_bytes()),
    ];
    for (name, body) in refused {
        assert!(latest_tag(body, "rust-v").is_err(), "{name}");
    }

    let sums = format!(
        "{OTHER}  codex-package-x86_64-apple-darwin.tar.gz\n{DIGEST}  codex-package-x86_64-unknown-linux-musl.tar.gz\n"
    );
    assert_eq!(
        expected(
            sums.as_bytes(),
            "codex-package-x86_64-unknown-linux-musl.tar.gz"
        ),
        Ok(Expected {
            digest: ArtifactDigest::Sha256([0xab; 32]),
            size: None,
            artifact_url: None,
        })
    );
    let missing = expected(sums.as_bytes(), "codex-package-aarch64-apple-darwin.tar.gz")
        .expect_err("no line for the asset");
    assert!(
        missing.contains("codex-package-aarch64-apple-darwin.tar.gz"),
        "{missing}"
    );
}
