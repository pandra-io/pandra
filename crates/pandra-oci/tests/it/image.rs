//! Container images against the in-process registry: resolving an index or a manifest to the
//! `linux/arm64` image, and streaming its layers to files.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_oci::{
    ImageConfig, ImageManifest, ImageProblem, LayerCompression, LayerDescriptor, OciClientError,
};
use pandra_package::{Digest, MAX_OCI_MANIFEST_BYTES};
use pandra_protocol::OciReference;
use pandra_test_support::{FakeOciRegistry, HttpResponse, TempDir, TlsServer};
use serde_json::{Value, json};

use crate::client::{Fixture, REPOSITORY, authorizations, basic_registry};

const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

/// The media types of one image: the manifest's and the configuration's.
#[derive(Clone, Copy)]
struct Types {
    manifest: &'static str,
    config: &'static str,
}

const OCI: Types = Types {
    manifest: OCI_MANIFEST,
    config: OCI_CONFIG,
};
const DOCKER: Types = Types {
    manifest: DOCKER_MANIFEST,
    config: DOCKER_CONFIG,
};

fn reference(fixture: &Fixture, tag: Option<&str>, digest: Option<Digest>) -> OciReference {
    let url = fixture.server.url("");
    OciReference {
        registry: url.trim_start_matches("http://").to_owned(),
        repository: REPOSITORY.to_owned(),
        tag: tag.map(str::to_owned),
        digest,
    }
}

fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("JSON")
}

/// Stores a configuration and returns its descriptor's JSON.
fn put_config(registry: &FakeOciRegistry, media_type: &str, config: &Value) -> Value {
    let bytes = json_bytes(config);
    let digest = registry.put_blob(REPOSITORY, &bytes);
    json!({"mediaType": media_type, "digest": digest.to_string(), "size": bytes.len()})
}

/// Stores a manifest of `types` with the given layers (media type and blob) and configuration,
/// under `tag`, and returns its digest and size.
fn put_manifest(
    registry: &FakeOciRegistry,
    tag: &str,
    types: Types,
    layers: &[(&str, &[u8])],
    config: &Value,
) -> (Digest, usize) {
    let layers: Vec<Value> = layers
        .iter()
        .map(|(media_type, blob)| {
            let digest = registry.put_blob(REPOSITORY, blob);
            json!({"mediaType": media_type, "digest": digest.to_string(), "size": blob.len()})
        })
        .collect();
    let bytes = json_bytes(&json!({
        "schemaVersion": 2,
        "mediaType": types.manifest,
        "config": put_config(registry, types.config, config),
        "layers": layers,
    }));
    let digest = registry.put_manifest(REPOSITORY, tag, types.manifest, &bytes);
    (digest, bytes.len())
}

/// A configuration for `architecture` on Linux with one layer, an environment, and the base
/// image's label.
fn config(architecture: &str) -> Value {
    json!({
        "os": "linux",
        "architecture": architecture,
        "config": {
            "Env": ["PATH=/usr/bin", "NO_EQUALS", "LANG=C.UTF-8=x"],
            "Labels": {"io.pandra.vm-base": "1"},
            "Entrypoint": ["/bin/sh"],
        },
        "rootfs": {"type": "layers", "diff_ids": [Digest::sha256(b"tar").to_string()]},
    })
}

/// Stores the image for `architecture`, one gzip layer `layer`, and returns what resolving it
/// gives and its size.
fn image(
    registry: &FakeOciRegistry,
    tag: &str,
    types: Types,
    architecture: &str,
    layer: &[u8],
) -> (ImageManifest, usize) {
    let (digest, size) = put_manifest(
        registry,
        tag,
        types,
        &[(OCI_GZIP, layer)],
        &config(architecture),
    );
    let manifest = ImageManifest {
        digest,
        config: ImageConfig {
            env: vec![
                ("PATH".to_owned(), "/usr/bin".to_owned()),
                ("LANG".to_owned(), "C.UTF-8=x".to_owned()),
            ],
            labels: BTreeMap::from([("io.pandra.vm-base".to_owned(), "1".to_owned())]),
            diff_ids: vec![Digest::sha256(b"tar")],
        },
        layers: vec![LayerDescriptor {
            digest: Digest::sha256(layer),
            size: u64::try_from(layer.len()).expect("fits"),
            compression: LayerCompression::Gzip,
        }],
    };
    (manifest, size)
}

