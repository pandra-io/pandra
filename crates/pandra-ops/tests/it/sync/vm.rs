//! `pandra sync` on the VM backend: the kernel, the guest's RAM disk, the image, and the
//! harness's Linux build prepared ahead, what is missing listed with its step, and the refusals
//! that come before anything is installed.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_harness::managed::{Platform, release_version};
use pandra_ops::testing::test_guest;
use pandra_ops::{
    Context, ContextOptions, HarnessTarget, InstallRequest, RunOptions, RunRequest, SyncRequest,
    dry_run, harness_install, sync,
};
use pandra_package::Digest;
use pandra_protocol::{
    Backend, ErrorCode, Event, HarnessKind, IssueCode, Phase, SyncVm, VmHarnessDocument,
};
use pandra_state::VmStore;
use pandra_test_support::{FakeOciRegistry, LayerEntry, PlainServer, TempDir, tar_layer};
use serde_json::json;

use super::{STABLE, SyncFixture, commands, failure, on_claude_code};
use crate::common::Recorder;
use crate::common::runs::request;

/// The guest binary `[vm] guest` names.
const GUEST: &[u8] = b"a guest";

/// A project, the fake bucket, the tests' registry holding the image `[vm] image` names, and
/// the files `[vm] kernel` and `guest` name.
struct VmSync {
    fixture: SyncFixture,
    server: PlainServer,
    guest: TempDir,
    image: String,
}

impl VmSync {
    /// The fixture configured with `config` after the `[vm]` table.
    fn new(config: &str) -> Self {
        let fixture = SyncFixture::plain();
        let registry = FakeOciRegistry::new();
        let server = PlainServer::start(registry.handler());
        let host = server.url("").trim_start_matches("http://").to_owned();
        let layer = tar_layer(&[
            LayerEntry::dir("etc"),
            LayerEntry::file("etc/os-release", b"ID=debian\n"),
        ]);
        registry.put_image(
            "acme/dev",
            "1",
            &[layer],
            json!({"config": {"Env": ["PATH=/usr/bin"], "Labels": {"io.pandra.vm-base": "1"}}}),
        );
        let parts = fixture.sources.root.path().join("vm-parts");
        fs::create_dir(&parts).expect("create the parts' directory");
        fs::write(parts.join("kernel"), b"a kernel").expect("write the kernel");
        fs::write(parts.join("guest"), GUEST).expect("write the guest");
        let image = format!("{host}/acme/dev:1");
        fixture.configure(&format!(
            "[vm]\nimage = \"{image}\"\nkernel = \"{}\"\nguest = \"{}\"\n{config}",
            parts.join("kernel").display(),
            parts.join("guest").display()
        ));
        Self {
            fixture,
            server,
            guest: TempDir::new(),
            image,
        }
    }

    /// A context in the project with the test guest, on `network`.
    fn context(&self, network: NetworkMode) -> Context {
        self.fixture.context(ContextOptions {
            network,
            test_guest: Some(test_guest(self.guest.path())),
            ..ContextOptions::default()
        })
    }

    /// The requests the registry and the bucket have had so far.
    fn requests(&self) -> (usize, usize) {
        (
            self.server.requests().len(),
            self.fixture.releases.requests().len(),
        )
    }

    /// The guest's RAM disk, when it is written.
    fn initrd(&self) -> Option<PathBuf> {
        VmStore::new(&self.fixture.sources.dirs(), pandra_image::WRITER_VERSION)
            .initrd(&Digest::sha256(b"pandra-local-guest:a guest"))
            .expect("the lookup")
    }
}

fn on_the_vm() -> SyncRequest {
    SyncRequest {
        backend: Some(Backend::Vm),
        ..on_claude_code()
    }
}

/// The parts the issues of `error` name, in order.
fn parts(error: &pandra_protocol::ErrorObject) -> Vec<(IssueCode, String)> {
    error
        .issues
        .iter()
        .map(|issue| {
            let part = issue
                .details
                .as_ref()
                .and_then(|details| details["part"].as_str())
                .unwrap_or_default();
            (issue.code, part.to_owned())
        })
        .collect()
}

