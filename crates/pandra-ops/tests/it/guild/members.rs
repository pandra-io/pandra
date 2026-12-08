//! What `guild add` and `guild remove` write into the guild file and the lockfile, and that every
//! refusal, failed fetch, and cancel leaves both as they were.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::{CancelToken, NetworkMode};
use pandra_ops::{
    Context, ContextOptions, EventSink, Failpoint, GuildAddRequest, GuildEdited, GuildPullRequest,
    GuildRemoveRequest, MemberEdit, OpError, guild_add, guild_pull, guild_remove,
};
use pandra_protocol::{ErrorCode, Event, IssueCode, MemberOutcome};
use pandra_test_support::{
    CHILD_ENV, ChildTest, GitFixture, HttpRequest, TlsServer, UploadPack, one_step,
};

use crate::common::guild::{GuildFixture, context_builder_at, member, network, profile};

use super::outcomes;

mod limits;

async fn fixture() -> GuildFixture {
    let fixture = GuildFixture::new().await.with_servers();
    fixture.write_agent("notes", "Take notes.\n");
    fixture
}

async fn add(cx: &Context, name: &str, source: &str) -> Result<GuildEdited, OpError> {
    guild_add(
        cx,
        GuildAddRequest {
            name: name.to_owned(),
            source: source.to_owned(),
        },
    )
    .await
}

async fn remove(cx: &Context, name: &str) -> Result<GuildEdited, OpError> {
    guild_remove(
        cx,
        GuildRemoveRequest {
            name: name.to_owned(),
        },
    )
    .await
}

/// The text and inode of a file, or `None` when it is missing: `write_atomic` renames a new
/// file into place, so an unchanged inode shows the file was not written again.
fn state(path: &Path) -> Option<(String, u64)> {
    match fs::read_to_string(path) {
        Ok(text) => Some((text, fs::metadata(path).expect("metadata").ino())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("read {}: {error}", path.display()),
    }
}

/// The state of the guild file and the lockfile of `fixture`.
fn files(fixture: &GuildFixture) -> [Option<(String, u64)>; 2] {
    ["pandra-guild.toml", "pandra-guild.lock"].map(|name| state(&fixture.app().join(name)))
}

fn guild_text(fixture: &GuildFixture) -> String {
    fs::read_to_string(fixture.app().join("pandra-guild.toml")).expect("the guild file")
}

fn notes() -> String {
    member("notes", &[("path", "agents/notes")])
}

#[tokio::test]
async fn add_writes_an_oci_member_and_pins_it() {
    let fixture = fixture().await;
    // The quest table sits below the members, so the new member moves its line.
    let quest = fixture.write_quest("change", &one_step("draft", "notes"));
    fixture.write_guild_file(&format!("{}\n{quest}", notes()));
    let reference = format!("{}:1.2.0", fixture.reviewer_repository());

    let edited = add(&fixture.context(), "reviewer", &reference)
        .await
        .expect("added");

    assert_eq!(edited.edit, MemberEdit::Added);
    assert!(!edited.created);
    assert_eq!(
        guild_text(&fixture),
        format!(
            "{}\n[members.reviewer]\noci = \"{reference}\"\n\n{quest}",
            notes()
        )
    );
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!(
            "name = \"reviewer\"\noci = \"{reference}\"\ndigest = \"{}\"",
            fixture.reviewer.digest()
        )),
        "{lockfile}"
    );
    assert_eq!(
        outcomes(&edited.document),
        vec![
            ("notes", MemberOutcome::Local),
            ("reviewer", MemberOutcome::Pinned)
        ]
    );
    assert!(edited.document.members[1].summary.is_some());
    assert_eq!(fixture.approvals(), 0);
}

