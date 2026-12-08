//! Unused packages, environments, and sources go; what a name, a fetch, a session, or a pin uses stays.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{InitRequest, LockfileMode, PruneRequest, build_project, init, system_prune_in};
use pandra_package::{Digest, Limits, Package};
use pandra_protocol::{ErrorCode, IssueCode, PrunedCounts};
use pandra_state::Environments;
use serde_json::json;

use super::{Fixture, package, package_dir, tree};
use crate::common::{bundle, make_writable};

/// A package whose manifest pins sources: a prompt, instructions, and a skill as
/// dependencies, and an MCP server's registry entry.
const PINNING_PACKAGE: &[u8] =
    include_bytes!("../../../../pandra-package/tests/vectors/valid/full/expected/archive.tar");

/// The sources [`PINNING_PACKAGE`] pins, as its `agent.json` names them.
const PINNED_SOURCES: &[&str] = &[
    "sha256:a10f73f1f929733308a428dc762c62f7e8235a38be9a60e091337f9cd20820ce",
    "sha256:ab8c159d0cfc2675bedadf9b61c188fe56c27bb6e657098d95be0410f698a428",
    "sha256:2d5f050ab513cf06c803f3edcbea301c04d8dd5b639adcf8894802f8669fa2fc",
    "sha256:5514aa62d7f6d35878172bde87fc2ed824a9e0d7bc0fb3c4e9cec252d2971e2f",
];

/// A package that holds a plugin's whole directory for its hooks.
const HOOKS_PACKAGE: &[u8] =
    include_bytes!("../../../../pandra-package/tests/vectors/valid/hooks/expected/archive.tar");

/// The plugin directory [`HOOKS_PACKAGE`] pins, as its `agent.json` names it.
const HOOKS_SOURCES: &[&str] =
    &["sha256:59b3dfd66e7bf11cdaf7acb2e449bb57515874453ac1b7d7f2bfbe97235e398d"];

/// The environment uv would build for code no package carries.
const OTHER_BUNDLE: &str = "0000000000000000000000000000000000000000000000000000000000000001";

/// Breaks what a session uses in the data directory, given the session's package digest.
type Break = fn(&Path, &Digest);

/// Builds a project whose bundled server `notes` is of the `uv` runtime, publishes its package,
/// and makes the uv environments of the server's code and of [`OTHER_BUNDLE`]: the package's
/// digest, the code's digest in hex, and the directory that holds the environments.
async fn bundled(fixture: &Fixture) -> (Digest, String, PathBuf) {
    let project = fixture.home.path().join("project");
    fs::create_dir(&project).expect("create the project");
    let cx = ContextBuilder::new(&project)
        .var("HOME", fixture.home.path())
        .build()
        .expect("HOME is set");
    init(&cx, InitRequest::default()).await.expect("init");
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(&bundle::notes(&project, "uv"));
    fs::write(&definition, text).expect("write pandra.toml");
    let built = build_project(&cx, &project, LockfileMode::Frozen)
        .await
        .expect("build");
    let code = built.package.tree().subtree("mcp/notes").digest().hex();
    let digest = fixture.publish(&built.package);
    let environments = fixture.cx.dirs().cache_dir().join("mcp-uv");
    for name in [code.as_str(), OTHER_BUNDLE] {
        fs::create_dir_all(environments.join(name).join("lib")).expect("an environment");
        fs::write(environments.join(name).join("lib/module.py"), b"pass\n").expect("a module");
    }
    (digest, code, environments)
}

fn source_file(data: &Path, digest: &str) -> PathBuf {
    data.join("sources/sha256")
        .join(digest.strip_prefix("sha256:").expect("a digest"))
}

#[tokio::test]
async fn packages() {
    let fixture = Fixture::new();
    let unused = fixture.publish(&package("unused"));
    let named = fixture.publish(&package("named"));
    let fetched = fixture.publish(&package("fetched"));
    let used = fixture.publish(&package("used"));
    fixture.bind("named", named);
    fixture.fetch(fetched);
    fixture.session(1, used, None);

    let removed = fixture.prune().await;

    assert_eq!(removed.packages, 1);
    assert!(!package_dir(fixture.data(), &unused).exists());
    for kept in [named, fetched, used] {
        assert!(package_dir(fixture.data(), &kept).is_dir(), "{kept}");
    }
}

#[tokio::test]
async fn environments() {
    let fixture = Fixture::new();
    let digest = fixture.publish(&package("used"));
    fixture.bind("used", digest);
    let used = fixture.generation(1);
    let stale = Environments::open(fixture.cx.dirs())
        .expect("open the environments")
        .ensure_generation(&used.environment, &json!({}), &tree("CLAUDE.md", b"Old.\n"))
        .expect("a generation");
    // Prepared and never used, as `pandra sync` leaves one.
    let prepared = fixture.generation(2);
    fixture.session(1, digest, Some(&used));

    let removed = fixture.prune().await;

    assert_eq!((removed.environments, removed.generations), (1, 1));
    assert!(used.dir.is_dir());
    assert!(!stale.dir.exists());
    assert!(!prepared.dir.exists());
}

