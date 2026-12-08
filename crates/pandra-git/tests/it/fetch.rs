//! Fetching pinned commits over real smart HTTP without a checkout.

use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, NetworkMode};
use pandra_git::{CommitId, FetchError, Fetcher, FetcherParts, GitError, WantRef};
use pandra_package::{Limits, Materialized};
use pandra_protocol::{GitUrl, GitUrlInput};
use pandra_test_support::{GitFixture, TempDir, TlsServer, UploadPack, git_vars};

struct Fixture {
    root: TempDir,
    main: CommitId,
    first: CommitId,
    env: EnvVars,
    cache: PathBuf,
    locks: PathBuf,
    cancel: CancelToken,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new();
        let repo = GitFixture::init(&root.path().join("remote/agents"));
        repo.write("skills/x/SKILL.md", b"---\nname: x\n---\n");
        let first = repo.commit_all("first").parse().expect("commit id");
        repo.git(&["tag", "-a", "v1", "-m", "v1"]);
        repo.git(&["tag", "light"]);
        repo.git(&["branch", "feature/x"]);
        repo.write("README.md", b"second\n");
        let main = repo.commit_all("second").parse().expect("commit id");
        let config = root.path().join("gitconfig");
        fs::write(&config, "").expect("global config");
        let ca = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pandra-test-support/data/tls/ca.pem");
        let env = EnvVars::from_vars(git_vars(&[
            ("HOME", root.path().as_os_str()),
            ("GIT_CONFIG_GLOBAL", config.as_os_str()),
            ("GIT_SSL_CAINFO", ca.as_os_str()),
        ]));
        Self {
            cache: root.path().join("cache/git"),
            locks: root.path().join("locks"),
            root,
            main,
            first,
            env,
            cancel: CancelToken::new(),
        }
    }

    fn server(&self) -> TlsServer {
        TlsServer::start(UploadPack::new(&self.root.path().join("remote")).smart_http())
    }

    fn fetcher(&self, network: NetworkMode) -> Fetcher<'_> {
        Fetcher::new(FetcherParts {
            env: &self.env,
            cache_dir: &self.cache,
            lock_dir: &self.locks,
            network,
            cancel: &self.cancel,
        })
    }

    fn cached_repo(&self) -> PathBuf {
        fs::read_dir(&self.cache)
            .expect("cache exists")
            .next()
            .expect("one repository")
            .expect("entry")
            .path()
    }
}

fn url(server: &TlsServer, path: &str) -> GitUrl {
    GitUrl::parse(&server.url(path), GitUrlInput::Definition).expect("Git URL")
}

#[tokio::test]
async fn lists_and_resolves_refs() {
    let fixture = Fixture::new();
    let server = fixture.server();
    let url = url(&server, "/agents");
    let fetcher = fixture.fetcher(NetworkMode::Online);
    let refs = fetcher.list_refs(&url).await.expect("list refs");
    assert_eq!(refs.head.as_deref(), Some("main"));
    assert_eq!(
        refs.tags,
        vec![
            ("light".into(), fixture.first.clone()),
            ("v1".into(), fixture.first.clone())
        ]
    );
    assert_eq!(
        refs.branches,
        vec![
            ("feature/x".into(), fixture.first.clone()),
            ("main".into(), fixture.main.clone())
        ]
    );
    assert_eq!(
        fetcher
            .resolve(&url, &WantRef::DefaultBranch)
            .await
            .expect("default branch"),
        fixture.main
    );
    assert_eq!(
        fetcher
            .resolve(&url, &WantRef::Tag("v1".into()))
            .await
            .expect("peeled tag"),
        fixture.first
    );
    assert_eq!(
        fetcher
            .resolve(&url, &WantRef::Branch("feature/x".into()))
            .await
            .expect("branch"),
        fixture.first
    );
    assert!(
        matches!(fetcher.resolve(&url, &WantRef::Tag("nope".into())).await, Err(FetchError::RefNotFound { name, .. }) if name == "nope")
    );
    let before = server.requests().len();
    assert_eq!(
        fetcher
            .resolve(&url, &WantRef::Rev(fixture.first.clone()))
            .await
            .expect("explicit revision"),
        fixture.first
    );
    assert_eq!(server.requests().len(), before);
}