/// One entry of an index: the manifest's media type, digest, and size, and its platform's
/// architecture and variant.
fn entry(
    media_type: &str,
    digest: &Digest,
    size: usize,
    architecture: &str,
    variant: Option<&str>,
) -> Value {
    let mut platform = json!({"os": "linux", "architecture": architecture});
    if let Some(variant) = variant {
        platform["variant"] = json!(variant);
    }
    json!({"mediaType": media_type, "digest": digest.to_string(), "size": size, "platform": platform})
}

fn put_index(registry: &FakeOciRegistry, tag: &str, media_type: &str, entries: &[Value]) -> Digest {
    let bytes =
        json_bytes(&json!({"schemaVersion": 2, "mediaType": media_type, "manifests": entries}));
    registry.put_manifest(REPOSITORY, tag, media_type, &bytes)
}

/// One document that is both an index whose arm64 entry is a manifest and that manifest's own
/// configuration and layers, served under `media_type`; it is refused whatever the type.
fn polyglot(f: &Fixture, media_type: &str) -> (OciReference, Expected) {
    let (arm, arm_size) = image(&f.registry, "arm", OCI, "arm64", b"arm layer");
    let layer = f.registry.put_blob(REPOSITORY, b"other layer");
    let bytes = json_bytes(&json!({
        "schemaVersion": 2,
        "manifests": [entry(OCI_MANIFEST, &arm.digest, arm_size, "arm64", None)],
        "config": put_config(&f.registry, OCI_CONFIG, &config("arm64")),
        "layers": [{"mediaType": OCI_GZIP, "digest": layer.to_string(), "size": 11}],
    }));
    let digest = f.registry.put_manifest(REPOSITORY, "1", media_type, &bytes);
    (
        reference(f, None, Some(digest)),
        Expected::Error(|e| {
            matches!(
                e,
                OciClientError::ImageUnsupported(ImageProblem::NotAnImage { .. })
            )
        }),
    )
}

/// The `Accept` of every manifest request: the four image types.
const IMAGE_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";

/// What a row expects: the manifest, or an error it matches.
enum Expected {
    Image(Box<ImageManifest>),
    Error(fn(&OciClientError) -> bool),
}

/// A row stores its image in the registry and returns the reference to resolve and what it
/// should give.
type Setup = fn(&Fixture) -> (OciReference, Expected);