#[tokio::test]
async fn sources() {
    let rows: [(&str, &[u8], &[&str]); 2] = [
        (
            "dependencies and a registry entry",
            PINNING_PACKAGE,
            PINNED_SOURCES,
        ),
        (
            "a plugin's directory for its hooks",
            HOOKS_PACKAGE,
            HOOKS_SOURCES,
        ),
    ];
    for (row, archive, pinned) in rows {
        let fixture = Fixture::new();
        let pinning = Package::from_archive(archive, &Limits::default()).expect("a package");
        let digest = fixture.publish(&pinning);
        fixture.bind("reviewer", digest);
        let unreferenced =
            "sha256:0000000000000000000000000000000000000000000000000000000000000001";
        for source in pinned.iter().chain([&unreferenced]) {
            let file = source_file(fixture.data(), source);
            fs::create_dir_all(file.parent().expect("a parent")).expect("create the store");
            fs::write(&file, b"content").expect("keep a source");
        }

        let removed = fixture.prune().await;

        assert_eq!(removed.sources, 1, "{row}");
        assert!(!source_file(fixture.data(), unreferenced).exists(), "{row}");
        for source in pinned {
            assert!(
                source_file(fixture.data(), source).is_file(),
                "{row}: {source}"
            );
        }
    }
}

#[tokio::test]
async fn mcp_environments() {
    // A stored package that no session uses holds no environment, as for agent environments.
    let rows = [
        ("a session's package", true, 2),
        ("a named package", false, 3),
    ];
    for (row, in_session, removed_count) in rows {
        let fixture = Fixture::new();
        let (digest, code, environments) = bundled(&fixture).await;
        // What a prune that stopped after moving an environment aside left.
        let leftover = environments.join(format!(".{OTHER_BUNDLE}.1.remove"));
        fs::create_dir(&leftover).expect("a leftover");
        fixture.bind("reviewer", digest);
        if in_session {
            fixture.session(1, digest, None);
        }

        let removed = fixture.prune().await;

        assert_eq!(removed.mcp_environments, removed_count, "{row}");
        assert_eq!(environments.join(&code).is_dir(), in_session, "{row}");
        assert!(!environments.join(OTHER_BUNDLE).exists(), "{row}");
        assert!(!leftover.exists(), "{row}");
        let names: Vec<_> = fs::read_dir(&environments)
            .expect("list the environments")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names.len(), usize::from(in_session), "{row}: {names:?}");
    }
}

#[tokio::test]
async fn mcp_environments_stay_while_what_sessions_use_is_unknown() {
    let rows: [(&str, Break); 3] = [
        ("an unreadable session record", |data, _| {
            let dir = data.join("sessions/0123456789abcdef0123456789abcdef");
            fs::create_dir_all(&dir).expect("a session directory");
            fs::write(dir.join("session.json"), "not JSON").expect("break the record");
        }),
        ("an unreadable package", |data, digest| {
            let dir = package_dir(data, digest);
            make_writable(&dir);
            fs::remove_file(dir.join("agent.json")).expect("remove agent.json");
            fs::write(dir.join("agent.json"), "not JSON").expect("break agent.json");
        }),
        ("a missing package", |data, digest| {
            let dir = package_dir(data, digest);
            // Moving a directory to another parent rewrites its `..`.
            make_writable(&dir);
            fs::rename(dir, data.join("moved")).expect("move the package");
        }),
    ];
    for (row, broken) in rows {
        let fixture = Fixture::new();
        let (digest, code, environments) = bundled(&fixture).await;
        fixture.session(1, digest, None);
        broken(fixture.data(), &digest);

        let document = fixture.prune_document().await;

        assert_eq!(document.removed.mcp_environments, 0, "{row}");
        assert!(environments.join(OTHER_BUNDLE).is_dir(), "{row}");
        assert!(environments.join(&code).is_dir(), "{row}");
        let warned = document.warnings.iter().any(|warning| {
            warning.code == IssueCode::RecordInvalid
                && warning.message.contains("MCP server environments")
        });
        assert!(warned, "{row}: {:?}", document.warnings);
    }
}

#[tokio::test]
async fn an_mcp_environment_listing_that_fails_is_reported() {
    // A mode of 311 refuses nobody to root.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    let (digest, _, environments) = bundled(&fixture).await;
    fixture.bind("reviewer", digest);
    fs::set_permissions(&environments, fs::Permissions::from_mode(0o311))
        .expect("make the directory unlistable");

    let error = system_prune_in(
        &fixture.cx,
        PruneRequest::default(),
        fixture.fallback_root.path(),
    )
    .await
    .expect_err("the listing fails");

    fs::set_permissions(&environments, fs::Permissions::from_mode(0o755))
        .expect("make the directory listable");
    assert_eq!(error.code(), ErrorCode::RemovalIncomplete, "{error}");
    assert!(environments.join(OTHER_BUNDLE).is_dir());
}

#[tokio::test]
async fn managed_harnesses_stay() {
    let fixture = Fixture::new();
    let installation = fixture.data().join("harnesses/claude-code/2.1.322");
    fs::create_dir_all(&installation).expect("create an installation");
    fs::write(installation.join("claude"), b"binary").expect("install the harness");

    let removed = fixture.prune().await;

    assert_eq!(removed, PrunedCounts::default());
    assert!(installation.join("claude").is_file());
}