#[tokio::test]
async fn fetches_one_commit_and_reuses_it() {
    for (variable, value) in [("GIT_WORK_TREE", "/unused"), ("GIT_DEFAULT_HASH", "sha256")] {
        let mut fixture = Fixture::new();
        fixture.env = EnvVars::from_vars(
            fixture
                .env
                .iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain([(variable.into(), value.into())]),
        );
        let server = fixture.server();
        let url = url(&server, "/agents");
        let fetched = fixture
            .fetcher(NetworkMode::Online)
            .fetch(&url, &fixture.main, None)
            .await
            .expect("fetch");
        let Materialized::Dir(tree) = fetched
            .select(Some("skills/x"), &Limits::default())
            .expect("select skill")
        else {
            panic!("directory expected")
        };
        assert_eq!(
            tree.file("SKILL.md").expect("skill file").contents(),
            b"---\nname: x\n---\n"
        );
        let before = server.requests().len();
        for mode in [NetworkMode::Online, NetworkMode::Offline] {
            let fetched = fixture
                .fetcher(mode)
                .fetch(&url, &fixture.main, None)
                .await
                .expect("cached commit");
            assert_eq!(fetched.commit(), &fixture.main);
            assert_eq!(server.requests().len(), before, "{mode:?}");
        }
    }
}

#[tokio::test]
async fn moved_pins_are_revision_not_found() {
    type Row = (
        &'static str,
        &'static str,
        Option<WantRef>,
        fn(&Result<pandra_git::FetchedCommit, FetchError>) -> bool,
    );
    let fixture = Fixture::new();
    let server = fixture.server();
    let missing = CommitId::try_new("1111111111111111111111111111111111111111").expect("commit id");
    let fetcher = fixture.fetcher(NetworkMode::Online);
    let rows: [Row; 4] = [
        (
            "moved tag",
            "/agents",
            Some(WantRef::Tag("v1".into())),
            |r| matches!(r, Err(FetchError::RevisionNotFound { .. })),
        ),
        (
            "deleted tag",
            "/agents",
            Some(WantRef::Tag("gone".into())),
            |r| matches!(r, Err(FetchError::RevisionNotFound { .. })),
        ),
        ("no fallback", "/agents", None, |r| {
            matches!(r, Err(FetchError::Fetch { .. }))
        }),
        ("transport", "/nope", Some(WantRef::Tag("v1".into())), |r| {
            matches!(r, Err(FetchError::Fetch { .. }))
        }),
    ];
    for (name, path, fallback, accepts) in rows {
        let result = fetcher
            .fetch(&url(&server, path), &missing, fallback.as_ref())
            .await;
        assert!(accepts(&result), "{name}: {result:?}");
    }
    for entry in fs::read_dir(&fixture.cache).expect("cache") {
        assert_eq!(
            GitFixture::open(&entry.expect("entry").path())
                .git(&["for-each-ref", "refs/pandra/source"]),
            ""
        );
    }
}

/// Over protocol version 0 or 1, the default before Git 2.26 and the one `protocol.version` can
/// set, Git asks for a commit no ref points to only when the server allows it, as GitHub does;
/// otherwise the error says why.
#[tokio::test]
async fn unadvertised_pins_over_protocol_version_0_or_1_need_the_server_to_allow_them() {
    for version in ["0", "1"] {
        let mut fixture = Fixture::new();
        fixture.env = EnvVars::from_vars(
            fixture
                .env
                .iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain([(
                    "GIT_CONFIG_PARAMETERS".into(),
                    format!("'protocol.version={version}'").into(),
                )]),
        );
        let remote = GitFixture::open(&fixture.root.path().join("remote/agents"));
        remote.git(&["tag", "-d", "v1", "light"]);
        remote.git(&["branch", "-D", "feature/x"]);
        let refusing = TlsServer::start(
            UploadPack::new(&fixture.root.path().join("remote"))
                .without_reachable_wants()
                .smart_http(),
        );
        let fetcher = fixture.fetcher(NetworkMode::Online);
        let main = WantRef::Branch("main".into());
        for (fallback, on) in [
            (Some(&main), "which refs/heads/main no longer points to"),
            (None, "which no branch or tag points to"),
        ] {
            let source = url(&refusing, "/agents");
            let result = fetcher.fetch(&source, &fixture.first, fallback).await;
            let Err(error @ FetchError::Unadvertised { .. }) = result else {
                panic!("version {version}, {fallback:?}: {result:?}");
            };
            // Whole, though longer than the text `Untrusted` would cut.
            assert_eq!(
                error.to_string(),
                format!(
                    "cannot fetch {}: the server does not allow asking for pinned revision {}, \
                     {on}, over Git's protocol version 0 or 1; Git 2.26 or later asks for it over \
                     protocol version 2, its default when `protocol.version` is not set{}",
                    source.as_written(),
                    fixture.first,
                    if fallback.is_some() {
                        ", or pin the source again with `pandra lock --upgrade`"
                    } else {
                        ""
                    }
                ),
                "version {version}"
            );
        }
        let allowing = fixture.server();
        fetcher
            .fetch(&url(&allowing, "/agents"), &fixture.first, Some(&main))
            .await
            .expect("a server that allows reachable commits serves it");
    }
}