#[tokio::test]
async fn add_reads_a_git_reference_into_its_keys() {
    let fixture = fixture().await;
    fixture.write_guild_file(&notes());

    let edited = add(
        &fixture.context(),
        "docs-writer",
        &format!("{}//docs-writer@v0.3.0", fixture.git_url()),
    )
    .await
    .expect("added");

    assert_eq!(edited.edit, MemberEdit::Added);
    assert_eq!(
        guild_text(&fixture),
        format!(
            "{}\n[members.docs-writer]\ngit = \"{}\"\npath = \"docs-writer\"\ntag = \"v0.3.0\"\n",
            notes(),
            fixture.git_url()
        )
    );
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("revision = \"{}\"", fixture.head())),
        "{lockfile}"
    );
}

/// Commits a change of `docs-writer` to the branch `branch` of the servers' repository, and
/// returns the commit.
fn commit_to(repo: &GitFixture, branch: &str, text: &str) -> String {
    let listed = repo.git(&["branch", "--list", branch]);
    if listed.trim().is_empty() {
        repo.git(&["checkout", "-q", "-b", branch]);
    } else {
        repo.git(&["checkout", "-q", branch]);
    }
    repo.write("docs-writer/instructions.md", text.as_bytes());
    let commit = repo.commit_all(text);
    repo.git(&["checkout", "-q", "-"]);
    commit
}

#[tokio::test]
async fn add_reads_a_browser_url_into_its_keys() {
    let fixture = fixture().await;
    fixture.write_guild_file(&notes());
    let branch = commit_to(&fixture.servers().repo, "feature/x", "On the branch.\n");
    fs::write(
        fixture.root.path().join("gitconfig"),
        format!(
            "[url \"{}\"]\n\tinsteadOf = https://github.com/acme/agents\n",
            fixture.git_url()
        ),
    )
    .expect("the Git configuration");

    add(
        &fixture.context(),
        "docs-writer",
        "https://github.com/acme/agents/tree/feature/x/docs-writer",
    )
    .await
    .expect("added");

    assert_eq!(
        guild_text(&fixture),
        format!(
            "{}\n[members.docs-writer]\ngit = \"https://github.com/acme/agents\"\npath = \"docs-writer\"\nbranch = \"feature/x\"\n",
            notes()
        )
    );
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("revision = \"{branch}\"")),
        "{lockfile}"
    );
}

#[tokio::test]
async fn add_pins_the_commit_it_resolved() {
    let fixture = fixture().await;
    fixture.write_guild_file(&notes());
    let remote = fixture.root.path().join("remote");
    let old = commit_to(&fixture.servers().repo, "feature/x", "Old.\n");
    let repo = fixture.servers().repo.path().to_owned();
    let inner = UploadPack::new(&remote).smart_http();
    let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Without `Git-Protocol`, Git speaks protocol v0, whose `info/refs` answer lists the refs, so
    // the branch moves only after the remote has named its old commit.
    let server = TlsServer::start({
        let moved = Arc::clone(&moved);
        move |request: &HttpRequest| {
            let mut request = request.clone();
            request.headers.retain(|(name, _)| name != "git-protocol");
            let response = inner(&request);
            if request.path.contains("/info/refs")
                && !moved.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let repo = GitFixture::open(&repo);
                commit_to(&repo, "feature/x", "New.\n");
            }
            response
        }
    });
    let url = server.url("/acme/agents.git");
    let cx = fixture.context_with(
        ContextOptions::default(),
        &[("GIT_SSL_CAINFO", server.ca_file().to_str().expect("UTF-8"))],
    );

    add(&cx, "docs-writer", &format!("{url}//docs-writer@feature/x"))
        .await
        .expect("added");

    assert!(moved.load(std::sync::atomic::Ordering::SeqCst));
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("revision = \"{old}\"")),
        "{lockfile}"
    );
}

#[tokio::test]
async fn add_resolves_another_member_at_its_own_ref() {
    let fixture = fixture().await;
    let branch = commit_to(&fixture.servers().repo, "feature/x", "On the branch.\n");
    let git = fixture.git_url();
    fixture.write_guild_file(&member(
        "drafts",
        &[
            ("git", &git),
            ("path", "docs-writer"),
            ("branch", "feature/x"),
        ],
    ));

    add(
        &fixture.context(),
        "docs-writer",
        &format!("{git}//docs-writer@v0.3.0"),
    )
    .await
    .expect("added");

    let lockfile = fixture.lockfile().expect("the lockfile");
    for revision in [branch, fixture.head()] {
        assert!(
            lockfile.contains(&format!("revision = \"{revision}\"")),
            "{revision}: {lockfile}"
        );
    }
}

