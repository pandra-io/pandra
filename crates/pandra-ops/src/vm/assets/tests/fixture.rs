//! The fixture the assets tests share: the tests' registry, which holds the image and the kernel
//! artifact, the guest's release, the fake release bucket, which holds the harness's Linux build,
//! a data directory, and the builders of guest binaries.

use super::*;

const VERSION: &str = "2.1.327";
pub(super) const SYNC: [&str; 7] = [
    "pandra",
    "sync",
    "ghcr.io/acme/reviewer:1.2.0",
    "--harness",
    "claude-code",
    "--backend",
    "vm",
];

/// The image's configuration: its label and one variable.
pub(super) fn image_config() -> Value {
    json!({"config": {"Env": ["PATH=/usr/bin"], "Labels": {"io.pandra.vm-base": "1"}}})
}

pub(super) fn image_layer() -> Vec<u8> {
    tar_layer(&[
        LayerEntry::dir("etc"),
        LayerEntry::file("etc/os-release", b"ID=debian\n"),
    ])
}

/// The registry, the guest's release, the release bucket, a data directory, and pins that name
/// the registry and the guest's release.
pub(super) struct Fixture {
    pub(super) temp: TempDir,
    pub(super) registry: FakeOciRegistry,
    pub(super) server: Option<PlainServer>,
    pub(super) releases: Option<FakeReleaseServer>,
    pub(super) host: String,
    pub(super) kernel: Digest,
    pub(super) kernel_layer: Digest,
    /// The key of the guest the pins' release gives.
    pub(super) guest: Digest,
    /// The server of the guest's release.
    pub(super) guest_server: Option<TlsServer>,
    /// The download URL of the guest's release on [`Fixture::guest_server`].
    pub(super) guest_url: String,
    pub(super) cancel: CancelToken,
}

impl Fixture {
    pub(super) fn new() -> Self {
        Self::with_release(Release::published())
    }

    /// A fixture whose kernel artifact's one layer holds `files`.
    pub(super) fn with_kernel(files: &[(&str, &[u8])]) -> Self {
        Self::with(files, Release::published())
    }

    /// A fixture whose guest's release server answers as `release` says.
    pub(super) fn with_release(release: Release) -> Self {
        Self::with(&[("Image", b"kernel")], release)
    }