#[tokio::test]
async fn sha256_repositories_are_not_supported_yet() {
    let mut fixture = Fixture::new();
    let server = fixture.server();
    fixture.env = EnvVars::default();
    let commit =
        CommitId::try_new("1111111111111111111111111111111111111111111111111111111111111111")
            .expect("SHA-256 id");
    let result = fixture
        .fetcher(NetworkMode::Online)
        .fetch(&url(&server, "/agents"), &commit, None)
        .await;
    assert!(matches!(result, Err(FetchError::Sha256Unsupported { .. })));
    assert_eq!(server.requests(), []);
    assert!(!fixture.cache.exists());
    assert!(!fixture.locks.exists());
}

#[tokio::test]
async fn hooks_never_run() {
    let fixture = Fixture::new();
    let server = fixture.server();
    let hooks = fixture.root.path().join("hooks");
    fs::create_dir(&hooks).expect("hooks directory");
    let marker = fixture.root.path().join("hook-ran");
    let hook = hooks.join("reference-transaction");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("hook");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("executable");
    fs::write(
        fixture.root.path().join("gitconfig"),
        format!("[core]\n\thooksPath = {}\n", hooks.display()),
    )
    .expect("global hooks");
    fixture
        .fetcher(NetworkMode::Online)
        .fetch(&url(&server, "/agents"), &fixture.main, None)
        .await
        .expect("fetch");
    assert!(!marker.exists());
}

#[tokio::test]
async fn stale_lock_files_are_removed() {
    let fixture = Fixture::new();
    let server = fixture.server();
    let url = url(&server, "/agents");
    let fetcher = fixture.fetcher(NetworkMode::Online);
    fetcher
        .fetch(&url, &fixture.first, None)
        .await
        .expect("first fetch");
    let repo = fixture.cached_repo();
    fs::write(repo.join("shallow.lock"), "").expect("stale shallow lock");
    fs::write(
        repo.join(format!("refs/pandra/source/{}.lock", fixture.main)),
        "",
    )
    .expect("stale ref lock");
    let cached = fetcher
        .fetch(&url, &fixture.main, None)
        .await
        .expect("fetch past stale locks");
    assert_eq!(cached.commit(), &fixture.main);
    assert!(!repo.join("shallow.lock").exists());
}

#[tokio::test]
async fn offline_fetches_nothing() {
    let mut fixture = Fixture::new();
    let server = fixture.server();
    fixture.env = EnvVars::default();
    let url = url(&server, "/agents");
    let fetcher = fixture.fetcher(NetworkMode::Offline);
    assert!(matches!(
        fetcher.list_refs(&url).await,
        Err(FetchError::Offline { .. })
    ));
    assert!(!fixture.cache.exists());
    assert!(matches!(
        fetcher.fetch(&url, &fixture.main, None).await,
        Err(FetchError::Offline { .. })
    ));
    assert!(!fixture.cache.exists());
    assert!(!fixture.locks.exists());
    assert_eq!(server.requests(), []);
}

#[tokio::test]
async fn cancellation_stops_a_fetch() {
    cancellation_stops(Fixture::new()).await;
}

/// Over protocol version 0, which Git before 2.26 speaks by default, the remote helper starts
/// `fetch-pack`, which writes `shallow.lock`; killing `git` alone would leave both running.
#[tokio::test]
async fn cancellation_stops_a_fetch_over_protocol_version_0() {
    let mut fixture = Fixture::new();
    fixture.env = EnvVars::from_vars(
        fixture
            .env
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([(
                "GIT_CONFIG_PARAMETERS".into(),
                "'protocol.version=0'".into(),
            )]),
    );
    cancellation_stops(fixture).await;
}

