//! How a replaced installed reference is shown.

use pandra_package::Digest;
use pandra_protocol::Replaced;

#[test]
fn a_replaced_reference_is_shown_with_its_version() {
    let rows = [
        (
            "a_version",
            Some("1.0.0"),
            "ghcr.io/acme/reviewer:1.0.0 1.0.0",
        ),
        ("no_version", None, "ghcr.io/acme/reviewer:1.0.0"),
    ];
    for (row, version, expected) in rows {
        let replaced = Replaced {
            reference: "ghcr.io/acme/reviewer:1.0.0".to_owned(),
            version: version.map(str::to_owned),
            package_digest: Digest::sha256(b"a"),
            package_deleted: true,
        };

        assert_eq!(replaced.shown(), expected, "{row}");
    }
}