    fn with(files: &[(&str, &[u8])], release: Release) -> Self {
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
        let guest_server = TlsServer::start(release_handler(release));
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
            guest: crate::vm::release_guest_key(),
            guest_url: guest_server.url(RELEASE_PATH),
            guest_server: Some(guest_server),
            cancel,
        }
    }

    pub(super) fn pins(&self) -> VmPins {
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        VmPins {
            kernel: OciPin {
                version: "6.18.60",
                reference: leak(format!("{}/acme/vm-kernel@{}", self.host, self.kernel)),
            },
            guest: Some(GuestRelease {
                version: "0.1.0",
                url: leak(self.guest_url.clone()),
            }),
            base_image: "ghcr.io/acme/vm-base@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        }
    }

    /// The running executable the context names, as a cargo build lays it out; nothing is there.
    pub(super) fn executable(&self) -> PathBuf {
        self.temp.path().join("target/debug/pandra")
    }

    pub(super) fn without_guest(&self) -> VmPins {
        VmPins {
            guest: None,
            ..self.pins()
        }
    }

    pub(super) fn cx(&self, network: NetworkMode) -> Context {
        self.cx_with(network, "")
    }

    /// A context with `config` as its configuration file.
    pub(super) fn cx_with(&self, network: NetworkMode, config: &str) -> Context {
        self.cx_started(network, config, &self.executable())
    }

    /// A context with `config` as its configuration file, whose executable was started by the
    /// path `executable`.
    pub(super) fn cx_started(
        &self,
        network: NetworkMode,
        config: &str,
        executable: &Path,
    ) -> Context {
        self.context(network, config, executable, OperationLimits::default())
    }

    /// An online context whose operations hold to `limits`.
    pub(super) fn cx_limited(&self, limits: OperationLimits) -> Context {
        self.context(NetworkMode::Online, "", &self.executable(), limits)
    }

    fn context(
        &self,
        network: NetworkMode,
        config: &str,
        executable: &Path,
        limits: OperationLimits,
    ) -> Context {
        let file = self.temp.path().join("config.toml");
        fs::write(&file, config).expect("write the configuration");
        let releases = self.releases.as_ref();
        // The release bucket and the guest's release share the test authority.
        ContextBuilder::new(self.temp.path())
            .vars(hermetic_env(self.temp.path()))
            .var("SSL_CERT_FILE", test_ca_file())
            .pandra_bin(executable)
            .options(ContextOptions {
                config_file: Some(file),
                network,
                limits,
                harness_releases_base: releases.map(FakeReleaseServer::base_url),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_cancel(self.cancel.clone())
    }

    pub(super) fn image(&self, tag: &str) -> OciReference {
        OciReference {
            registry: self.host.clone(),
            repository: "acme/dev".to_owned(),
            tag: Some(tag.to_owned()),
            digest: None,
        }
    }

    pub(super) fn want(&self) -> VmAssets {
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
    pub(super) fn harness_step(&self) -> String {
        format!(
            "pandra --config-file {} harness install claude-code@2.1.327 --platform linux-arm64",
            self.temp.path().join("config.toml").display()
        )
    }

    /// How many requests the registry, the bucket, and the guest's release have had so far.
    pub(super) fn marks(&self) -> (usize, usize, usize) {
        (
            self.server
                .as_ref()
                .map_or(0, |server| server.requests().len()),
            self.releases
                .as_ref()
                .map_or(0, |releases| releases.requests().len()),
            self.guest_requests().len(),
        )
    }

    /// The paths the registry, the bucket, and the guest's release were asked for after `marks`.
    pub(super) fn requests_since(
        &self,
        (registry, bucket, guest): (usize, usize, usize),
    ) -> Vec<String> {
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
        requests.extend(
            self.guest_requests()[guest..]
                .iter()
                .map(|request| request.path.clone()),
        );
        requests
    }

    /// The paths the registry, the bucket, and the guest's release were asked for so far.
    pub(super) fn requests(&self) -> Vec<String> {
        self.requests_since((0, 0, 0))
    }

    /// The guest's release's requests so far.
    pub(super) fn guest_requests(&self) -> Vec<HttpRequest> {
        self.guest_server
            .as_ref()
            .map_or_else(Vec::new, TlsServer::requests)
    }

    /// The blob requests of `repository` so far.
    pub(super) fn blob_gets(&self, repository: &str) -> Vec<String> {
        let prefix = format!("/v2/{repository}/blobs/");
        self.requests()
            .into_iter()
            .filter(|path| path.starts_with(&prefix))
            .collect()
    }
}

pub(super) fn store(cx: &Context) -> VmStore {
    VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION)
}

pub(super) fn data(cx: &Context) -> PathBuf {
    cx.dirs().data_dir().to_path_buf()
}

/// The names in the data directory's `tmp/` that start with `prefix`.
pub(super) fn tmp(cx: &Context, prefix: &str) -> Vec<String> {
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

pub(super) fn images(cx: &Context) -> Vec<String> {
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
pub(super) async fn filled(fixture: &Fixture) -> (Context, ReadyAssets) {
    let cx = fixture.cx(NetworkMode::Online);
    let ready = ensure_with(&cx, &fixture.want(), &fixture.pins())
        .await
        .expect("fetched");
    (cx, ready)
}

pub(super) fn issue_parts(error: &OpError) -> Vec<String> {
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

pub(super) fn steps(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .filter_map(|step| step.command)
        .collect()
}

/// Records every event an operation emits.
#[derive(Debug, Default)]
pub(super) struct Recorder(pub(super) std::sync::Mutex<Vec<Event>>);

impl crate::EventSink for Recorder {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

/// `EM_AARCH64` and `EM_X86_64`.
pub(super) const AARCH64: u8 = 183;
pub(super) const X86_64: u8 = 62;

/// The marker of a build of `version` at `commit`, as the spec gives its form.
pub(super) fn marker(version: &str, commit: &str) -> Vec<u8> {
    format!("pandra-build-id:{version}:{commit};").into_bytes()
}

/// This build's marker.
pub(super) fn own_marker() -> Vec<u8> {
    marker(
        env!("CARGO_PKG_VERSION"),
        option_env!("PANDRA_BUILD_COMMIT").unwrap_or(""),
    )
}

/// A 64-bit little-endian ELF executable for `machine`, with one program header after its 64-byte
/// header, whose bytes then hold `tag`, which tells two such files apart, and `marker` at `offset`
/// after the header.
pub(super) fn elf(machine: u8, marker: &[u8], offset: usize, tag: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
    bytes.resize(16, 0);
    // `e_type` `ET_EXEC` and `e_machine`.
    bytes.extend_from_slice(&[2, 0, machine, 0]);
    bytes.resize(32, 0);
    // `e_phoff`.
    bytes.extend_from_slice(&64u64.to_le_bytes());
    bytes.resize(52, 0);
    // `e_ehsize` 64, `e_phentsize` 56, and `e_phnum` 1.
    bytes.extend_from_slice(&[64, 0, 56, 0, 1, 0]);
    bytes.resize(64 + 56, 0);
    bytes.extend_from_slice(tag);
    bytes.resize(64 + offset, b'p');
    bytes.extend_from_slice(marker);
    bytes.extend_from_slice(b"pandra-build-id:");
    bytes
}

/// A guest of this build, told apart by `tag`.
pub(super) fn own_guest(tag: &[u8]) -> Vec<u8> {
    elf(AARCH64, &own_marker(), 64, tag)
}