#[tokio::test]
async fn add_warns_how_to_take_a_shadowed_tag() {
    let fixture = fixture().await;
    fixture.write_guild_file(&notes());
    let repo = &fixture.servers().repo;
    let tag = fixture.head();
    repo.git(&["tag", "v1"]);
    let branch = commit_to(repo, "v1", "On the branch.\n");

    let edited = add(
        &fixture.context(),
        "docs-writer",
        &format!("{}//docs-writer@v1", fixture.git_url()),
    )
    .await
    .expect("added");

    let warning = &edited.document.warnings[0];
    assert_eq!(warning.code, IssueCode::RefAmbiguous);
    assert_eq!(
        warning.message,
        "v1 is both a branch and a tag; the branch was taken, and writing tag = \"v1\" in place of branch in [members.docs-writer] takes the tag"
    );
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("revision = \"{branch}\"")),
        "{lockfile}"
    );
    fixture.write_guild_file(&guild_text(&fixture).replace("branch = \"v1\"", "tag = \"v1\""));
    fixture.lock().await;
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("revision = \"{tag}\"")),
        "{lockfile}"
    );
}

#[tokio::test]
async fn add_replaces_a_member_s_source() {
    let fixture = fixture().await;
    fixture.write_guild_file(&format!(
        "# the reviewer\n[members.reviewer]\noci = \"{}:1.2.0\"\npreload-skills = [\"review\"] # first\n",
        fixture.reviewer_repository()
    ));
    fixture.lock().await;
    let newer = crate::remote::simple("Review harder.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &newer);

    let edited = add(
        &fixture.context(),
        "reviewer",
        &format!("{}:1.3.0", fixture.reviewer_repository()),
    )
    .await
    .expect("updated");

    assert_eq!(edited.edit, MemberEdit::Updated);
    assert_eq!(
        guild_text(&fixture),
        format!(
            "# the reviewer\n[members.reviewer]\noci = \"{}:1.3.0\"\npreload-skills = [\"review\"] # first\n",
            fixture.reviewer_repository()
        )
    );
    let lockfile = fixture.lockfile().expect("the lockfile");
    assert!(
        lockfile.contains(&format!("digest = \"{}\"", newer.digest())),
        "{lockfile}"
    );
}

#[tokio::test]
async fn add_of_the_member_s_own_source_writes_nothing() {
    let fixture = fixture().await;
    let reviewer = format!("{}:1.2.0", fixture.reviewer_repository());
    let git = fixture.git_url();
    let rows = [
        (
            "single quotes",
            format!("[members.reviewer]\noci = '{reviewer}'\n"),
            "reviewer",
            reviewer.clone(),
        ),
        (
            "tag before path",
            format!(
                "[members.docs-writer]\ngit = \"{git}\"\ntag = \"v0.3.0\"\npath = \"docs-writer\"\n"
            ),
            "docs-writer",
            format!("{git}//docs-writer@v0.3.0"),
        ),
        (
            "inline",
            format!("[members]\nreviewer = {{ oci = \"{reviewer}\" }}\n"),
            "reviewer",
            reviewer.clone(),
        ),
    ];
    for (label, text, name, source) in rows {
        fixture.write_guild_file(&text);
        fixture.lock().await;
        let before = files(&fixture);

        let edited = add(&fixture.context(), name, &source)
            .await
            .unwrap_or_else(|error| panic!("{label}: {error:?}"));

        assert_eq!(edited.edit, MemberEdit::Unchanged, "{label}");
        assert_eq!(files(&fixture), before, "{label}");
    }
}

#[tokio::test]
async fn add_replaces_a_member_whose_old_path_leads_out() {
    let fixture = fixture().await;
    let outside = fixture.root.path().join("outside");
    fs::create_dir_all(&outside).expect("a project outside");
    fs::write(outside.join("pandra.toml"), "name = \"notes\"\n").expect("pandra.toml");
    fs::remove_dir_all(fixture.app().join("agents/notes")).expect("remove the project");
    symlink(&outside, fixture.app().join("agents/notes")).expect("a link out");
    fixture.write_guild_file(&notes());

    let edited = add(
        &fixture.context(),
        "notes",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect("replaced");

    assert_eq!(edited.edit, MemberEdit::Updated);
}

#[tokio::test]
async fn add_writes_a_path_relative_to_the_guild() {
    let fixture = fixture().await;
    fs::write(fixture.app().join("pandra.toml"), "name = \"app\"\n").expect("pandra.toml");
    let rows = [
        ("from a subdirectory", "agents", "./notes", "agents/notes"),
        ("the guild's own directory", "", ".", "."),
    ];
    for (label, dir, source, written) in rows {
        fixture.write_guild_file("");
        let cx = fixture.context_in(&fixture.app().join(dir), ContextOptions::default(), &[]);

        let edited = add(&cx, "local", source)
            .await
            .unwrap_or_else(|error| panic!("{label}: {error:?}"));

        assert_eq!(
            guild_text(&fixture),
            format!("[members.local]\npath = \"{written}\"\n"),
            "{label}"
        );
        assert_eq!(
            outcomes(&edited.document),
            vec![("local", MemberOutcome::Local)],
            "{label}"
        );
    }
}

#[tokio::test]
async fn add_refuses_before_writing() {
    let fixture = fixture().await;
    let outside = fixture.root.path().join("outside");
    fs::create_dir_all(&outside).expect("a project outside");
    fs::write(outside.join("pandra.toml"), "name = \"outside\"\n").expect("pandra.toml");
    symlink(&outside, fixture.app().join("link")).expect("a link out");
    fs::create_dir_all(fixture.app().join("empty")).expect("a directory without pandra.toml");
    let rows: Vec<(&str, &str, String, ErrorCode)> = vec![
        (
            "an invalid name",
            "Notes",
            "./agents/notes".to_owned(),
            ErrorCode::UsageError,
        ),
        (
            "a download",
            "notes",
            "https://example.com/agent.txt".to_owned(),
            ErrorCode::UsageError,
        ),
        (
            "an OCI reference without a tag",
            "reviewer",
            fixture.reviewer_repository(),
            ErrorCode::ReferenceWithoutTag,
        ),
        (
            "a path outside",
            "outside",
            outside.to_str().expect("UTF-8").to_owned(),
            ErrorCode::PathInvalid,
        ),
        (
            "a link to a project outside",
            "outside",
            "./link".to_owned(),
            ErrorCode::PathInvalid,
        ),
        (
            "a path that does not exist",
            "missing",
            "./missing".to_owned(),
            ErrorCode::ProjectNotFound,
        ),
        (
            "a directory without pandra.toml",
            "empty",
            "./empty".to_owned(),
            ErrorCode::ProjectNotFound,
        ),
        (
            "a path through a file",
            "notes",
            "./agents/notes/pandra.toml/x".to_owned(),
            ErrorCode::IoError,
        ),
        (
            "a tag the registry lacks",
            "reviewer",
            format!("{}:9.9.9", fixture.reviewer_repository()),
            ErrorCode::RegistryNotFound,
        ),
    ];
    fixture.write_guild_file(&notes());
    for (label, name, source, code) in rows {
        let before = files(&fixture);

        let error = add(&fixture.context(), name, &source)
            .await
            .expect_err(label);

        assert_eq!(error.code(), code, "{label}: {error:?}");
        assert_eq!(files(&fixture), before, "{label}");
    }
    // A missing project gets no step: `pandra init` would make one in the current directory.
    let error = add(&fixture.context(), "empty", "./empty")
        .await
        .expect_err("no project");
    assert!(error.to_error_object().remediation.is_empty(), "{error:?}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn add_refuses_a_path_that_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let fixture = fixture().await;
    let dir = fixture.app().join(OsStr::from_bytes(b"agent-\xff"));
    fs::create_dir_all(&dir).expect("a directory");
    fs::write(dir.join("pandra.toml"), "name = \"a\"\n").expect("pandra.toml");
    fixture.write_guild_file(&notes());
    let before = files(&fixture);
    let cx = fixture.context_in(&dir, ContextOptions::default(), &[]);

    let error = add(&cx, "agent", ".").await.expect_err("not UTF-8");

    assert_eq!(error.code(), ErrorCode::PathInvalid);
    assert_eq!(files(&fixture), before);
}

#[tokio::test]
async fn add_keeps_what_it_fetched_when_another_member_fails() {
    let fixture = fixture().await;
    let gone = crate::remote::simple("Gone.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/gone", Some("1.0.0"), &gone);
    let gone_member = member(
        "gone",
        &[(
            "oci",
            &format!("{}/acme/gone:1.0.0", fixture.registry.host()),
        )],
    );
    fixture.write_guild_file(&gone_member);
    fixture.lock().await;
    // The reviewer comes first, so it is fetched before `gone`, whose entry goes stale and whose
    // new tag is not in the registry.
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.reviewer_member("9.9.9"),
        gone_member.replace(":1.0.0", ":2.0.0")
    ));
    let before = files(&fixture);

    let error = add(
        &fixture.context(),
        "reviewer",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect_err("the stale member fails");

    assert_eq!(error.code(), ErrorCode::RegistryNotFound);
    assert_eq!(files(&fixture), before);
    assert!(fixture.stored(&fixture.reviewer));
}

/// Cancels its context at the first warning, which a member's build emits once its fetch has
/// returned, so only the check before the writes sees it.
#[derive(Debug)]
struct CancelOnWarning(CancelToken);

impl EventSink for CancelOnWarning {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Warning(_)) {
            self.0.cancel();
        }
    }
}

