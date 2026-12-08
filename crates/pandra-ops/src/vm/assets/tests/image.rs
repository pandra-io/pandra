//! The image's rows: its label, its reference, the bounds of its download and unpack, and what a
//! registry that sends other bytes than it declared gets.

use super::*;

#[tokio::test]
async fn image_without_label() {
    let rows = [
        ("no label", json!({"config": {"Env": ["PATH=/usr/bin"]}})),
        (
            "label 2",
            json!({"config": {"Labels": {"io.pandra.vm-base": "2"}}}),
        ),
    ];
    for (name, config) in rows {
        let fixture = Fixture::new();
        let (_, layers) = fixture
            .registry
            .put_image("acme/dev", "1", &[image_layer()], config);
        let cx = fixture.cx(NetworkMode::Online);
        let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect_err(name);
        assert_eq!(
            error.code(),
            ErrorCode::VmImageUnsupported,
            "{name}: {error:?}"
        );
        let requests = fixture.requests();
        assert!(
            requests
                .iter()
                .any(|path| path.starts_with("/v2/acme/dev/blobs/")),
            "{name}: the configuration was read: {requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|path| !path.contains("acme/vm-kernel") && !path.contains("acme/pandra-guest")),
            "{name}: no part was downloaded before the image's refusal: {requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|path| !path.ends_with(&layers[0].to_string())),
            "{name}: no layer request: {requests:?}"
        );
        assert_eq!(images(&cx), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn image_without_tag() {
    let fixture = Fixture::new();
    let want = VmAssets {
        image: Some(OciReference {
            tag: None,
            ..fixture.image("1")
        }),
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect_err("no tag");
    assert_eq!(error.code(), ErrorCode::ReferenceWithoutTag);
    assert_eq!(fixture.requests(), Vec::<String>::new());
    // The report refuses it as the start does.
    let missing = missing_with(&cx, &want, &fixture.pins());
    let codes: Vec<(IssueCode, &str)> = missing
        .blocking
        .iter()
        .map(|(issue, _)| {
            let part = issue.details.as_ref().expect("details")["part"]
                .as_str()
                .expect("a part");
            (issue.code, part)
        })
        .collect();
    assert_eq!(codes, [(IssueCode::ValueInvalid, "image")]);
    assert!(
        !missing
            .at_start
            .iter()
            .any(|name| name.starts_with("image"))
    );
}

/// Stores the image `acme/dev:1` with layers that declare `sizes`, and returns the layers'
/// digests.
fn declared(
    fixture: &Fixture,
    layers: &[Vec<u8>],
    sizes: &[u64],
    diff_ids: Option<Vec<String>>,
) -> Vec<Digest> {
    let mut descriptors = Vec::new();
    let mut digests = Vec::new();
    let mut own = Vec::new();
    for (layer, size) in layers.iter().zip(sizes) {
        let blob = gzip(layer);
        let digest = fixture.registry.put_blob("acme/dev", &blob);
        descriptors
            .push(json!({"mediaType": OCI_GZIP, "digest": digest.to_string(), "size": size}));
        digests.push(digest);
        own.push(Digest::sha256(layer).to_string());
    }
    let diff_ids = diff_ids.unwrap_or(own);
    let mut config = image_config();
    config["architecture"] = json!("arm64");
    config["os"] = json!("linux");
    config["rootfs"] = json!({"type": "layers", "diff_ids": diff_ids});
    let config = serde_json::to_vec(&config).expect("JSON");
    let config_digest = fixture.registry.put_blob("acme/dev", &config);
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {"mediaType": OCI_CONFIG, "digest": config_digest.to_string(), "size": config.len()},
        "layers": descriptors,
    }))
    .expect("JSON");
    fixture
        .registry
        .put_manifest("acme/dev", "1", OCI_MANIFEST, &manifest);
    digests
}

#[tokio::test]
async fn declared_past_the_total() {
    let fixture = Fixture::new();
    let layers = [image_layer(), image_layer()];
    // One byte past the total, over two layers.
    let digests = declared(&fixture, &layers, &[4 << 30, (4 << 30) + 1], None);
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("past the total");
    assert_eq!(error.code(), ErrorCode::VmImageUnsupported, "{error:?}");
    assert_eq!(
        error.to_error_object().details.expect("details")["limit"],
        "download_bytes"
    );
    for digest in digests {
        assert!(
            fixture
                .requests()
                .iter()
                .all(|path| !path.ends_with(&digest.to_string())),
            "no layer request"
        );
    }
}

/// The image's one layer, overridden with `body`.
fn override_layer(fixture: &Fixture, body: Vec<u8>) {
    let (_, digests) =
        fixture
            .registry
            .put_image("acme/dev", "1", &[image_layer()], image_config());
    fixture.registry.set_override(
        &format!("/acme/dev/blobs/{}", digests[0]),
        HttpResponse::new(200).body(body),
    );
}

#[tokio::test]
async fn layer_bodies_that_differ() {
    let blob = gzip(&image_layer());
    let mut other = blob.clone();
    let last = other.len() - 1;
    other[last] ^= 0xff;
    let mut longer = blob.clone();
    longer.extend_from_slice(b"more");
    let shorter = blob[..blob.len() - 1].to_vec();
    let rows = [
        ("registry_sends_more_than_declared", longer),
        ("layer_digest_differs", other),
        ("layer_shorter_than_declared", shorter),
    ];
    for (name, body) in rows {
        let fixture = Fixture::new();
        override_layer(&fixture, body);
        let cx = fixture.cx(NetworkMode::Online);
        let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect_err(name);
        assert_eq!(error.code(), ErrorCode::DigestMismatch, "{name}: {error:?}");
        assert_eq!(images(&cx), Vec::<String>::new(), "{name}");
        assert_eq!(tmp(&cx, "vm-layers-"), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn configuration_too_large() {
    let fixture = Fixture::new();
    let config = serde_json::to_vec(&image_config()).expect("JSON");
    let config_digest = fixture.registry.put_blob("acme/dev", &config);
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {"mediaType": OCI_CONFIG, "digest": config_digest.to_string(), "size": MAX_OCI_MANIFEST_BYTES + 1},
        "layers": [],
    }))
    .expect("JSON");
    fixture
        .registry
        .put_manifest("acme/dev", "1", OCI_MANIFEST, &manifest);
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("too large");
    assert_eq!(error.code(), ErrorCode::VmImageUnsupported, "{error:?}");
    assert_eq!(
        error.to_error_object().details.expect("details")["reason"],
        "too_large"
    );
    assert!(
        fixture
            .requests()
            .iter()
            .all(|path| !path.starts_with("/v2/acme/dev/blobs/")
                || path.ends_with(&config_digest.to_string())),
        "no layer request: {:?}",
        fixture.requests()
    );
}

#[tokio::test]
async fn unpack_past_a_limit() {
    let fixture = Fixture::new();
    fixture.registry.put_image(
        "acme/dev",
        "1",
        &[tar_layer(&[LayerEntry::file("../x", b"x")])],
        image_config(),
    );
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("refused");
    assert_eq!(error.code(), ErrorCode::VmImageUnsupported, "{error:?}");
    assert_eq!(images(&cx), Vec::<String>::new());
    assert_eq!(tmp(&cx, "vm-image-"), Vec::<String>::new());
}

#[tokio::test]
async fn same_manifest_two_references() {
    let fixture = Fixture::new();
    let (_, layers) = fixture
        .registry
        .put_image("acme/dev", "2", &[image_layer()], image_config());
    let (cx, _) = filled(&fixture).await;
    let want = VmAssets {
        image: Some(fixture.image("2")),
        ..fixture.want()
    };
    ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect("the second tag");
    assert_eq!(images(&cx).len(), 1);
    assert_eq!(store(&cx).references().expect("records").len(), 2);
    let layer_gets = fixture
        .requests()
        .iter()
        .filter(|path| path.ends_with(&layers[0].to_string()))
        .count();
    // One HEAD and one GET.
    assert_eq!(layer_gets, 2, "{:?}", fixture.requests());
}

#[tokio::test]
async fn diff_id_differs() {
    let fixture = Fixture::new();
    let layer = image_layer();
    let size = u64::try_from(gzip(&layer).len()).expect("a small layer");
    let other = Digest::sha256(b"another archive").to_string();
    declared(&fixture, &[layer], &[size], Some(vec![other]));
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("the content differs from its diff_id");
    assert_eq!(error.code(), ErrorCode::DigestMismatch, "{error:?}");
    assert_eq!(images(&cx), Vec::<String>::new());
    assert_eq!(tmp(&cx, "vm-"), Vec::<String>::new());
}

#[tokio::test]
async fn a_new_tag_to_a_damaged_image_downloads_no_part() {
    let fixture = Fixture::new();
    let (cx, ready) = filled(&fixture).await;
    // The same image under a tag the store has no record of.
    fixture
        .registry
        .put_image("acme/dev", "2", &[image_layer()], image_config());
    let facts = ready.image.expect("an image").dir.join("image.json");
    fs::write(&facts, "not JSON").expect("break the facts");
    fs::remove_dir_all(data(&cx).join("vm/kernel")).expect("a kernel to fetch");
    let want = VmAssets {
        image: Some(fixture.image("2")),
        ..fixture.want()
    };
    let before = fixture.marks();

    let error = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect_err("the unpacked image cannot be read");

    // The error of the damaged facts, a record, not of the registry.
    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");

    let requests = fixture.requests_since(before);
    assert!(
        requests.iter().all(|path| !path.contains("acme/vm-kernel")),
        "no part is downloaded: {requests:?}"
    );
    assert_eq!(
        store(&cx)
            .kernel("6.18.60", &fixture.kernel)
            .expect("lookup"),
        None
    );
    assert_eq!(fs::read_to_string(&facts).expect("read"), "not JSON");
}

/// The record a store lookup reads, changed in place.
type Plant = fn(&std::path::Path);

/// The issue of an image's reference record says to remove a record Pandra cannot read, but
/// neither a directory in its place, which Pandra did not write, nor one a newer Pandra wrote.
#[tokio::test]
async fn an_image_record_s_issue_says_to_remove_only_what_pandra_can_replace() {
    let rows: [(&str, Plant, bool); 3] = [
        (
            "not JSON",
            |record| fs::write(record, "not JSON").expect("break the record"),
            true,
        ),
        (
            "a directory",
            |record| {
                fs::remove_file(record).expect("remove the record");
                fs::create_dir(record).expect("a directory in its place");
            },
            false,
        ),
        (
            "newer",
            |record| fs::write(record, r#"{"version": 2}"#).expect("a newer record"),
            false,
        ),
    ];
    for (name, plant, removable) in rows {
        let fixture = Fixture::new();
        let (cx, _) = filled(&fixture).await;
        let (record, _) = store(&cx)
            .references()
            .expect("records")
            .pop()
            .expect("a record");
        plant(&record);

        let missing = missing_with(&cx, &fixture.want(), &fixture.pins());

        let shown: Vec<(IssueCode, bool, Option<Value>)> = missing
            .blocking
            .iter()
            .map(|(issue, _)| {
                (
                    issue.code,
                    issue.message.contains("; remove "),
                    issue
                        .details
                        .as_ref()
                        .map(|details| details["record"].clone()),
                )
            })
            .collect();
        assert_eq!(
            shown,
            vec![(
                IssueCode::RecordInvalid,
                removable,
                Some(json!(record.to_str().expect("UTF-8")))
            )],
            "{name}"
        );
    }
}