/// `--backend vm`, or a configuration that selects the VM, prepares every part, after which a
/// dry run offline fetches nothing at start.
#[tokio::test]
async fn a_vm_sync_prepares_an_offline_run() {
    let rows = [
        ("--backend vm", Some(Backend::Vm), ""),
        (
            "the configuration selects the VM",
            None,
            "[defaults]\nbackend = \"vm\"\n",
        ),
    ];
    for (name, backend, config) in rows {
        let vm = VmSync::new(config);

        let document = sync(
            &vm.context(NetworkMode::Online),
            SyncRequest {
                backend,
                ..on_claude_code()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: the sync: {error:?}"));

        assert_eq!(
            (document.backend, document.vm),
            (
                Backend::Vm,
                Some(SyncVm {
                    image: Some(vm.image.clone()),
                    kernel: None,
                    harness: Some(VmHarnessDocument {
                        name: HarnessKind::ClaudeCode,
                        version: Some(STABLE.to_owned()),
                    }),
                })
            ),
            "{name}"
        );
        assert_eq!(
            vm.fixture.installed(),
            [STABLE.to_owned(), format!("{STABLE}-linux-arm64")],
            "{name}: the host's harness, whose version names the Linux build"
        );
        assert!(vm.initrd().is_some(), "{name}: the RAM disk is written");

        let before = vm.requests();
        let plan = dry_run(
            &vm.context(NetworkMode::Offline),
            RunRequest {
                harness: Some(HarnessKind::ClaudeCode),
                options: RunOptions {
                    backend,
                    ..RunOptions::default()
                },
                ..request()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: the dry run: {error:?}"));
        // Only what every run checks at start: no part of the VM is fetched then.
        assert_eq!(
            (plan.checked_at_start, plan.problems.len()),
            (
                vec![
                    "model and effort support".to_owned(),
                    "secret values".to_owned()
                ],
                0
            ),
            "{name}: {:?}",
            plan.problems
        );
        assert_eq!(vm.requests(), before, "{name}");
    }
}

/// Offline, the kernel, the image, and the pinned harness's Linux build are each listed with
/// the sync that fetches them, and the guest this build does not pin with no step.
#[tokio::test]
async fn a_vm_sync_offline_lists_what_is_missing() {
    let vm = VmSync::new("");
    // The build's pinned kernel, and a guest this build does not pin.
    let config = format!(
        "[vm]\nimage = \"{}\"\n[harnesses.claude-code]\nversion = \"2.1.311\"\n",
        vm.image
    );
    vm.fixture.configure(&config);

    let error = failure(sync(&vm.context(NetworkMode::Offline), on_the_vm()).await);

    assert_eq!(
        (error.code, parts(&error), commands(&error)),
        (
            ErrorCode::SyncIncomplete,
            vec![
                (IssueCode::VmAssetMissing, "kernel".to_owned()),
                (IssueCode::VmAssetMissing, "guest".to_owned()),
                (IssueCode::VmAssetMissing, "image".to_owned()),
                (IssueCode::VmAssetMissing, "harness".to_owned()),
            ],
            vec!["pandra sync . --harness claude-code --backend vm".to_owned()]
        )
    );
    assert_eq!(vm.requests(), (0, 0));
    assert_eq!(vm.fixture.installed(), Vec::<String>::new());
}

/// With manual downloads the harness's Linux build is listed with the install that fetches it,
/// and the rest is prepared; once that install ran, the sync completes.
#[tokio::test]
async fn manual_downloads_hold_back_the_harness() {
    let vm = VmSync::new(
        "[harnesses]\ndownloads = \"manual\"\n[harnesses.claude-code]\nversion = \"2.1.311\"\n",
    );
    let cx = vm.context(NetworkMode::Online);

    let error = failure(sync(&cx, on_the_vm()).await);

    assert_eq!(
        (error.code, parts(&error), commands(&error)),
        (
            ErrorCode::SyncIncomplete,
            vec![(IssueCode::VmAssetMissing, "harness".to_owned())],
            vec!["pandra harness install claude-code@2.1.311 --platform linux-arm64".to_owned()]
        )
    );
    assert!(vm.initrd().is_some(), "the RAM disk is written");
    assert_eq!(
        vm.fixture.releases.requests().len(),
        0,
        "no harness download"
    );

    // The step as printed.
    harness_install(
        &cx,
        &InstallRequest {
            targets: vec![HarnessTarget {
                kind: HarnessKind::ClaudeCode,
                version: Some(release_version("2.1.311").expect("a release")),
            }],
            platform: Some(Platform::LINUX_ARM64),
        },
    )
    .await
    .expect("the install");
    let registry = vm.server.requests().len();
    let document = sync(&cx, on_the_vm()).await.expect("the sync completes");
    assert_eq!(
        document
            .vm
            .and_then(|vm| vm.harness)
            .and_then(|harness| harness.version)
            .as_deref(),
        Some("2.1.311")
    );
    assert_eq!(
        vm.server.requests().len(),
        registry,
        "the image was fetched before"
    );
}

/// Without `--backend vm` and with no configuration that selects it, a sync prepares the host
/// only, though `[vm]` names the parts.
#[tokio::test]
async fn a_host_sync_is_unchanged() {
    let vm = VmSync::new("");

    let document = sync(&vm.context(NetworkMode::Online), on_claude_code())
        .await
        .expect("the sync");

    assert_eq!((document.backend, document.vm), (Backend::Host, None));
    assert_eq!(vm.fixture.installed(), [STABLE]);
    assert_eq!(vm.server.requests().len(), 0);
    assert!(vm.initrd().is_none());
}

/// A machine that cannot run a VM fails the sync before anything is installed, with the sync on
/// the host as its step; the flag's refusal comes before the reference is resolved.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_machine_without_the_vm_fails_first() {
    let vm = VmSync::new("");
    let cx = vm.fixture.context(ContextOptions::default());

    let error = failure(sync(&cx, on_the_vm()).await);

    assert_eq!(
        (
            error.code,
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>(),
            commands(&error)
        ),
        (
            ErrorCode::PreflightFailed,
            vec![IssueCode::BackendUnsupported],
            vec!["pandra sync --harness claude-code --backend host".to_owned()]
        )
    );
    assert_eq!(vm.requests(), (0, 0));
    assert_eq!(vm.fixture.installed(), Vec::<String>::new());

    // The step as printed.
    sync(
        &cx,
        SyncRequest {
            backend: Some(Backend::Host),
            ..on_claude_code()
        },
    )
    .await
    .expect("the sync on the host");
    let missing = failure(
        sync(
            &cx,
            SyncRequest {
                reference: Some("missing-agent".to_owned()),
                ..on_the_vm()
            },
        )
        .await,
    );
    assert_eq!(
        missing
            .issues
            .iter()
            .map(|issue| issue.code)
            .collect::<Vec<_>>(),
        [IssueCode::BackendUnsupported]
    );
}

/// A part that blocks the VM, here a guest this build does not pin, holds back only itself: the
/// image and the harness's Linux build are still prepared.
#[tokio::test]
async fn a_blocked_part_holds_back_only_itself() {
    let vm = VmSync::new("");
    vm.fixture.configure(&format!(
        "[vm]\nimage = \"{}\"\nkernel = \"{}\"\n[harnesses.claude-code]\nversion = \"2.1.311\"\n",
        vm.image,
        vm.fixture
            .sources
            .root
            .path()
            .join("vm-parts/kernel")
            .display()
    ));

    let error = failure(sync(&vm.context(NetworkMode::Online), on_the_vm()).await);

    assert_eq!(
        (error.code, parts(&error)),
        (
            ErrorCode::SyncIncomplete,
            vec![(IssueCode::VmAssetMissing, "guest".to_owned())]
        )
    );
    let image = VmStore::new(&vm.fixture.sources.dirs(), pandra_image::WRITER_VERSION)
        .image_for(&vm.image)
        .expect("the lookup");
    assert!(image.is_some(), "the image is prepared");
    assert_eq!(
        vm.fixture.installed(),
        ["2.1.311-linux-arm64"],
        "the harness's Linux build is prepared"
    );
}

/// `--no-install-project` builds nothing to plan a VM from, so on the VM backend, by the flag or
/// the configuration, it is a usage error before anything is fetched or installed.
#[tokio::test]
async fn no_install_project_refuses_the_vm() {
    let rows = [
        ("--backend vm", Some(Backend::Vm), ""),
        ("the configuration", None, "[defaults]\nbackend = \"vm\"\n"),
    ];
    // A machine that runs a VM, and one that cannot: the arguments decide before the machine.
    for with_guest in [true, false] {
        for (name, backend, config) in rows {
            let vm = VmSync::new(config);
            let cx = if with_guest {
                vm.context(NetworkMode::Online)
            } else {
                vm.fixture.context(ContextOptions::default())
            };

            let error = failure(
                sync(
                    &cx,
                    SyncRequest {
                        backend,
                        no_install_project: true,
                        ..on_claude_code()
                    },
                )
                .await,
            );

            assert_eq!(
                error.code,
                ErrorCode::UsageError,
                "{name}, a guest: {with_guest}: {error:?}"
            );
            assert_eq!(vm.requests(), (0, 0), "{name}");
            assert_eq!(vm.fixture.installed(), Vec::<String>::new(), "{name}");
        }
    }
}

/// The download of an image's layer shows its bytes under the layer's phase, up to the layer's
/// whole size.
#[tokio::test]
async fn an_image_layer_shows_its_bytes() {
    let vm = VmSync::new("");
    let events = Arc::new(Recorder::default());
    let cx = vm
        .context(NetworkMode::Online)
        .with_events(Arc::<Recorder>::clone(&events));

    sync(&cx, on_the_vm()).await.expect("the sync");

    let events = events.events();
    let layer = format!("image {}, layer 1 of 1", vm.image);
    let start = events
        .iter()
        .position(|event| {
            matches!(event, Event::Progress { phase: Phase::Fetching, subject } if subject.as_deref() == Some(layer.as_str()))
        })
        .unwrap_or_else(|| panic!("the layer's phase: {events:?}"));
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