#[tokio::test]
async fn add_stops_before_writing_when_cancelled() {
    let fixture = fixture().await;
    fixture.write_guild_file(&notes());
    // A license file that is a link is left out of the package with a warning.
    let repo = &fixture.servers().repo;
    symlink("instructions.md", repo.path().join("docs-writer/LICENSE")).expect("a link");
    repo.commit_all("v0.4.0");
    repo.git(&["tag", "v0.4.0"]);
    let before = files(&fixture);
    let cancel = CancelToken::new();
    let cx = fixture
        .context()
        .with_cancel(cancel.clone())
        .with_events(Arc::new(CancelOnWarning(cancel)));

    let error = add(
        &cx,
        "docs-writer",
        &format!("{}//docs-writer@v0.4.0", fixture.git_url()),
    )
    .await
    .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(files(&fixture), before);
}

#[tokio::test]
async fn add_offline_fails_only_for_a_fetch() {
    let fixture = fixture().await;
    fixture.write_guild_file("");
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let before = files(&fixture);

    let error = add(
        &offline,
        "reviewer",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect_err("a fetch needs the network");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(files(&fixture), before);

    add(&offline, "notes", "./agents/notes")
        .await
        .expect("a path member needs no network");
    assert_eq!(guild_text(&fixture), notes());
}

#[tokio::test]
async fn remove_takes_out_the_member_and_its_pin() {
    let fixture = fixture().await;
    // A quest that names only another member keeps nothing from being removed.
    let quest = fixture.write_quest("change", &one_step("draft", "notes"));
    fixture.write_guild_file(&format!(
        "{}\n{}\n{quest}",
        fixture.reviewer_member("1.2.0"),
        notes()
    ));
    fixture.approved().await;

    let edited = remove(&fixture.context(), "reviewer")
        .await
        .expect("removed");

    assert_eq!(edited.edit, MemberEdit::Removed);
    assert_eq!(guild_text(&fixture), format!("{}\n{quest}", notes()));
    assert_eq!(fixture.lockfile().as_deref(), Some("version = 1\n"));
    assert_eq!(
        outcomes(&edited.document),
        vec![
            ("notes", MemberOutcome::Local),
            ("reviewer", MemberOutcome::Removed)
        ]
    );
    // Only the pin held the package; the approval stays.
    assert!(!fixture.stored(&fixture.reviewer));
    assert_eq!(fixture.approvals(), 1);
}

/// A member whose `git` is a page a browser shows, which the guild file refuses.
fn page_member(name: &str) -> String {
    format!(
        "# the {name}\n[members.{name}]\ngit = \"https://github.com/acme/agents/tree/main/{name}\"\npreload-skills = [\"review\"] # kept\n"
    )
}

#[tokio::test]
async fn add_repairs_a_member_whose_own_keys_are_invalid() {
    let fixture = fixture().await;
    fixture.write_guild_file(&format!("{}\n{}", page_member("reviewer"), notes()));

    let edited = add(
        &fixture.context(),
        "reviewer",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect("repaired");

    assert_eq!(edited.edit, MemberEdit::Updated);
    assert_eq!(
        guild_text(&fixture),
        format!(
            "# the reviewer\n[members.reviewer]\noci = \"{}:1.2.0\"\npreload-skills = [\"review\"] # kept\n\n{}",
            fixture.reviewer_repository(),
            notes()
        )
    );
    assert_eq!(
        outcomes(&edited.document),
        vec![
            ("reviewer", MemberOutcome::Pinned),
            ("notes", MemberOutcome::Local)
        ]
    );
}

#[tokio::test]
async fn remove_takes_out_a_member_whose_own_keys_are_invalid() {
    let fixture = fixture().await;
    fixture.write_guild_file(&format!("{}\n{}", notes(), page_member("editor")));

    let edited = remove(&fixture.context(), "editor").await.expect("removed");

    assert_eq!(edited.edit, MemberEdit::Removed);
    // The comment above the table stays, as `pandra remove` keeps it.
    assert_eq!(guild_text(&fixture), format!("{}\n# the editor\n", notes()));
}

#[tokio::test]
async fn an_edit_refuses_a_guild_file_it_cannot_repair_before_reading_source() {
    let fixture = fixture().await;
    // Offline, reaching SOURCE's Git resolution gives `offline_unavailable` instead.
    let offline = fixture.context_with(network(NetworkMode::Offline), &[]);
    let rows = [
        (
            "another member's problem",
            format!("{}\n{}", page_member("editor"), page_member("other")),
        ),
        (
            "a member that is not a table",
            "[members]\neditor = \"x\"\n".to_owned(),
        ),
    ];
    for (label, text) in rows {
        fixture.write_guild_file(&text);
        let before = files(&fixture);

        let error = add(
            &offline,
            "editor",
            "https://github.com/acme/agents/tree/main/editor",
        )
        .await
        .expect_err(label);

        assert_eq!(error.code(), ErrorCode::GuildInvalid, "{label}: {error:?}");
        assert_eq!(files(&fixture), before, "{label}");
    }
}

#[tokio::test]
async fn add_refuses_a_key_it_keeps_that_is_still_invalid() {
    let fixture = fixture().await;
    fixture.write_guild_file(
        "[members.reviewer]\ngit = \"https://github.com/acme/agents/tree/main/reviewer\"\npreload-skills = [1]\n",
    );
    let before = files(&fixture);

    let error = add(
        &fixture.context(),
        "reviewer",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect_err("preload-skills stays invalid");

    assert_eq!(error.code(), ErrorCode::GuildInvalid, "{error:?}");
    assert_eq!(files(&fixture), before);
}

#[tokio::test]
async fn remove_refuses_a_member_in_use() {
    let fixture = fixture().await;
    // A step and a check of one quest name the member; `write_quest` writes the text as given.
    let quest = fixture.write_quest(
        "change",
        "[[steps]]\nname = \"draft\"\nmember = \"notes\"\n\n[[steps.checks]]\nname = \"review\"\nmember = \"notes\"\n",
    );
    fixture.write_guild_file(&format!(
        "{}\n{quest}\n{}",
        notes(),
        profile("deep", "notes", &[("effort", "high")])
    ));
    let before = files(&fixture);

    let error = remove(&fixture.context(), "notes")
        .await
        .expect_err("in use");

    assert_eq!(error.code(), ErrorCode::MemberInUse);
    assert_eq!(
        error.to_string(),
        "notes cannot be removed while these name it: profile deep, step draft of quest change at line 1, check review of quest change at line 5; change or remove them first"
    );
    assert_eq!(files(&fixture), before);
}

#[tokio::test]
async fn remove_refuses_missing_guild_missing_member_and_in_use_invalid_member() {
    let missing = (
        "missing member",
        Some(notes()),
        None,
        "ghost",
        ErrorCode::MemberNotFound,
    );
    let no_guild = (
        "no guild file",
        None,
        None,
        "notes",
        ErrorCode::GuildNotFound,
    );
    let in_use = (
        "invalid member a quest names",
        Some(page_member("editor")),
        Some(("change", one_step("draft", "editor"))),
        "editor",
        ErrorCode::MemberInUse,
    );
    for (row, guild, quest, member, code) in [missing, no_guild, in_use] {
        let fixture = fixture().await;
        if let Some(mut text) = guild {
            if let Some((qname, qtoml)) = quest {
                let entry = fixture.write_quest(qname, &qtoml);
                text = format!("{text}\n{entry}");
            }
            fixture.write_guild_file(&text);
        }
        let before = files(&fixture);

        let error = remove(&fixture.context(), member).await.expect_err(row);

        assert_eq!(error.code(), code, "{row}: {error:?}");
        assert_eq!(files(&fixture), before, "{row}");
    }
}

#[tokio::test]
async fn add_without_a_guild_file_creates_it() {
    let fixture = fixture().await;
    let sub = fixture.app().join("sub/dir");
    fs::create_dir_all(sub.join("agent")).expect("a project");
    fs::write(sub.join("agent/pandra.toml"), "name = \"agent\"\n").expect("pandra.toml");
    let schema = "#:schema https://pandra.io/schemas/guild/v0.schema.json\n\n";

    // In a repository, at its root.
    let cx = fixture.context_in(&sub, ContextOptions::default(), &[]);
    let edited = add(&cx, "agent", "./agent").await.expect("created");
    assert!(edited.created);
    assert_eq!(
        guild_text(&fixture),
        format!("{schema}[members.agent]\npath = \"sub/dir/agent\"\n")
    );
    assert!(!sub.join("pandra-guild.toml").exists());

    // A refusal creates nothing anywhere.
    for file in ["pandra-guild.toml", "pandra-guild.lock"] {
        fs::remove_file(fixture.app().join(file)).expect("remove it");
    }
    let error = add(
        &cx,
        "agent",
        &format!("{}:9.9.9", fixture.reviewer_repository()),
    )
    .await
    .expect_err("the fetch fails");
    assert_eq!(error.code(), ErrorCode::RegistryNotFound);
    for dir in [fixture.app(), sub.clone()] {
        assert!(!dir.join("pandra-guild.toml").exists(), "{dir:?}");
        assert!(!dir.join("pandra-guild.lock").exists(), "{dir:?}");
    }

    // A remote member gets the lockfile too.
    let edited = add(
        &fixture.context(),
        "reviewer",
        &format!("{}:1.2.0", fixture.reviewer_repository()),
    )
    .await
    .expect("created");
    assert!(edited.created);
    assert!(fixture.lockfile().is_some());

    // Outside a repository, in the current directory.
    let outside = fixture.root.path().join("plain/below");
    fs::create_dir_all(outside.join("agent")).expect("a project");
    fs::write(outside.join("agent/pandra.toml"), "name = \"agent\"\n").expect("pandra.toml");
    let cx = fixture.context_in(&outside, ContextOptions::default(), &[]);
    add(&cx, "agent", "./agent").await.expect("created");
    assert_eq!(
        fs::read_to_string(outside.join("pandra-guild.toml")).expect("the guild file"),
        format!("{schema}[members.agent]\npath = \"agent\"\n")
    );
}

/// The fixture's root, which the interrupted add's child builds its context on.
const ROOT: &str = "PANDRA_TEST_GUILD_ROOT";

/// The OCI reference the interrupted add's child adds.
const REFERENCE: &str = "PANDRA_TEST_GUILD_REFERENCE";

#[tokio::test]
async fn an_interrupted_add_leaves_a_lockfile_guild_lock_repairs() {
    // Each row: a label, whether a lockfile is there first, and the code that reports the
    // lockfile the interruption left.
    let rows = [
        ("a lockfile there", true, ErrorCode::LockfileStale),
        ("the first remote member", false, ErrorCode::LockfileMissing),
    ];
    for (label, locked, code) in rows {
        let fixture = fixture().await;
        let other = crate::remote::simple("Other.\n").await;
        if locked {
            fixture.write_guild_file(&fixture.publish("other", &other));
            fixture.lock().await;
        }
        let reference = format!("{}:1.2.0", fixture.reviewer_repository());

        let mut child = ChildTest::spawn(
            "guild::members::interrupted_add_role",
            "interrupted-add",
            &[
                (ROOT, fixture.root.path().as_os_str()),
                (REFERENCE, OsStr::new(&reference)),
            ],
        );
        assert!(!child.wait().success(), "{label}: the child died");

        assert!(
            guild_text(&fixture).contains(&format!("[members.reviewer]\noci = \"{reference}\"")),
            "{label}"
        );
        match fixture.lockfile() {
            Some(lockfile) => assert!(!lockfile.contains("reviewer"), "{label}: {lockfile}"),
            None => assert!(!locked, "{label}: the lockfile is gone"),
        }
        let error = guild_pull(&fixture.context(), GuildPullRequest { names: Vec::new() })
            .await
            .expect_err(label);
        assert_eq!(error.code(), code, "{label}");
        let document = fixture.lock().await;
        assert!(
            document
                .members
                .iter()
                .any(|member| member.name == "reviewer" && member.outcome == MemberOutcome::Pinned),
            "{label}: {document:?}"
        );
    }
}

/// The child half of the interrupted add: adds the reviewer named in the environment, in the
/// fixture named there, and dies after the guild file is written.
#[tokio::test]
#[ignore = "runs only as a child of the test of an interrupted add"]
async fn interrupted_add_role() {
    if std::env::var(CHILD_ENV).as_deref() != Ok("interrupted-add") {
        return;
    }
    let root = PathBuf::from(std::env::var_os(ROOT).expect("the parent names the root"));
    let reference = std::env::var(REFERENCE).expect("the parent names the reference");
    let cx = context_builder_at(&root, &root.join("app"), "home")
        .options(ContextOptions {
            failpoints: HashSet::from([Failpoint::AfterGuildFileWritten]),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context");
    let outcome = add(&cx, "reviewer", &reference).await;
    panic!("the process should have died after the guild file was written: {outcome:?}");
}

/// A record that cannot be read refuses `guild remove` before it changes the guild file or the
/// lockfile, since dropping the member's pin reads the records.
#[tokio::test]
async fn an_unreadable_record_refuses_a_removal_before_the_files() {
    let fixture = fixture().await;
    fixture.write_guild_file(&format!(
        "{}\n{}",
        fixture.reviewer_member("1.2.0"),
        notes()
    ));
    fixture.lock().await;
    let before = (guild_text(&fixture), fixture.lockfile());
    crate::common::damage_reference_records(&fixture.context());

    let error = remove(&fixture.context(), "reviewer")
        .await
        .expect_err("a record cannot be read");

    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    assert_eq!((guild_text(&fixture), fixture.lockfile()), before);
}