fn tagged(fixture: &Fixture) -> OciReference {
    reference(fixture, Some("1"), None)
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn resolve() {
    let rows: [(&str, Setup); 19] = [
        ("resolve_oci_index", |f| {
            let (amd, amd_size) = image(&f.registry, "amd", OCI, "amd64", b"amd layer");
            let (arm, arm_size) = image(&f.registry, "arm", OCI, "arm64", b"arm layer");
            put_index(
                &f.registry,
                "1",
                OCI_INDEX,
                &[
                    entry(OCI_MANIFEST, &amd.digest, amd_size, "amd64", None),
                    entry(OCI_MANIFEST, &arm.digest, arm_size, "arm64", Some("v8")),
                ],
            );
            (tagged(f), Expected::Image(Box::new(arm)))
        }),
        ("resolve_docker_list", |f| {
            let (amd, amd_size) = image(&f.registry, "amd", DOCKER, "amd64", b"amd layer");
            let (arm, arm_size) = image(&f.registry, "arm", DOCKER, "arm64", b"arm layer");
            put_index(
                &f.registry,
                "1",
                DOCKER_LIST,
                &[
                    entry(DOCKER_MANIFEST, &amd.digest, amd_size, "amd64", None),
                    entry(DOCKER_MANIFEST, &arm.digest, arm_size, "arm64", None),
                ],
            );
            (tagged(f), Expected::Image(Box::new(arm)))
        }),
        ("resolve_single_manifest", |f| {
            let (arm, _) = image(&f.registry, "1", OCI, "arm64", b"arm layer");
            (tagged(f), Expected::Image(Box::new(arm)))
        }),
        ("resolve_first_match_wins", |f| {
            let (first, first_size) = image(&f.registry, "a", OCI, "arm64", b"first");
            let (second, second_size) = image(&f.registry, "b", OCI, "arm64", b"second");
            put_index(
                &f.registry,
                "1",
                OCI_INDEX,
                &[
                    entry(OCI_MANIFEST, &first.digest, first_size, "arm64", None),
                    entry(
                        OCI_MANIFEST,
                        &second.digest,
                        second_size,
                        "arm64",
                        Some("v8"),
                    ),
                ],
            );
            (tagged(f), Expected::Image(Box::new(first)))
        }),
        ("resolve_no_arm64", |f| {
            let (amd, amd_size) = image(&f.registry, "amd", OCI, "amd64", b"amd layer");
            let (other, other_size) = image(&f.registry, "v7", OCI, "arm64", b"v7 layer");
            put_index(
                &f.registry,
                "1",
                OCI_INDEX,
                &[
                    entry(OCI_MANIFEST, &amd.digest, amd_size, "amd64", None),
                    entry(OCI_MANIFEST, &other.digest, other_size, "arm64", Some("v7")),
                ],
            );
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NoPlatform)
                    )
                }),
            )
        }),
        ("resolve_other_platform", |f| {
            image(&f.registry, "1", OCI, "amd64", b"amd layer");
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NoPlatform)
                    )
                }),
            )
        }),
        ("resolve_agent_package", |f| {
            (
                reference(f, Some("1.0"), None),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NotAnImage { media_type })
                            if media_type == "application/vnd.agentpackage.agent.config.v1+json"
                    )
                }),
            )
        }),
        ("resolve_index_in_index", |f| {
            let (arm, arm_size) = image(&f.registry, "arm", OCI, "arm64", b"arm layer");
            let inner = put_index(
                &f.registry,
                "inner",
                OCI_INDEX,
                &[entry(OCI_MANIFEST, &arm.digest, arm_size, "arm64", None)],
            );
            let inner_size = f
                .registry
                .manifest(REPOSITORY, "inner")
                .expect("stored")
                .len();
            put_index(
                &f.registry,
                "1",
                OCI_INDEX,
                &[entry(OCI_INDEX, &inner, inner_size, "arm64", None)],
            );
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NotAnImage { media_type })
                            if media_type == OCI_INDEX
                    )
                }),
            )
        }),
        ("resolve_uncompressed_layer", |f| {
            put_manifest(
                &f.registry,
                "1",
                OCI,
                &[("application/vnd.oci.image.layer.v1.tar", b"tar")],
                &config("arm64"),
            );
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::LayerMediaType { media_type })
                            if media_type == "application/vnd.oci.image.layer.v1.tar"
                    )
                }),
            )
        }),
        ("resolve_diff_ids_count", |f| {
            put_manifest(
                &f.registry,
                "1",
                OCI,
                &[(OCI_GZIP, b"one"), (OCI_GZIP, b"two")],
                &config("arm64"),
            );
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::Malformed {
                            what: "configuration"
                        })
                    )
                }),
            )
        }),
        ("resolve_digest_reference_mismatch", |f| {
            let zeros = Digest::from_bytes([0; 32]);
            put_manifest(
                &f.registry,
                &zeros.to_string(),
                OCI,
                &[(OCI_GZIP, b"arm layer")],
                &config("arm64"),
            );
            (
                reference(f, None, Some(zeros)),
                Expected::Error(|e| matches!(e, OciClientError::DigestMismatch { .. })),
            )
        }),
        ("resolve_entry_digest_mismatch", |f| {
            let (_, arm_size) = image(&f.registry, "arm", OCI, "arm64", b"arm layer");
            let claimed = Digest::from_bytes([7; 32]);
            let bytes = f.registry.manifest(REPOSITORY, "arm").expect("stored");
            f.registry
                .put_manifest(REPOSITORY, &claimed.to_string(), OCI_MANIFEST, &bytes);
            put_index(
                &f.registry,
                "1",
                OCI_INDEX,
                &[entry(OCI_MANIFEST, &claimed, arm_size, "arm64", None)],
            );
            (
                tagged(f),
                Expected::Error(|e| matches!(e, OciClientError::DigestMismatch { .. })),
            )
        }),
        ("resolve_schema1_manifest", |f| {
            let media_type = "application/vnd.docker.distribution.manifest.v1+prettyjws";
            f.registry
                .put_manifest(REPOSITORY, "1", media_type, br#"{"schemaVersion": 1}"#);
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NotAnImage { media_type })
                            if media_type == "application/vnd.docker.distribution.manifest.v1+prettyjws"
                    )
                }),
            )
        }),
        ("resolve_polyglot_as_oci_index", |f| polyglot(f, OCI_INDEX)),
        ("resolve_polyglot_as_docker_list", |f| {
            polyglot(f, DOCKER_LIST)
        }),
        ("resolve_polyglot_as_oci_manifest", |f| {
            polyglot(f, OCI_MANIFEST)
        }),
        ("resolve_polyglot_as_docker_manifest", |f| {
            polyglot(f, DOCKER_MANIFEST)
        }),
        ("resolve_declared_type_differs", |f| {
            image(&f.registry, "arm", OCI, "arm64", b"arm layer");
            let bytes = f.registry.manifest(REPOSITORY, "arm").expect("stored");
            // An OCI manifest's body served as a Docker manifest.
            f.registry
                .put_manifest(REPOSITORY, "1", DOCKER_MANIFEST, &bytes);
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::ImageUnsupported(ImageProblem::NotAnImage { .. })
                    )
                }),
            )
        }),
        ("resolve_manifest_too_large", |f| {
            let mut bytes = json_bytes(&json!({"schemaVersion": 2, "mediaType": OCI_MANIFEST}));
            bytes.resize(MAX_OCI_MANIFEST_BYTES + 1, b' ');
            f.registry
                .put_manifest(REPOSITORY, "1", OCI_MANIFEST, &bytes);
            (
                tagged(f),
                Expected::Error(|e| {
                    matches!(
                        e,
                        OciClientError::TooLarge {
                            what: "manifest",
                            ..
                        }
                    )
                }),
            )
        }),
    ];
    for (name, setup) in rows {
        let fixture = Fixture::new();
        let (image, expected) = setup(&fixture);
        let result = fixture
            .client()
            .resolve_image(&mut fixture.session(), &image)
            .await;
        for request in fixture.server.requests() {
            if request.path.contains("/manifests/") {
                assert_eq!(request.header("accept"), Some(IMAGE_ACCEPT), "{name}");
            }
        }
        match (result, expected) {
            (Ok(manifest), Expected::Image(want)) => assert_eq!(manifest, *want, "{name}"),
            (Err(error), Expected::Error(matches)) => assert!(matches(&error), "{name}: {error:?}"),
            (result, _) => panic!("{name}: {result:?}"),
        }
    }
}

