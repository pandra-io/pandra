//! `ensure_vm_assets` and `vm_assets_missing` through their inner functions, against the tests'
//! registry, which holds the image and the kernel and guest artifacts, and the fake release
//! bucket, which holds the harness's Linux build; the pins name the tests' registry.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{CancelToken, NetworkMode};
use pandra_harness::managed::release_version;
use pandra_package::{Digest, MAX_OCI_MANIFEST_BYTES};
use pandra_protocol::{CommandLine, ErrorCode, HarnessKind, IssueCode, OciReference};
use pandra_state::VmStore;
use pandra_test_support::{
    FakeOciRegistry, FakeRelease, FakeReleaseServer, HttpRequest, HttpResponse, LayerEntry,
    PlainServer, TempDir, TlsServer, gzip, hermetic_env, tar_layer,
};
use pandra_vm::{OciPin, VmPins};
use serde_json::{Value, json};

use super::*;

mod beside;
mod image;
mod lock;
use crate::testing::ContextBuilder;
use crate::{Context, ContextOptions, OpError};

const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

const VERSION: &str = "2.1.327";
const SYNC: [&str; 7] = [
    "pandra",
    "sync",
    "ghcr.io/acme/reviewer:1.2.0",
    "--harness",
    "claude-code",
    "--backend",
    "vm",
];

/// The image's configuration: its label and one variable.
fn image_config() -> Value {
    json!({"config": {"Env": ["PATH=/usr/bin"], "Labels": {"io.pandra.vm-base": "1"}}})
}

fn image_layer() -> Vec<u8> {
    tar_layer(&[
        LayerEntry::dir("etc"),
        LayerEntry::file("etc/os-release", b"ID=debian\n"),
    ])
}

/// The registry, the release bucket, a data directory, and pins that name the registry.
struct Fixture {
    temp: TempDir,
    registry: FakeOciRegistry,
    server: Option<PlainServer>,
    releases: Option<FakeReleaseServer>,
    host: String,
    kernel: Digest,
    kernel_layer: Digest,
    guest: Digest,
    cancel: CancelToken,
}

impl Fixture {
    fn new() -> Self {
        Self::with_kernel(&[("Image", b"kernel")])
    }

    /// A fixture whose kernel artifact's one layer holds `files`.
    fn with_kernel(files: &[(&str, &[u8])]) -> Self {
        let registry = FakeOciRegistry::new();
        let cancel = CancelToken::new();
        let server = PlainServer::start(registry.handler());
        let host = server.url("").trim_start_matches("http://").to_owned();
        let entries: Vec<LayerEntry<'_>> = files
            .iter()
            .map(|(name, content)| LayerEntry::file(name, content))
            .collect();
        let (kernel, kernel_layers) = registry.put_image(
            "acme/vm-kernel",
            "6.18.60",
            &[tar_layer(&entries)],
            json!({}),
        );
        let (guest, _) = registry.put_image(
            "acme/pandra-guest",
            "0.1.0",
            &[tar_layer(&[LayerEntry::file("pandra", b"#!/bin/sh\n")])],
            json!({}),
        );
        registry.put_image("acme/dev", "1", &[image_layer()], image_config());
        let releases = FakeReleaseServer::start(
            VERSION,
            vec![FakeRelease::everywhere(
                VERSION,
                FakeReleaseServer::script_binary(VERSION),
            )],
        );
        Self {
            temp: TempDir::new(),
            registry,
            server: Some(server),
            releases: Some(releases),
            host,
            kernel,
            kernel_layer: kernel_layers[0],
            guest,
            cancel,
        }
    }

