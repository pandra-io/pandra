//! The OCI artifact form of a package (specification section 9).

use pandra_package::{
    Digest, FileMode, Limits, MAX_JSON_BYTES, MAX_OCI_MANIFEST_BYTES, OciError, Package,
    PackagePath, Tree, parse_manifest, to_canonical_vec, verify,
};
use serde_json::{Value, json};

const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

/// The canonical OCI manifest of the package whose `agent.json` is `MINIMAL_AGENT_JSON`, written
/// by hand. The digests and sizes come from `shasum -a 256` and `wc -c` on the config and the
/// canonical archive, not from this crate.
const MINIMAL_MANIFEST: &str = concat!(
    r#"{"annotations":{"org.opencontainers.image.title":"reviewer"},"#,
    r#""artifactType":"application/vnd.agentpackage.agent.v1","#,
    r#""config":{"digest":"sha256:b428d08e7b8aebdf3e964e5a7a8a8cf14a2b624244e4ca1146c91b78ee1d884d","#,
    r#""mediaType":"application/vnd.agentpackage.agent.config.v1+json","size":89},"#,
    r#""layers":[{"digest":"sha256:2fdd8d50eba6652dcaf887c12e6c385d549566bb861d70808d725e3d7ad80261","#,
    r#""mediaType":"application/vnd.agentpackage.agent.content.v1.tar","size":2048}],"#,
    r#""mediaType":"application/vnd.oci.image.manifest.v1+json","schemaVersion":2}"#,
);

const MINIMAL_AGENT_JSON: &str = concat!(
    r#"{"$schema":"https://pandra.io/schemas/agent-package/0.1.0.schema.json","#,
    r#""name":"reviewer"}"#,
);

/// A package whose tree is `agent.json` with the given fields beyond `$schema` and `name`.
fn package(extra: &Value) -> Package {
    let mut value = json!({"$schema": SCHEMA, "name": "reviewer"});
    for (key, field) in extra.as_object().expect("extra is an object") {
        value[key] = field.clone();
    }
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        to_canonical_vec(&value).expect("serializes"),
        FileMode::Regular,
    )
    .expect("insert");
    Package::from_tree(tree).expect("package")
}

fn minimal() -> Package {
    package(&json!({}))
}

/// The manifest bytes of `package` after `edit` changes the parsed manifest.
fn edited(package: &Package, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut value: Value = serde_json::from_slice(package.to_oci().manifest_bytes()).expect("json");
    edit(&mut value);
    to_canonical_vec(&value).expect("serializes")
}

#[test]
fn to_oci_writes_the_canonical_manifest_config_and_layer() {
    let package = minimal();
    let oci = package.to_oci();
    assert_eq!(
        std::str::from_utf8(oci.manifest_bytes()).expect("utf-8"),
        MINIMAL_MANIFEST
    );
    assert_eq!(oci.digest(), Digest::sha256(MINIMAL_MANIFEST.as_bytes()));
    assert_eq!(oci.config(), MINIMAL_AGENT_JSON.as_bytes());
    assert_eq!(oci.layer(), package.to_archive());
}

#[test]
fn the_source_annotation_is_the_repository_url_of_the_provenance_source() {
    // provenance.source.uri -> annotation
    let cases = [
        // `https://` is written as recorded even on a recognized host, `.git` included.
        (
            "git+https://github.com/acme/agents.git",
            "https://github.com/acme/agents.git",
        ),
        (
            "git+ssh://git@github.com/acme/agents.git",
            "https://github.com/acme/agents",
        ),
        // User and port left out.
        (
            "git+ssh://git@gitlab.com:2222/group/sub/agents.git",
            "https://gitlab.com/group/sub/agents",
        ),
        ("git+ssh://git@codeberg.org/o/r", "https://codeberg.org/o/r"),
        // The host is recognized without regard to case and written in lowercase, and only one
        // `.git` is removed.
        (
            "git+ssh://git@BitBucket.ORG/o/r.git.git",
            "https://bitbucket.org/o/r.git",
        ),
        // A repository URL has no query.
        (
            "git+ssh://git@github.com/acme/agents.git?ref=main",
            "https://github.com/acme/agents",
        ),
        // `ssh://` on other hosts: only `git+` removed.
        (
            "git+ssh://git@git.example.com/team/agents.git",
            "ssh://git@git.example.com/team/agents.git",
        ),
    ];
    for (uri, annotation) in cases {
        let source = json!({"uri": uri, "revision": "9431a2a42bb7048b0f44f80bab5088e5afa1fc2b"});
        let oci = package(&json!({"provenance": {"source": source}})).to_oci();
        let manifest: Value = serde_json::from_slice(oci.manifest_bytes()).expect("json");
        assert_eq!(
            manifest["annotations"]["org.opencontainers.image.source"], annotation,
            "{uri}"
        );
    }
}