/// A configuration whose environment holds `entries`.
fn with_env(entries: &[String]) -> Value {
    let mut config = config("arm64");
    config["config"]["Env"] = json!(entries);
    config
}

#[tokio::test]
async fn resolve_env_bounds() {
    let many = |count: usize| -> Vec<String> { (1..=count).map(|n| format!("V{n}=")).collect() };
    let long = |len: usize| vec![format!("A={}", "x".repeat(len))];
    let rows: [(&str, Vec<String>, Option<usize>); 4] = [
        ("1,024 variables", many(1024), Some(1024)),
        ("1,025 variables", many(1025), None),
        ("65,536 bytes", long(65_535), Some(1)),
        ("65,537 bytes", long(65_536), None),
    ];
    for (name, env, expected) in rows {
        let fixture = Fixture::new();
        put_manifest(
            &fixture.registry,
            "1",
            OCI,
            &[(OCI_GZIP, b"layer")],
            &with_env(&env),
        );
        let result = fixture
            .client()
            .resolve_image(&mut fixture.session(), &tagged(&fixture))
            .await;
        match (result, expected) {
            (Ok(manifest), Some(count)) => {
                assert_eq!(manifest.config.env.len(), count, "{name}");
            }
            (Err(OciClientError::ImageUnsupported(ImageProblem::EnvironmentTooLarge)), None) => {}
            (result, _) => panic!("{name}: {result:?}"),
        }
    }
}

