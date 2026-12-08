//! Package, OCI registry, and Git remote fixtures shared by console tests.

use std::fs;
use std::path::Path;

use pandra_ops::{BuildOutput, BuildRequest, LockfileMode, build};
use pandra_package::{Limits, OciArtifact, read_package_file};
use pandra_test_support::{FakeOciRegistry, PlainServer};

use super::{Sandbox, block_on};

/// The package `project` of the sandbox builds with `tables` added.
pub(crate) fn artifact(sandbox: &Sandbox, project: &str, tables: &str) -> OciArtifact {
    package_of(sandbox, &sandbox.project(project, tables))
}

/// The package the project in `dir` builds, as [`artifact`] gives it.
pub(crate) fn package_of(sandbox: &Sandbox, dir: &Path) -> OciArtifact {
    let file = dir.with_extension("agent.tar");
    block_on(build(
        &sandbox.context_in(dir),
        BuildRequest {
            project: None,
            output: BuildOutput::File(file.clone()),
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build the package file");
    let bytes = fs::read(file).expect("read the package file");
    read_package_file(&bytes, &Limits::default())
        .expect("a package file")
        .artifact
}

/// A registry serving `artifact` as `acme/plain:1.0.0`, and the reference.
pub(crate) fn serving(artifact: &OciArtifact) -> (FakeOciRegistry, PlainServer, String) {
    let registry = FakeOciRegistry::new();
    registry.put_package("acme/plain", Some("1.0.0"), artifact);
    let server = PlainServer::start(registry.handler());
    let host = server
        .url("")
        .strip_prefix("http://")
        .expect("a plain URL")
        .to_owned();
    (registry, server, format!("{host}/acme/plain:1.0.0"))
}

/// Serves the agent `reviewer` of a Git repository over HTTPS, its default branch at `head`
/// and its tag `v1` at `tagged`, and gives the default branch's reference, which is the agent's
/// identity, and the server, which serves while it lives.
pub(crate) fn serve_git_agent(
    sandbox: &mut Sandbox,
    tagged: &str,
    head: &str,
) -> (String, pandra_test_support::TlsServer) {
    serve_git_agent_in(sandbox, "reviewer", tagged, head)
}

/// [`serve_git_agent`] with the agent in the repository's subdirectory `dir`.
pub(crate) fn serve_git_agent_in(
    sandbox: &mut Sandbox,
    dir: &str,
    tagged: &str,
    head: &str,
) -> (String, pandra_test_support::TlsServer) {
    use pandra_test_support::{GitFixture, TlsServer, UploadPack};
    let root = sandbox.root.path().to_owned();
    let repo = GitFixture::init(&root.join("remote/acme/agents.git"));
    let manifest = |version: &str| {
        format!(
            "name = \"reviewer\"\nversion = \"{version}\"\n\n[[instructions]]\npath = \"instructions.md\"\n"
        )
    };
    repo.write(&format!("{dir}/pandra.toml"), manifest(tagged).as_bytes());
    repo.write(&format!("{dir}/instructions.md"), b"Review.\n");
    repo.commit_all("v1");
    repo.git(&["tag", "v1"]);
    repo.write(&format!("{dir}/pandra.toml"), manifest(head).as_bytes());
    repo.write(&format!("{dir}/instructions.md"), b"Review again.\n");
    repo.commit_all("v2");
    fs::write(root.join("gitconfig"), "").expect("the global Git configuration");
    let server = TlsServer::start(UploadPack::new(&root.join("remote")).smart_http());
    let path = std::env::var("PATH").expect("PATH");
    let global = root.join("gitconfig");
    let ca = server.ca_file();
    for (name, value) in [
        ("PATH", path.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", global.to_str().expect("UTF-8")),
        ("GIT_SSL_CAINFO", ca.to_str().expect("UTF-8")),
    ] {
        sandbox.var(name, value);
    }
    (format!("{}//{dir}", server.url("/acme/agents.git")), server)
}

/// Pulls the default branch `identity` of what [`serve_git_agent`] serves, and checks that its
/// row is spelled as the identity.
pub(crate) fn pull_default_branch(sandbox: &Sandbox, identity: &str) {
    block_on(pandra_ops::pull(
        &sandbox.context(),
        pandra_ops::PullRequest {
            reference: identity.to_owned(),
        },
    ))
    .expect("pull");
    let listed = block_on(pandra_ops::agent_ls(
        &sandbox.context(),
        pandra_ops::ListScope::Held,
    ))
    .expect("list");
    assert!(
        listed.agents.iter().any(|entry| entry.agent == identity)
            && listed
                .agents
                .iter()
                .flat_map(|entry| &entry.references)
                .any(|held| held.reference == identity),
        "{listed:?}"
    );
}

/// Serves and pulls the agent `reviewer` as [`serve_git_agent`] and [`pull_default_branch`] do.
pub(crate) fn pull_git_agent(
    sandbox: &mut Sandbox,
    tagged: &str,
    head: &str,
) -> (String, pandra_test_support::TlsServer) {
    let (identity, server) = serve_git_agent(sandbox, tagged, head);
    pull_default_branch(sandbox, &identity);
    (identity, server)
}