async fn cancellation_stops(fixture: Fixture) {
    let handler = UploadPack::new(&fixture.root.path().join("remote")).smart_http();
    let block = Arc::new(AtomicBool::new(true));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let server = TlsServer::start({
        let block = Arc::clone(&block);
        move |request| {
            if request.method == "POST" && block.swap(false, Ordering::SeqCst) {
                entered_tx
                    .lock()
                    .expect("sender")
                    .take()
                    .expect("first request")
                    .send(())
                    .expect("test waiting");
                release_rx
                    .lock()
                    .expect("receiver")
                    .recv()
                    .expect("release request");
            }
            handler(request)
        }
    });
    let url = url(&server, "/agents");
    let fetcher = fixture.fetcher(NetworkMode::Online);
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(fetcher.fetch(&url, &fixture.main, None), async {
            entered_rx.await.expect("fetch reached server");
            fixture.cancel.cancel();
        })
    })
    .await
    .expect("cancelled fetch exits");
    release_tx.send(()).expect("release server");
    assert!(matches!(result, Err(FetchError::Cancelled)), "{result:?}");
    let fresh = CancelToken::new();
    let retry = Fetcher::new(FetcherParts {
        env: &fixture.env,
        cache_dir: &fixture.cache,
        lock_dir: &fixture.locks,
        network: NetworkMode::Online,
        cancel: &fresh,
    });
    retry
        .fetch(&url, &fixture.main, None)
        .await
        .expect("retry after cancellation");
}

/// Over SSH with Pandra's own SSH command, which never asks for anything, the transport runs in
/// the fetch's process group: a cancelled fetch leaves no process of it writing to the cache.
#[tokio::test]
async fn cancellation_stops_an_ssh_transport() {
    let mut fixture = Fixture::new();
    let bin = fixture.root.path().join("bin");
    fs::create_dir(&bin).expect("create the program directory");
    let started = fixture.root.path().join("transport.started");
    // The transport's child holds this FIFO open until it exits, so its end is the reader's EOF,
    // which a check of the process right after the kill can miss: a killed process dies only once
    // it is next scheduled, which may be after the fetch returned.
    let fifo = fixture.root.path().join("transport.fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo: {made}");
    // Opened before the transport, whose open for writing waits for a reader, and without waiting
    // for a writer itself. It is read directly until its end of file, since tokio's FIFO receiver
    // never sees that end on macOS.
    let mut held = fs::File::from(
        tokio::net::unix::pipe::OpenOptions::new()
            .open_receiver(&fifo)
            .expect("open the FIFO")
            .into_nonblocking_fd()
            .expect("the FIFO's descriptor"),
    );
    // An `ssh` that starts a long-lived child of its own and never answers.
    let ssh = bin.join("ssh");
    fs::write(
        &ssh,
        "#!/bin/sh\nfor arg; do [ \"$arg\" = -G ] && exit 0; done\nsh -c 'exec 3>\"$0\"; : > \"$1\"; exec sleep 300' \"$TRANSPORT_FIFO\" \"$TRANSPORT_STARTED\" &\nwait\n",
    )
    .expect("write the program");
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").expect("PATH"));
    fixture.env = EnvVars::from_vars(
        fixture
            .env
            .iter()
            .filter(|(name, _)| *name != "PATH")
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([
                ("PATH".into(), path),
                ("TRANSPORT_FIFO".into(), fifo.into_os_string()),
                ("TRANSPORT_STARTED".into(), started.clone().into_os_string()),
            ]),
    );
    let url = GitUrl::parse("ssh://git@localhost/agents", GitUrlInput::Definition).expect("URL");
    let fetcher = fixture.fetcher(NetworkMode::Online);

    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(fetcher.fetch(&url, &fixture.main, None), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            fixture.cancel.cancel();
            loop {
                match held.read(&mut [0; 64]) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("read the FIFO: {error}"),
                }
            }
        })
    })
    .await
    .expect("the cancelled fetch ends with its transport");

    assert!(matches!(result, Err(FetchError::Cancelled)), "{result:?}");
}

#[tokio::test]
async fn git_missing_is_reported() {
    let mut fixture = Fixture::new();
    fixture.env = EnvVars::from_vars([("PATH".into(), OsString::from(fixture.root.path()))]);
    let url = GitUrl::parse("https://localhost/agents", GitUrlInput::Definition).expect("Git URL");
    assert!(matches!(
        fixture.fetcher(NetworkMode::Online).list_refs(&url).await,
        Err(FetchError::Git(GitError::CommandMissing))
    ));
}