#[test]
fn verify_rejects_what_a_registry_could_tamper_with() {
    let package = minimal();
    let oci = package.to_oci();
    let limits = Limits::default();
    let config_size = edited(&package, |m| m["config"]["size"] = json!(80));

    // A layer that is not an archive: with a matching descriptor it fails as a package, and with
    // the original descriptor it fails on the blob check, so it is never parsed before that.
    let junk: &[u8] = b"junk";
    let junk_descriptor = edited(&package, |m| {
        m["layers"][0]["digest"] = json!(Digest::sha256(junk).to_string());
        m["layers"][0]["size"] = json!(junk.len());
    });

    let cases = [
        ("junk layer, matching", &junk_descriptor, oci.config(), junk),
        (
            "junk layer, original",
            &oci.manifest_bytes().to_vec(),
            oci.config(),
            junk,
        ),
        ("config size", &config_size, oci.config(), oci.layer()),
    ];
    let errors: Vec<OciError> = cases
        .iter()
        .map(|(name, manifest, config, layer)| {
            verify(manifest, config, layer, &limits).expect_err(&format!("{name} is rejected"))
        })
        .collect();
    assert!(matches!(errors[0], OciError::Package(_)));
    assert!(matches!(
        errors[1],
        OciError::SizeMismatch { blob: "layer" }
    ));
    assert!(matches!(
        errors[2],
        OciError::SizeMismatch { blob: "config" }
    ));
}

#[test]
fn the_oci_manifest_of_a_manifest_at_the_json_limit_fits_its_own_limit() {
    // The annotations copy the description, so the OCI manifest is longer than `agent.json`.
    let oci = package(&json!({"description": "x".repeat(MAX_JSON_BYTES - 200)})).to_oci();
    assert!(oci.manifest_bytes().len() > MAX_JSON_BYTES);
    parse_manifest(oci.manifest_bytes()).expect("the manifest is within its limit");
}

#[test]
fn verify_limits_the_json_it_reads() {
    let oci = minimal().to_oci();
    let big = |len: usize| vec![b' '; len + 1];
    assert!(matches!(
        verify(
            &big(MAX_OCI_MANIFEST_BYTES),
            oci.config(),
            oci.layer(),
            &Limits::default()
        ),
        Err(OciError::TooLarge {
            what: "manifest",
            ..
        })
    ));
    assert!(matches!(
        verify(
            oci.manifest_bytes(),
            &big(MAX_JSON_BYTES),
            oci.layer(),
            &Limits::default()
        ),
        Err(OciError::TooLarge { what: "config", .. })
    ));
}

#[test]
fn parse_manifest_names_the_field_that_cannot_be_a_package_manifest() {
    let package = minimal();
    let two_layers = edited(&package, |m| {
        let layer = m["layers"][0].clone();
        m["layers"].as_array_mut().expect("array").push(layer);
    });
    let wrong_schema = edited(&package, |m| m["schemaVersion"] = json!(3));
    let wrong_media = edited(&package, |m| m["mediaType"] = json!("application/json"));
    let wrong_artifact = edited(&package, |m| m["artifactType"] = json!("application/x"));
    let spaced = MINIMAL_MANIFEST.replacen(r#""schemaVersion":2"#, r#""schemaVersion": 2"#, 1);

    let rejected = |bytes: &[u8]| parse_manifest(bytes).expect_err("rejected");
    assert!(matches!(
        rejected(&wrong_schema),
        OciError::Field {
            field: "schemaVersion"
        }
    ));
    assert!(matches!(
        rejected(&wrong_media),
        OciError::Field { field: "mediaType" }
    ));
    assert!(matches!(
        rejected(&wrong_artifact),
        OciError::Field {
            field: "artifactType"
        }
    ));
    assert!(matches!(
        rejected(&two_layers),
        OciError::LayerCount { found: 2 }
    ));
    assert!(matches!(rejected(b"not json"), OciError::Json(_)));
    assert!(matches!(rejected(spaced.as_bytes()), OciError::Json(_)));

    let parsed = parse_manifest(MINIMAL_MANIFEST.as_bytes()).expect("parses");
    assert_eq!(parsed.layer.size, 2048);
    assert_eq!(
        parsed.config.media_type,
        "application/vnd.agentpackage.agent.config.v1+json"
    );
}