#[tokio::test]
async fn resolve_credentials_as_pull() {
    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer_anonymous(&realm);
    let (arm, _) = image(&fixture.registry, "1", OCI, "arm64", b"arm layer");
    let client = fixture.client();
    let mut session = fixture.session();
    let manifest = client
        .resolve_image(&mut session, &tagged(&fixture))
        .await
        .expect("the image");
    assert_eq!(manifest, arm);
    let dir = TempDir::new();
    let to = dir.path().join("layer");
    client
        .fetch_layer(
            &mut session,
            REPOSITORY,
            &manifest.layers[0],
            &to,
            &mut |_, _| {},
        )
        .await
        .expect("the layer");
    let scopes: Vec<String> = fixture
        .registry
        .tokens_issued()
        .into_iter()
        .map(|issued| issued.query)
        .collect();
    assert_eq!(scopes, ["service=fake&scope=repository%3Aacme%2Fx%3Apull"]);
}

/// A registry holding one gzip layer of 1,000 bytes, and its descriptor.
fn layer_fixture() -> (Fixture, LayerDescriptor) {
    let fixture = Fixture::new();
    let blob = vec![b'L'; 1000];
    let digest = fixture.registry.put_blob(REPOSITORY, &blob);
    let layer = LayerDescriptor {
        digest,
        size: 1000,
        compression: LayerCompression::Gzip,
    };
    (fixture, layer)
}

#[tokio::test]
async fn layer_ok() {
    let (fixture, layer) = layer_fixture();
    let dir = TempDir::new();
    let to = dir.path().join("layer");
    let mut reported = Vec::new();
    let len = fixture
        .client()
        .fetch_layer(
            &mut fixture.session(),
            REPOSITORY,
            &layer,
            &to,
            &mut |received, total| {
                reported.push((received, total));
            },
        )
        .await
        .expect("the layer");
    assert_eq!(len, 1000);
    assert_eq!(reported.last(), Some(&(1000, Some(1000))), "{reported:?}");
    assert_eq!(fs::read(&to).expect("read"), vec![b'L'; 1000]);
    let mode = fs::metadata(&to).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn layer_refusals_leave_no_file() {
    type Matches = fn(&OciClientError) -> bool;
    let rows: [(&str, Option<Vec<u8>>, Matches); 4] = [
        ("layer_digest_mismatch", Some(vec![b'X'; 1000]), |e| {
            matches!(e, OciClientError::DigestMismatch { .. })
        }),
        ("layer_short", Some(vec![b'L'; 999]), |e| {
            matches!(e, OciClientError::SizeMismatch { what: "layer" })
        }),
        ("layer_longer_than_declared", Some(vec![b'L'; 1001]), |e| {
            matches!(e, OciClientError::TooLarge { what: "layer", .. })
        }),
        ("layer_missing", None, |e| {
            matches!(e, OciClientError::NotFound { .. })
        }),
    ];
    for (name, served, matches) in rows {
        let (fixture, mut layer) = layer_fixture();
        let path = format!("/blobs/{}", layer.digest);
        match served {
            Some(bytes) => fixture
                .registry
                .set_override(&path, HttpResponse::new(200).body(bytes)),
            None => layer.digest = Digest::from_bytes([9; 32]),
        }
        let dir = TempDir::new();
        let to = dir.path().join("layer");
        let result = fixture
            .client()
            .fetch_layer(
                &mut fixture.session(),
                REPOSITORY,
                &layer,
                &to,
                &mut |_, _| {},
            )
            .await;
        match result {
            Err(error) => assert!(matches(&error), "{name}: {error:?}"),
            Ok(len) => panic!("{name}: fetched {len} bytes"),
        }
        assert!(!to.exists(), "{name}: no file is left");
    }
}

#[tokio::test]
async fn layer_through_redirect() {
    let (fixture, layer) = layer_fixture();
    basic_registry(&fixture, "u", "p");
    fixture.own("u", "p");
    let storage = TlsServer::start(fixture.registry.blob_handler());
    fixture.registry.set_blob_redirect(Some(storage.url("")));
    let dir = TempDir::new();
    let to = dir.path().join("layer");
    let len = fixture
        .client()
        .fetch_layer(
            &mut fixture.session(),
            REPOSITORY,
            &layer,
            &to,
            &mut |_, _| {},
        )
        .await
        .expect("the redirected layer");
    assert_eq!(len, 1000);
    assert_eq!(authorizations(&storage.requests()), [None]);
    let get = fixture.server.requests().pop().expect("the registry's GET");
    assert_eq!(
        (get.method.as_str(), get.header("authorization")),
        ("GET", Some("Basic dTpw"))
    );
}
