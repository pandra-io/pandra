//! The `pandra guild` operations against a fake OCI registry and a local smart-HTTP Git server:
//! what `lock` pins, keeps, and removes, what `pull`, `trust`, and `sync` do to every member,
//! what `list` reports, and how a member is resolved for a run.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::{
    Context, ContextOptions, GuildOptions, GuildPullRequest, GuildSyncRequest, GuildTrustRequest,
    LockfileMode, OpError, guild_pull, guild_sync, guild_trust,
};
use pandra_package::{Digest, OciArtifact};
use pandra_protocol::{GuildDocument, HarnessKind, MemberOutcome};
use pandra_state::Store;
use pandra_test_support::TempDir;

use crate::common::Recorder;
use crate::common::guild::{GuildFixture, network};
use crate::remote::{artifact_of, project};
use crate::scripted_prompter::ScriptedPrompter;

mod list;
mod lock;
mod members;
mod ps;
mod pull;
mod quest_file;
mod run;
mod sync;
mod trust;

/// A guild whose members are a package in a fake registry (`reviewer`), a project in a Git
/// repository a local server serves (`docs-writer`), and a project inside the guild's repository
/// (`release-notes`), with a home of its own.
async fn guild_fixture() -> GuildFixture {
    let fixture = GuildFixture::new().await.with_servers();
    fixture.write_agent("release-notes", "Draft the notes.\n");
    fixture.write_guild_file(&fixture.members("1.2.0"));
    fixture
}

/// Whether the store of `cx` holds the package `digest`.
fn stored_in(cx: &Context, digest: &Digest) -> bool {
    Store::read_only(cx.dirs())
        .package(digest)
        .expect("read the store")
        .is_some()
}

/// How many approvals the data directory of `cx` holds.
fn approvals_in(cx: &Context) -> usize {
    fs::read_dir(cx.dirs().data_dir().join("approvals")).map_or(0, Iterator::count)
}

/// Each member's name and outcome, in the document's order.
fn outcomes(document: &GuildDocument) -> Vec<(&str, MemberOutcome)> {
    document
        .members
        .iter()
        .map(|member| (member.name.as_str(), member.outcome))
        .collect()
}

/// A package with a data file of `large` bytes.
async fn big_package(description: &str, large: usize) -> OciArtifact {
    let dir = TempDir::new();
    let project = project(dir.path(), Some("1.0.0"), "Bash(ls)", description, "");
    let data = project.join("skills/review/data");
    fs::create_dir_all(&data).expect("a directory");
    fs::write(data.join("large.txt"), vec![b'x'; large]).expect("a file");
    artifact_of(&project).await
}

/// A store of its own: a teammate who clones the repository.
fn teammate(fixture: &GuildFixture, mode: NetworkMode) -> Context {
    fixture.context_as("teammate", &fixture.app(), network(mode), &[])
}

async fn pull_in(cx: &Context, names: &[&str]) -> Result<GuildDocument, OpError> {
    guild_pull(
        cx,
        GuildPullRequest {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        },
    )
    .await
}

/// Two pinned members, each with a data file of `large` bytes.
async fn big_members(fixture: &GuildFixture, large: usize) -> [OciArtifact; 2] {
    let big = [
        big_package("Big A.\n", large).await,
        big_package("Big B.\n", large).await,
    ];
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.publish("big-a", &big[0]),
        fixture.publish("big-b", &big[1])
    ));
    fixture.lock_by_hand(&[("big-a", &big[0]), ("big-b", &big[1])]);
    big
}

/// The guild locked and pulled into the teammate's store, with a context of `options` there that
/// records its events and asks `prompter`.
async fn pulled(
    fixture: &GuildFixture,
    options: ContextOptions,
    prompter: &Arc<ScriptedPrompter>,
) -> (Context, Arc<Recorder>) {
    fixture.lock().await;
    pull_in(&teammate(fixture, NetworkMode::Online), &[])
        .await
        .expect("pulled");
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context_as("teammate", &fixture.app(), options, &[])
        .with_events(Arc::<Recorder>::clone(&events))
        .with_prompter(Arc::<ScriptedPrompter>::clone(prompter));
    (cx, events)
}

async fn trust_in(cx: &Context, names: &[&str]) -> Result<GuildDocument, OpError> {
    guild_trust(
        cx,
        GuildTrustRequest {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        },
    )
    .await
}

/// The entry names of `dir`, sorted; none when it does not exist.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("a directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    });
    names.sort();
    names
}

async fn sync_in(cx: &Context, harness: Option<HarnessKind>) -> Result<GuildDocument, OpError> {
    Box::pin(guild_sync(
        cx,
        GuildSyncRequest {
            names: Vec::new(),
            harness,
            lockfile: LockfileMode::Frozen,
            no_install_project: false,
            guild: GuildOptions::default(),
            backend: None,
        },
    ))
    .await
}

/// The guild locked, pulled, and approved in the fixture's own store.
async fn approved(fixture: &GuildFixture) {
    fixture.lock().await;
    pull_in(&fixture.context(), &[]).await.expect("pulled");
    trust_in(&fixture.yes(), &[]).await.expect("approved");
}