    fn pins(&self) -> VmPins {
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        VmPins {
            kernel: OciPin {
                version: "6.18.60",
                reference: leak(format!("{}/acme/vm-kernel@{}", self.host, self.kernel)),
            },
            guest: Some(OciPin {
                version: "0.1.0",
                reference: leak(format!("{}/acme/pandra-guest@{}", self.host, self.guest)),
            }),
            base_image: "ghcr.io/acme/vm-base@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        }
    }

    /// The running executable the context names, as a cargo build lays it out; nothing is there.
    fn executable(&self) -> PathBuf {
        self.temp.path().join("target/debug/pandra")
    }

    fn without_guest(&self) -> VmPins {
        VmPins {
            guest: None,
            ..self.pins()
        }
    }

    fn cx(&self, network: NetworkMode) -> Context {
        self.cx_with(network, "")
    }

    /// A context with `config` as its configuration file.
    fn cx_with(&self, network: NetworkMode, config: &str) -> Context {
        self.cx_started(network, config, &self.executable())
    }

    /// A context with `config` as its configuration file, whose executable was started by the
    /// path `executable`.
    fn cx_started(&self, network: NetworkMode, config: &str, executable: &Path) -> Context {
        let file = self.temp.path().join("config.toml");
        fs::write(&file, config).expect("write the configuration");
        let releases = self.releases.as_ref();
        let mut builder = ContextBuilder::new(self.temp.path())
            .vars(hermetic_env(self.temp.path()))
            .pandra_bin(executable);
        if let Some(releases) = releases {
            builder = builder.var("SSL_CERT_FILE", releases.ca_file());
        }
        builder
            .options(ContextOptions {
                config_file: Some(file),
                network,
                harness_releases_base: releases.map(FakeReleaseServer::base_url),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_cancel(self.cancel.clone())
    }

    fn image(&self, tag: &str) -> OciReference {
        OciReference {
            registry: self.host.clone(),
            repository: "acme/dev".to_owned(),
            tag: Some(tag.to_owned()),
            digest: None,
        }
    }

    fn want(&self) -> VmAssets {
        VmAssets {
            image: Some(self.image("1")),
            harness: HarnessKind::ClaudeCode,
            harness_version: Some(release_version(VERSION).expect("a release")),
            harness_version_by: HarnessVersionBy::Selection,
            kernel_override: None,
            guest_override: None,
            sync: CommandLine::new(SYNC),
        }
    }

    /// The step that installs the harness's Linux build, on the fixture's configuration file.
    fn harness_step(&self) -> String {
        format!(
            "pandra --config-file {} harness install claude-code@2.1.327 --platform linux-arm64",
            self.temp.path().join("config.toml").display()
        )
    }

    /// How many requests the registry and the bucket have had so far.
    fn marks(&self) -> (usize, usize) {
        (
            self.server
                .as_ref()
                .map_or(0, |server| server.requests().len()),
            self.releases
                .as_ref()
                .map_or(0, |releases| releases.requests().len()),
        )
    }

    /// The registry's and the bucket's requests after `marks`.
    fn requests_since(&self, (registry, bucket): (usize, usize)) -> Vec<String> {
        let mut requests: Vec<String> = self.server.as_ref().map_or_else(Vec::new, |server| {
            server.requests()[registry..]
                .iter()
                .map(|request| request.path.clone())
                .collect()
        });
        requests.extend(
            self.releases
                .as_ref()
                .map_or_else(Vec::new, |releases| releases.requests()[bucket..].to_vec()),
        );
        requests
    }

    /// The registry's and the bucket's requests so far.
    fn requests(&self) -> Vec<String> {
        let mut requests: Vec<String> = self.server.as_ref().map_or_else(Vec::new, |server| {
            server
                .requests()
                .into_iter()
                .map(|request| request.path)
                .collect()
        });
        requests.extend(
            self.releases
                .as_ref()
                .map_or_else(Vec::new, FakeReleaseServer::requests),
        );
        requests
    }

    /// The blob requests of `repository` so far.
    fn blob_gets(&self, repository: &str) -> Vec<String> {
        let prefix = format!("/v2/{repository}/blobs/");
        self.requests()
            .into_iter()
            .filter(|path| path.starts_with(&prefix))
            .collect()
    }
}

fn store(cx: &Context) -> VmStore {
    VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION)
}

fn data(cx: &Context) -> PathBuf {
    cx.dirs().data_dir().to_path_buf()
}

/// The names in the data directory's `tmp/` that start with `prefix`.
fn tmp(cx: &Context, prefix: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(data(cx).join("tmp")) else {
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
        .filter(|name| name.starts_with(prefix))
        .collect()
}

fn images(cx: &Context) -> Vec<String> {
    let Ok(entries) = fs::read_dir(data(cx).join("vm/images")) else {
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
        .filter(|name| name != "refs")
        .collect()
}

/// Every part present, fetched once online.
async fn filled(fixture: &Fixture) -> (Context, ReadyAssets) {
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched");
    (cx, ready)
}

fn issue_parts(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| {
            issue.details.as_ref().expect("details")["part"]
                .as_str()
                .expect("a part")
                .to_owned()
        })
        .collect()
}

fn steps(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .filter_map(|step| step.command)
        .collect()
}

#[tokio::test]
async fn all_present() {
    let mut fixture = Fixture::new();
    let (cx, first) = filled(&fixture).await;
    assert_eq!(
        first.image.as_ref().expect("an image").facts.env,
        [("PATH".to_owned(), "/usr/bin".to_owned())]
    );
    fixture.server = None;
    fixture.releases = None;
    let again = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("nothing to fetch");
    assert_eq!(
        (
            &again.kernel,
            &again.initrd,
            &again.image,
            &again.harness.entry
        ),
        (
            &first.kernel,
            &first.initrd,
            &first.image,
            &first.harness.entry
        )
    );
}

/// Records every event an operation emits.
#[derive(Debug, Default)]
struct Recorder(std::sync::Mutex<Vec<Event>>);

impl crate::EventSink for Recorder {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

/// The download of the harness's Linux build names its platform, so it does not read as the
/// host's build.
#[tokio::test]
async fn the_harness_s_download_names_its_platform() {
    let fixture = Fixture::new();
    let events = std::sync::Arc::new(Recorder::default());
    let cx = fixture
        .cx(NetworkMode::Online)
        .with_events(std::sync::Arc::<Recorder>::clone(&events));

    ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched");

    let subjects: Vec<String> = events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter_map(|event| match event {
            Event::Progress {
                phase: Phase::Fetching,
                subject: Some(subject),
            } if subject.starts_with("claude-code") => Some(subject.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(subjects, ["claude-code 2.1.327 (linux-arm64)"]);
}

/// The kernel's download shows its bytes under the kernel's phase, up to its whole size.
#[tokio::test]
async fn the_kernel_s_download_shows_its_bytes() {
    let fixture = Fixture::new();
    let (cx, _) = filled(&fixture).await;
    fs::remove_dir_all(data(&cx).join("vm/kernel")).expect("a kernel to fetch");
    let events = std::sync::Arc::new(Recorder::default());
    let cx = cx.with_events(std::sync::Arc::<Recorder>::clone(&events));

    ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("the kernel");

    let events = events.0.lock().expect("not poisoned").clone();
    let start = events
        .iter()
        .position(|event| {
            matches!(event, Event::Progress { phase: Phase::Fetching, subject } if subject.as_deref() == Some("kernel 6.18.60"))
        })
        .unwrap_or_else(|| panic!("the kernel's phase: {events:?}"));
    let during: Vec<&Event> = events[start + 1..]
        .iter()
        .take_while(|event| !matches!(event, Event::Progress { .. }))
        .collect();
    assert!(
        during.iter().any(|event| matches!(
            event,
            Event::Transfer { received, total: Some(total) } if received == total
        )),
        "{during:?}"
    );
}

#[tokio::test]
async fn downloads_each_missing_part() {
    // Each part's directory under the data directory, and what its download requests name.
    let rows = [
        ("kernel", "vm/kernel", "acme/vm-kernel"),
        ("guest", "vm/guest", "acme/pandra-guest"),
        ("image", "vm/images", "acme/dev"),
        ("harness", "harnesses", "2.1.327/"),
    ];
    for (name, dir, fetched) in rows {
        let fixture = Fixture::new();
        let (cx, _) = filled(&fixture).await;
        let before = fixture.marks();
        fs::remove_dir_all(data(&cx).join(dir)).expect("remove the part");
        let ready = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect(name);
        let requests = fixture.requests_since(before);
        assert!(!requests.is_empty(), "{name}");
        assert!(
            requests.iter().all(|path| path.contains(fetched)),
            "{name}: {requests:?}"
        );
        assert_eq!(
            ready.image.expect("an image").facts.env,
            [("PATH".to_owned(), "/usr/bin".to_owned())],
            "{name}"
        );
    }
}

#[tokio::test]
async fn offline_lists_every_part() {
    let fixture = Fixture::new();
    let cx = fixture.cx(NetworkMode::Offline);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("offline");
    assert_eq!(error.code(), ErrorCode::VmAssetMissing);
    assert_eq!(issue_parts(&error), ["kernel", "guest", "image", "harness"]);
    assert_eq!(steps(&error), [SYNC.join(" ")]);
    assert_eq!(fixture.requests(), Vec::<String>::new());
    let missing = missing_with(&cx, &fixture.want(), &fixture.pins());
    let (issues, steps): (Vec<Issue>, Vec<Vec<Remediation>>) = missing.blocking.into_iter().unzip();
    assert_eq!(issues, error.to_error_object().issues);
    // The report's steps are the start's.
    let commands: Vec<Vec<String>> = steps
        .iter()
        .map(|steps| steps.iter().map(|step| step.command.render()).collect())
        .collect();
    assert_eq!(commands, vec![vec![SYNC.join(" ")]; 4]);
    assert_eq!(missing.at_start, Vec::<String>::new());
}

#[tokio::test]
async fn online_reports_at_start() {
    let fixture = Fixture::new();
    let cx = fixture.cx(NetworkMode::Online);
    let missing = missing_with(&cx, &fixture.want(), &fixture.pins());
    assert_eq!(missing.blocking, Vec::new());
    assert_eq!(
        missing.at_start,
        [
            "kernel 6.18.60".to_owned(),
            "guest pandra 0.1.0".to_owned(),
            format!("image {}/acme/dev:1", fixture.host),
            "harness claude-code 2.1.327 (linux-arm64)".to_owned(),
        ]
    );
}

#[tokio::test]
async fn offline_with_a_version_from_the_flag() {
    let fixture = Fixture::new();
    let want = VmAssets {
        harness_version_by: HarnessVersionBy::Flag,
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Offline);
    let error = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect_err("offline");
    assert_eq!(steps(&error), [SYNC.join(" "), fixture.harness_step()]);

    // Only the harness missing: the install step alone.
    filled(&fixture).await;
    fs::remove_dir_all(cx.dirs().data_dir().join("harnesses")).expect("remove the harness");
    let error = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect_err("offline");
    assert_eq!(issue_parts(&error), ["harness"]);
    assert_eq!(steps(&error), [fixture.harness_step()]);
    assert!(
        steps(&error)
            .iter()
            .all(|step| !step.contains("--harness-version")),
        "{:?}",
        steps(&error)
    );
}

#[tokio::test]
async fn manual_holds_back_the_harness_only() {
    let fixture = Fixture::new();
    let cx = fixture.cx_with(NetworkMode::Online, "[harnesses]\ndownloads = \"manual\"\n");
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("manual");
    assert_eq!(issue_parts(&error), ["harness"]);
    assert_eq!(steps(&error), [fixture.harness_step()]);
    assert_eq!(fixture.requests(), Vec::<String>::new());

    // Offline too: the harness first, since a sync refuses while it is missing.
    let cx = fixture.cx_with(
        NetworkMode::Offline,
        "[harnesses]\ndownloads = \"manual\"\n",
    );
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("manual and offline");
    assert_eq!(steps(&error), [fixture.harness_step(), SYNC.join(" ")]);
}

#[tokio::test]
async fn no_pinned_guest() {
    let fixture = Fixture::new();
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.without_guest())
        .await
        .expect_err("no guest");
    assert_eq!(error.code(), ErrorCode::VmAssetMissing);
    assert_eq!(issue_parts(&error), ["guest"]);
    assert!(
        error.to_error_object().issues[0]
            .message
            .contains("[vm] guest"),
        "{}",
        error.to_error_object().issues[0].message
    );
    assert_eq!(fixture.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn guest_override() {
    let fixture = Fixture::new();
    let local = fixture.temp.path().join("pandra-linux");
    fs::write(&local, b"a local guest").expect("write");
    let want = VmAssets {
        guest_override: Some(local),
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &want, &fixture.without_guest())
        .await
        .expect("fetched");
    let key = Digest::sha256(b"a local guest");
    assert_eq!(store(&cx).initrd(&key).expect("lookup"), Some(ready.initrd));
    assert!(
        fixture
            .requests()
            .iter()
            .all(|path| !path.contains("pandra-guest")),
        "{:?}",
        fixture.requests()
    );
}

#[test]
fn a_local_guest_s_hash_stops_at_its_bound() {
    let temp = TempDir::new();
    let guest = temp.path().join("guest");
    fs::write(&guest, b"12345").expect("write");
    assert_eq!(
        file_sha256(&guest, 5).expect("at the bound"),
        Digest::sha256(b"12345")
    );
    let error = file_sha256(&guest, 4).expect_err("one byte past the bound");
    assert_eq!(error.to_string(), "it is larger than a guest binary may be");
}

#[tokio::test]
async fn guest_override_offline() {
    let fixture = Fixture::new();
    filled(&fixture).await;
    let local = fixture.temp.path().join("pandra-linux");
    fs::write(&local, b"a local guest").expect("write");
    let want = VmAssets {
        guest_override: Some(local),
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Offline);
    fs::remove_dir_all(cx.dirs().data_dir().join("vm/guest")).expect("an empty vm/guest");
    let before = fixture.requests().len();
    let missing = missing_with(&cx, &want, &fixture.pins());
    assert_eq!(missing, MissingAssets::default());
    let ready = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect("written offline");
    assert!(ready.initrd.is_file());
    assert_eq!(fixture.requests().len(), before, "no request");
}

#[tokio::test]
async fn invalid_reference_record() {
    let fixture = Fixture::new();
    let (cx, _) = filled(&fixture).await;
    let store = store(&cx);
    let (record, _) = store
        .references()
        .expect("records")
        .pop()
        .expect("a record");
    fs::write(&record, "not JSON").expect("break the record");
    for network in [NetworkMode::Online, NetworkMode::Offline] {
        let cx = fixture.cx(network);
        let before = fixture.requests().len();
        let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect_err("refused");
        assert_eq!(error.code(), ErrorCode::VmAssetMissing, "{network:?}");
        let issues = error.to_error_object().issues;
        let [issue] = issues.as_slice() else {
            panic!("one issue: {issues:?}");
        };
        assert_eq!(issue.code, IssueCode::RecordInvalid, "{network:?}");
        assert!(
            issue.message.contains(record.to_str().expect("UTF-8")),
            "{}",
            issue.message
        );
        assert_eq!(fixture.requests().len(), before, "{network:?}: no request");
        assert_eq!(fs::read_to_string(&record).expect("read"), "not JSON");
        let missing = missing_with(&cx, &fixture.want(), &fixture.pins());
        let issues: Vec<Issue> = missing
            .blocking
            .into_iter()
            .map(|(issue, _)| issue)
            .collect();
        assert_eq!(issues, error.to_error_object().issues, "{network:?}");
    }
}

#[tokio::test]
async fn unreadable_image_facts() {
    let fixture = Fixture::new();
    let (cx, ready) = filled(&fixture).await;
    let facts = ready.image.expect("an image").dir.join("image.json");
    fs::write(&facts, "not JSON").expect("break the facts");
    let before = fixture.marks();
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("refused");
    let issues = error.to_error_object().issues;
    let codes: Vec<IssueCode> = issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::RecordInvalid], "{issues:?}");
    assert_eq!(fixture.requests_since(before), Vec::<String>::new());
    assert_eq!(fs::read_to_string(&facts).expect("read"), "not JSON");
}

/// The directory of one part of what a run needs.
type PartDir = fn(&ReadyAssets) -> PathBuf;

#[tokio::test]
async fn a_lookup_that_fails_refuses() {
    // Each part's directory replaced by a file, so looking up the part's file in it fails.
    let rows: [(&str, PartDir); 3] = [
        ("kernel", |ready| {
            ready.kernel.parent().expect("a directory").to_path_buf()
        }),
        ("guest", |ready| {
            ready.initrd.parent().expect("a directory").to_path_buf()
        }),
        ("image", |ready| {
            ready.image.as_ref().expect("an image").dir.clone()
        }),
    ];
    for (part, dir) in rows {
        let fixture = Fixture::new();
        let (cx, ready) = filled(&fixture).await;
        let dir = dir(&ready);
        fs::remove_dir_all(&dir).expect("remove the part");
        fs::write(&dir, "x").expect("a file in its place");
        let before = fixture.marks();

        let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect_err(part);

        assert_eq!(error.code(), ErrorCode::VmAssetMissing, "{part}");
        let issues = error.to_error_object().issues;
        let found: Vec<(IssueCode, String)> = issues
            .iter()
            .map(|issue| {
                let named = issue.details.as_ref().expect("details")["part"]
                    .as_str()
                    .expect("a part")
                    .to_owned();
                (issue.code, named)
            })
            .collect();
        assert_eq!(found, [(IssueCode::IoError, part.to_owned())], "{part}");
        assert!(
            !issues[0].message.contains("remove"),
            "{part}: {}",
            issues[0].message
        );
        assert_eq!(
            fixture.requests_since(before),
            Vec::<String>::new(),
            "{part}"
        );
        assert_eq!(fs::read_to_string(&dir).expect("read"), "x", "{part}");
    }
}

#[tokio::test]
async fn kernel_override() {
    let fixture = Fixture::new();
    let local = fixture.temp.path().join("Image");
    fs::write(&local, b"a local kernel").expect("write");
    let want = VmAssets {
        kernel_override: Some(local.clone()),
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &want, &fixture.pins())
        .await
        .expect("fetched");
    assert_eq!(ready.kernel, local);
    assert!(
        fixture
            .requests()
            .iter()
            .all(|path| !path.contains("vm-kernel")),
        "{:?}",
        fixture.requests()
    );
}

#[tokio::test]
async fn version_unknown_in_a_dry_run() {
    let fixture = Fixture::new();
    let want = VmAssets {
        harness_version: None,
        ..fixture.want()
    };
    let cx = fixture.cx(NetworkMode::Offline);
    let missing = missing_with(&cx, &want, &fixture.pins());
    let parts: Vec<&str> = missing
        .blocking
        .iter()
        .map(|(issue, _)| {
            issue.details.as_ref().expect("details")["part"]
                .as_str()
                .expect("a part")
        })
        .collect();
    assert_eq!(parts, ["kernel", "guest", "image"]);
    assert_eq!(missing.at_start, Vec::<String>::new());
}

#[tokio::test]
async fn resume_needs_no_image() {
    let mut fixture = Fixture::new();
    let (cx, _) = filled(&fixture).await;
    fs::remove_dir_all(cx.dirs().data_dir().join("vm/images")).expect("an empty vm/images");
    fixture.server = None;
    let want = VmAssets {
        image: None,
        ..fixture.want()
    };
    for network in [NetworkMode::Online, NetworkMode::Offline] {
        let cx = fixture.cx(network);
        let ready = ensure_with(&cx, &want, &fixture.pins())
            .await
            .expect("no image needed");
        assert_eq!(ready.image, None, "{network:?}");
        let missing = missing_with(&cx, &want, &fixture.pins());
        assert_eq!(missing, MissingAssets::default(), "{network:?}");
    }
}

#[tokio::test]
async fn kernel_layer_differs() {
    let fixture = Fixture::new();
    let blob = fixture
        .registry
        .blob("acme/vm-kernel", &fixture.kernel_layer)
        .expect("the layer");
    let mut other = blob.clone();
    let last = other.len() - 1;
    other[last] ^= 0xff;
    fixture.registry.set_override(
        &format!("/blobs/{}", fixture.kernel_layer),
        HttpResponse::new(200).body(other),
    );
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("the digest differs");
    assert_eq!(error.code(), ErrorCode::DigestMismatch, "{error:?}");
    assert_eq!(
        store(&cx)
            .kernel("6.18.60", &fixture.kernel)
            .expect("lookup"),
        None
    );
    assert_eq!(tmp(&cx, "vm-kernel-"), Vec::<String>::new());
    assert_eq!(tmp(&cx, "vm-layers-"), Vec::<String>::new());
}

#[tokio::test]
async fn kernel_manifest_differs() {
    let fixture = Fixture::new();
    fixture.registry.set_override(
        &format!("/manifests/{}", fixture.kernel),
        HttpResponse::new(200)
            .header("content-type", OCI_MANIFEST)
            .body(br#"{"schemaVersion":2}"#.to_vec()),
    );
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("the digest differs");
    assert_eq!(error.code(), ErrorCode::DigestMismatch, "{error:?}");
    assert_eq!(
        fixture.blob_gets("acme/vm-kernel"),
        Vec::<String>::new(),
        "no layer request"
    );
}

#[tokio::test]
async fn kernel_artifact_without_its_file() {
    let rows: [(&str, Fixture); 2] = [
        ("another file", Fixture::with_kernel(&[("other", b"x")])),
        ("two layers", {
            let fixture = Fixture::new();
            let (kernel, _) = fixture.registry.put_image(
                "acme/vm-kernel",
                "6.18.61",
                &[
                    tar_layer(&[LayerEntry::file("Image", b"k")]),
                    tar_layer(&[LayerEntry::file("other", b"x")]),
                ],
                json!({}),
            );
            Fixture { kernel, ..fixture }
        }),
    ];
    for (name, fixture) in rows {
        let cx = fixture.cx(NetworkMode::Online);
        let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
            .await
            .expect_err(name);
        assert_eq!(
            error.code(),
            ErrorCode::VmImageUnsupported,
            "{name}: {error:?}"
        );
        assert_eq!(
            store(&cx)
                .kernel("6.18.60", &fixture.kernel)
                .expect("lookup"),
            None,
            "{name}"
        );
    }
}

#[tokio::test]
async fn parts_use_the_credential_chain() {
    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    // The realm refuses anonymous pulls, so only a credential from the chain gets a token.
    fixture
        .registry
        .set_auth(pandra_test_support::RegistryAuth::Bearer {
            realm: realm.url("/token"),
            service: "fake".to_owned(),
            username: "u".to_owned(),
            password: "p".to_owned(),
            anonymous_pull: false,
            identity_token: None,
        });
    let docker = fixture.temp.path().join("home/.docker");
    fs::create_dir_all(&docker).expect("the docker directory");
    // `u:p`, as `docker login` writes it.
    let config = json!({"auths": {fixture.host.as_str(): {"auth": "dTpw"}}});
    fs::write(docker.join("config.json"), config.to_string()).expect("docker's configuration");
    let cx = fixture.cx(NetworkMode::Online);
    ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched with tokens");
    let tokens = fixture.registry.tokens_issued();
    for repository in ["acme/vm-kernel", "acme/pandra-guest"] {
        let scope = format!(
            "scope=repository%3A{}%3Apull",
            repository.replace('/', "%2F")
        );
        let users: Vec<Option<&str>> = tokens
            .iter()
            .filter(|token| token.query.contains(&scope))
            .map(|token| token.basic_user.as_deref())
            .collect();
        assert!(!users.is_empty(), "{repository}: {tokens:?}");
        assert!(
            users.iter().all(|user| *user == Some("u")),
            "{repository}: {tokens:?}"
        );
    }
}

#[tokio::test]
async fn cancelled_during_download() {
    let fixture = Fixture::new();
    // The registry cancels the run when the kernel's layer is requested.
    let token = fixture.cancel.clone();
    let layer = fixture.kernel_layer.to_string();
    let handler = fixture.registry.handler();
    let server = PlainServer::start(move |request: &HttpRequest| {
        if request.path.ends_with(&layer) {
            token.cancel();
        }
        handler(request)
    });
    let host = server.url("").trim_start_matches("http://").to_owned();
    let fixture = Fixture {
        host,
        server: Some(server),
        ..fixture
    };
    let cx = fixture.cx(NetworkMode::Online);
    let error = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect_err("cancelled");
    assert_eq!(error.code(), ErrorCode::Interrupted, "{error:?}");
    let vm = cx.dirs().data_dir().join("vm");
    let parts: Vec<String> = ["kernel", "guest", "images"]
        .iter()
        .flat_map(|dir| fs::read_dir(vm.join(dir)).into_iter().flatten())
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    assert_eq!(parts, Vec::<String>::new());
    assert_eq!(tmp(&cx, "vm-"), Vec::<String>::new());
}
