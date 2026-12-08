//! `pandra add` and `pandra remove` against a Git server and an HTTPS server on this machine.

use crate::common;

mod refs;

use std::fs;
use std::time::Duration;

use common::{Fixture, SKILL_V1};
use pandra_fs::{LockDir, NetworkMode};
use pandra_ops::{AddRequest, AddSource, OpError, RemoveComponentsRequest, add, remove};
use pandra_package::{Digest, FileMode, PackagePath, Tree};
use pandra_project::{ComponentSelector, GitRef};
use pandra_protocol::{AddDocument, ComponentKind, ErrorCode, IssueCode};

mod budget;
mod listed;

const OTHER_SKILL: &str = "---\nname: review\ndescription: Review code.\n---\n";

fn input(text: &str) -> AddSource {
    AddSource::Input {
        text: text.to_owned(),
        path: None,
        git_ref: None,
    }
}

async fn add_in(
    fixture: &Fixture,
    network: NetworkMode,
    source: AddSource,
    kind: ComponentKind,
    skills: &[&str],
) -> Result<AddDocument, OpError> {
    add(
        &fixture.context(network),
        AddRequest {
            source,
            kind,
            skills: skills.iter().map(|skill| (*skill).to_owned()).collect(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
}

async fn add_skill(fixture: &Fixture, text: &str) -> Result<AddDocument, OpError> {
    add_in(
        fixture,
        NetworkMode::Online,
        input(text),
        ComponentKind::Skill,
        &[],
    )
    .await
}

fn definition(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("read pandra.toml")
}

fn code<T>(result: Result<T, OpError>) -> ErrorCode {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error.code(),
    }
}

/// The reference form of the fixture's `tdd` skill at `git_ref`.
fn tdd(fixture: &Fixture, git_ref: &str) -> String {
    format!("{}//skills/tdd@{git_ref}", fixture.git_url())
}

#[tokio::test]
async fn add_writes_the_explicit_table_and_pins_it() {
    let fixture = Fixture::new();
    fixture.define("");

    let document = add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");

    assert_eq!(
        definition(&fixture),
        format!(
            "name = \"agent\"\n\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            fixture.git_url()
        )
    );
    let lockfile = fixture.lockfile();
    assert!(
        lockfile.contains("name = \"tdd\"")
            && lockfile.contains("revision = ")
            && lockfile.contains("digest = "),
        "{lockfile}"
    );
    assert_eq!(document.added.len(), 1);
    assert_eq!(document.added[0].name.as_deref(), Some("tdd"));
    assert_eq!(document.skills[0].allowed_tools.len(), 2);
}

#[tokio::test]
async fn re_adding_follows_decision_21() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");

    let before = definition(&fixture);
    let again = add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("unchanged");
    assert_eq!(again.unchanged.len(), 1);
    assert_eq!(definition(&fixture), before, "the file's bytes stay");

    let respelled = tdd(&fixture, "v1").replacen("localhost", "LOCALHOST", 1);
    let same = add_skill(&fixture, &respelled).await.expect("respelled");
    assert_eq!(
        same.unchanged.len(),
        1,
        "a respelled source is the same entry"
    );
    assert_eq!(definition(&fixture), before);

    let updated = add_skill(&fixture, &tdd(&fixture, "main"))
        .await
        .expect("updated");
    assert_eq!(updated.updated.len(), 1);
    assert_eq!(updated.updated[0].old_ref.as_deref(), Some("refs/tags/v1"));
    assert_eq!(
        updated.updated[0].new_ref.as_deref(),
        Some("refs/heads/main")
    );
    assert!(updated.updated[0].new_revision.is_some());
    assert!(definition(&fixture).contains("branch = \"main\"\n"));
}

#[tokio::test]
async fn same_name_from_another_source_fails() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/mine")).expect("directory");
    fs::write(fixture.project().join("skills/mine/SKILL.md"), SKILL_V1).expect("write");
    fixture.define("\n[skills.tdd]\npath = \"skills/mine\"\n");
    let before = definition(&fixture);

    let error = add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect_err("a second skill named tdd");
    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillDuplicate);
    let details = object.issues[0].details.as_ref().expect("details");
    assert_eq!(details["name"], "tdd");
    assert_eq!(details["table"], "[skills.tdd]");
    assert_eq!(definition(&fixture), before);
    assert!(!fixture.project().join("pandra.lock").exists());
    assert_eq!(
        fixture.kept_sources(),
        0,
        "the refused skill's content was not kept"
    );
}

#[tokio::test]
async fn a_wrong_local_key_refuses_add_before_storing() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/review")).expect("directory");
    fs::write(
        fixture.project().join("skills/review/SKILL.md"),
        OTHER_SKILL,
    )
    .expect("write");
    fixture.define("\n[skills.reviewer]\npath = \"skills/review\"\n");
    let before = definition(&fixture);

    let error = add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect_err("the local table's key is not its skill's name");
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    assert_eq!(
        object.issues[0].details.as_ref().expect("details")["key"],
        "reviewer"
    );
    assert_eq!(fixture.kept_sources(), 0);
    assert_eq!(definition(&fixture), before);
    assert!(!fixture.project().join("pandra.lock").exists());
}

#[tokio::test]
async fn prompt_follows_decision_22() {
    let fixture = Fixture::new();
    fixture.serve("prompt.md", b"Start.\n");
    fixture.define("");
    let prompt = || {
        add_in(
            &fixture,
            NetworkMode::Online,
            input(&fixture.file_url("prompt.md")),
            ComponentKind::Prompt,
            &[],
        )
    };
    prompt().await.expect("added");

    let error = prompt().await.expect_err("a second prompt");
    assert_eq!(error.code(), ErrorCode::PromptExists);
    assert_eq!(
        error.to_error_object().remediation[0]
            .command
            .as_deref()
            .unwrap_or_default(),
        "pandra remove --prompt"
    );
}

#[tokio::test]
async fn several_skills_need_a_choice() {
    let fixture = Fixture::new();
    fixture
        .repo
        .write("skills/review/SKILL.md", OTHER_SKILL.as_bytes());
    fixture.repo.commit_all("review");
    fixture.define("");
    let repository = || AddSource::Git {
        url: fixture.git_url(),
        path: None,
        git_ref: Some(GitRef::Branch("main".to_owned())),
    };

    let error = add_in(
        &fixture,
        NetworkMode::Online,
        repository(),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect_err("ambiguous");
    assert_eq!(error.code(), ErrorCode::SkillAmbiguous);
    let message = error.to_error_object().message;
    assert!(
        message.contains("tdd (skills/tdd)") && message.contains("review (skills/review)"),
        "{message}"
    );

    let every = add_in(
        &fixture,
        NetworkMode::Online,
        repository(),
        ComponentKind::Skill,
        &["*"],
    )
    .await
    .expect("every skill");
    assert_eq!(every.added.len(), 2);
    let written = definition(&fixture);
    for name in ["review", "tdd"] {
        assert!(
            written.contains(&format!(
                "[skills.{name}]\ngit = \"{}\"\npath = \"skills/{name}\"\nbranch = \"main\"\n",
                fixture.git_url()
            )),
            "{written}"
        );
    }
}

#[tokio::test]
async fn another_sha256_is_refused_before_storing() {
    let fixture = Fixture::new();
    let archive = fixture.root.path().join("skills.zip");
    fixture.repo.git(&[
        "archive",
        "--format=zip",
        "-o",
        archive.to_str().expect("UTF-8 path"),
        "HEAD",
    ]);
    fixture.serve("skills.zip", &fs::read(&archive).expect("read the archive"));
    fixture.define("");
    let url = fixture.file_url("skills.zip");
    let source = |sha256: Option<String>| AddSource::Url {
        url: url.clone(),
        path: Some("skills/tdd".to_owned()),
        sha256,
    };
    add_in(
        &fixture,
        NetworkMode::Online,
        source(None),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");
    // The server now has other content, which the second call names by its checksum.
    fixture.repo.write("skills/tdd/notes.md", b"Changed.\n");
    fixture.repo.commit_all("changed");
    fs::remove_file(&archive).expect("remove the old archive");
    fixture.repo.git(&[
        "archive",
        "--format=zip",
        "-o",
        archive.to_str().expect("UTF-8 path"),
        "HEAD",
    ]);
    let bytes = fs::read(&archive).expect("read the archive");
    fixture.serve("skills.zip", &bytes);
    let before = definition(&fixture);
    let kept = fixture.kept_sources();

    let error = add_in(
        &fixture,
        NetworkMode::Online,
        source(Some(Digest::sha256(&bytes).hex())),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect_err("the table has no sha256");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert!(
        error.to_error_object().message.contains("another sha256"),
        "{}",
        error.to_error_object().message
    );
    assert_eq!(definition(&fixture), before);
    // The verified download is kept by its checksum, as every declared download is; the
    // skill's tree from it is not.
    // The verified download may stay in the store; the skill's tree must not.
    assert!(fixture.kept_sources() <= kept + 1, "the skill was not kept");
}

#[tokio::test]
async fn add_takes_a_member_path_with_a_shorthand() {
    let fixture = Fixture::new();
    let archive = fixture.root.path().join("skills.zip");
    fixture.repo.git(&[
        "archive",
        "--format=zip",
        "--prefix=top/",
        "-o",
        archive.to_str().expect("UTF-8 path"),
        "HEAD",
    ]);
    fixture.serve("skills.zip", &fs::read(&archive).expect("read the archive"));
    fixture.define("");
    let url = fixture.file_url("skills.zip");

    add_in(
        &fixture,
        NetworkMode::Online,
        AddSource::Input {
            text: url.clone(),
            path: Some("top/skills/tdd".to_owned()),
            git_ref: None,
        },
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");

    assert!(
        definition(&fixture).contains(&format!("url = \"{url}\"\npath = \"top/skills/tdd\"\n")),
        "{}",
        definition(&fixture)
    );
    let downloads = fixture
        .server
        .requests()
        .iter()
        .filter(|request| request.path == "/files/skills.zip")
        .count();
    assert_eq!(downloads, 1);
}

#[tokio::test]
async fn add_resolves_the_ref_once() {
    let fixture = Fixture::new();
    fixture.define("");

    add_skill(&fixture, &tdd(&fixture, "main"))
        .await
        .expect("added");

    // Each `git` command over HTTPS starts with one request for the refs, in every protocol
    // version: here the listing and the fetch.
    let commands = fixture
        .server
        .requests()
        .iter()
        .filter(|request| {
            request.method == "GET" && request.path.contains("/info/refs?service=git-upload-pack")
        })
        .count();
    assert_eq!(commands, 2);
    let head = fixture.repo.git(&["rev-parse", "HEAD"]);
    assert!(
        fixture
            .lockfile()
            .contains(&format!("revision = \"{}\"", head.trim()))
    );
}

/// Without a terminal nothing can be picked, so the error says how a component is named.
#[tokio::test]
async fn remove_without_a_selector_is_a_usage_error() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    let before = definition(&fixture);

    let error = remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest { selector: None },
    )
    .await
    .expect_err("nothing is selected")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::UsageError);
    assert!(error.message.contains("tdd"), "{}", error.message);
    let commands: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(commands, ["pandra remove NAME"], "only the kinds there are");
    assert_eq!(definition(&fixture), before);
}

#[tokio::test]
async fn remove_works_offline_when_nothing_else_resolves() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    let requests = fixture.server.requests().len();

    remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Skill("tdd".to_owned())),
        },
    )
    .await
    .expect("removed");

    assert_eq!(definition(&fixture), "name = \"agent\"\n");
    assert_eq!(fixture.lockfile(), "version = 1\n");
    assert_eq!(fixture.server.requests().len(), requests, "no request");
}

#[tokio::test]
async fn remove_keeps_source_files() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/review")).expect("directory");
    fs::write(
        fixture.project().join("skills/review/SKILL.md"),
        OTHER_SKILL,
    )
    .expect("write");
    fixture.define("\n[skills.review]\npath = \"skills/review\"\n");

    remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Skill("review".to_owned())),
        },
    )
    .await
    .expect("removed");

    assert_eq!(definition(&fixture), "name = \"agent\"\n");
    assert!(fixture.project().join("skills/review/SKILL.md").is_file());
}

#[tokio::test]
async fn adds_instructions_and_prompts() {
    let fixture = Fixture::new();
    fixture.serve("base.md", b"Base.\n");
    fs::write(fixture.project().join("local.md"), "Local.\n").expect("write");
    fs::create_dir(fixture.project().join("dir")).expect("directory");
    let url = fixture.file_url("base.md");
    let rows = [
        (
            "local instructions",
            "local.md",
            ComponentKind::Instructions,
            "[[instructions]]\npath = \"local.md\"\n",
            false,
        ),
        (
            "remote instructions",
            url.as_str(),
            ComponentKind::Instructions,
            &*format!("[[instructions]]\nurl = \"{url}\"\n"),
            true,
        ),
        (
            "local prompt",
            "local.md",
            ComponentKind::Prompt,
            "[prompt]\npath = \"local.md\"\n",
            false,
        ),
        (
            "remote prompt",
            url.as_str(),
            ComponentKind::Prompt,
            &*format!("[prompt]\nurl = \"{url}\"\n"),
            true,
        ),
    ]
    .map(|(row, text, kind, table, pinned)| (row, text.to_owned(), kind, table.to_owned(), pinned));
    for (row, text, kind, table, pinned) in rows {
        fixture.define("");
        let _ = fs::remove_file(fixture.project().join("pandra.lock"));
        add_in(&fixture, NetworkMode::Online, input(&text), kind, &[])
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));
        assert_eq!(
            definition(&fixture),
            format!("name = \"agent\"\n\n{table}"),
            "{row}"
        );
        assert_eq!(
            fixture.project().join("pandra.lock").exists(),
            pinned,
            "{row}: a lockfile only for a remote file"
        );
    }

    fixture.define("");
    assert_eq!(
        code(
            add_in(
                &fixture,
                NetworkMode::Online,
                input("./dir"),
                ComponentKind::Instructions,
                &[]
            )
            .await
        ),
        ErrorCode::SourceInvalid
    );
}

#[tokio::test]
async fn a_source_without_a_skill_is_named_alone() {
    // A directory with no `SKILL.md` has no candidate to list; one whose `SKILL.md` is not valid
    // lists it with the reason.
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("empty")).expect("directory");
    fs::write(fixture.project().join("empty/README.md"), "notes\n").expect("write");
    fs::create_dir_all(fixture.project().join("bad/x")).expect("directory");
    fs::write(
        fixture.project().join("bad/x/SKILL.md"),
        "---\ndescription: No name.\n---\n",
    )
    .expect("write");
    fixture.define("");
    for (source, expected) in [
        ("./empty", "empty holds no skill".to_owned()),
        (
            "./bad",
            format!(
                "bad holds no skill; found: x (not a valid skill: {}: SKILL.md front matter has \
                 no name)",
                fs::canonicalize(fixture.project())
                    .expect("canonical")
                    .join("bad/x")
                    .display()
            ),
        ),
    ] {
        let error = add_skill(&fixture, source).await.expect_err(source);
        assert_eq!(error.code(), ErrorCode::SkillNotFound, "{source}");
        assert_eq!(error.to_error_object().message, expected, "{source}");
    }
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}

#[tokio::test]
async fn edits_wait_for_the_project_lock() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/review")).expect("directory");
    fs::write(
        fixture.project().join("skills/review/SKILL.md"),
        OTHER_SKILL,
    )
    .expect("write");
    fixture.define("");
    let canonical = fs::canonicalize(fixture.project()).expect("canonical");
    let key = Digest::sha256(canonical.as_os_str().as_encoded_bytes()).hex();
    let mut locks =
        LockDir::open(&fixture.dirs().data_dir().join("locks")).expect("the lock directory");
    let held = locks
        .named(&format!("project-{key}"), || {})
        .await
        .expect("the project lock");

    // A local skill needs no network, so without the lock the add ends long before the timeout.
    let waiting = tokio::time::timeout(
        Duration::from_millis(300),
        add_skill(&fixture, "./skills/review"),
    )
    .await;
    assert!(waiting.is_err(), "add waits for the lock");
    assert_eq!(definition(&fixture), "name = \"agent\"\n");

    drop(held);
    add_skill(&fixture, "./skills/review")
        .await
        .expect("added once the lock is free");
}

#[tokio::test]
async fn archive_discovery_reads_many_skills_in_one_walk() {
    // Each candidate's read walks the whole archive; 400 sibling skills would walk it 400 times.
    let fixture = Fixture::new();
    let mut tree = Tree::new();
    for index in 0..400 {
        let path = PackagePath::try_new(&format!("s{index}/SKILL.md")).expect("a package path");
        let skill = format!("---\nname: s{index}\ndescription: A skill.\n---\n");
        tree.insert_file(path, skill.into_bytes(), FileMode::Regular)
            .expect("insert");
    }
    fixture.serve("skills.tar", &tree.to_archive());
    fixture.define("");

    let result = add_in(
        &fixture,
        NetworkMode::Online,
        input(&fixture.file_url("skills.tar")),
        ComponentKind::Skill,
        &["s1"],
    )
    .await;
    result.expect("selected from a large archive");
    assert!(definition(&fixture).contains("path = \"s1\""));
    assert!(fixture.lockfile().contains("name = \"s1\""));
}

#[tokio::test]
async fn re_adding_a_pinned_source_works_offline() {
    let fixture = Fixture::new();
    fixture.define("");
    let explicit = || AddSource::Git {
        url: fixture.git_url(),
        path: Some("skills/tdd".to_owned()),
        git_ref: Some(GitRef::Tag("v1".to_owned())),
    };
    add_in(
        &fixture,
        NetworkMode::Online,
        explicit(),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");

    for source in [explicit(), input(&tdd(&fixture, "v1"))] {
        let again = add_in(
            &fixture,
            NetworkMode::Offline,
            source,
            ComponentKind::Skill,
            &[],
        )
        .await
        .expect("re-added offline");
        assert_eq!(again.unchanged.len(), 1);
    }
}

#[tokio::test]
async fn a_cached_re_add_checks_the_key() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    // A hand-renamed table and its entry, whose cached content is still named `tdd`.
    let renamed = |path: &str, from: &str, to: &str| {
        let file = fixture.project().join(path);
        let text = fs::read_to_string(&file).expect("read");
        fs::write(&file, text.replace(from, to)).expect("write");
    };
    renamed("pandra.toml", "[skills.tdd]", "[skills.other]");
    renamed("pandra.lock", "name = \"tdd\"", "name = \"other\"");

    let error = add_in(
        &fixture,
        NetworkMode::Offline,
        input(&tdd(&fixture, "v1")),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect_err("the key is not the cached skill's name");

    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    let details = object.issues[0].details.as_ref().expect("details");
    assert_eq!(details["key"], "other");
    assert_eq!(details["name"], "tdd");
}

#[tokio::test]
async fn a_stale_pin_does_not_select_the_old_skill_name() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    fixture
        .repo
        .write("skills/tdd/SKILL.md", OTHER_SKILL.as_bytes());
    fixture.repo.commit_all("renamed");
    fixture.repo.git(&["tag", "v2"]);
    fs::write(
        fixture.project().join("pandra.toml"),
        definition(&fixture).replace("tag = \"v1\"", "tag = \"v2\""),
    )
    .expect("write declaration");

    assert_eq!(
        code(
            add_in(
                &fixture,
                NetworkMode::Online,
                input(&tdd(&fixture, "v2")),
                ComponentKind::Skill,
                &["tdd"],
            )
            .await
        ),
        ErrorCode::SkillNotFound
    );
    let before = definition(&fixture);
    let kept = fixture.kept_sources();
    let error = add_in(
        &fixture,
        NetworkMode::Online,
        input(&tdd(&fixture, "v2")),
        ComponentKind::Skill,
        &["review"],
    )
    .await
    .expect_err("the table still has the old name as its key");
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    let details = object.issues[0].details.as_ref().expect("details");
    assert_eq!(details["key"], "tdd");
    assert_eq!(details["rename_to"], "[skills.review]");
    assert_eq!(
        fixture.kept_sources(),
        kept,
        "the renamed skill was not kept"
    );
    assert_eq!(definition(&fixture), before);
}

#[tokio::test]
async fn an_updated_ref_keeps_skill_names_unique() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/mine")).expect("directory");
    fs::write(fixture.project().join("skills/mine/SKILL.md"), OTHER_SKILL).expect("write");
    fixture.define("\n[skills.review]\npath = \"skills/mine\"\n");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    // On `main`, the remote skill now has the local skill's name.
    fixture
        .repo
        .write("skills/tdd/SKILL.md", OTHER_SKILL.as_bytes());
    fixture.repo.commit_all("renamed");
    let before = definition(&fixture);
    let kept = fixture.kept_sources();

    assert_eq!(
        code(add_skill(&fixture, &tdd(&fixture, "main")).await),
        ErrorCode::SourceInvalid
    );
    assert_eq!(definition(&fixture), before);
    assert_eq!(
        fixture.kept_sources(),
        kept,
        "nothing of the refused skills was kept"
    );
}

#[tokio::test]
async fn updated_skills_share_the_new_names() {
    let fixture = Fixture::new();
    for name in ["a", "b"] {
        fixture.repo.write(
            &format!("skills/{name}/SKILL.md"),
            format!("---\nname: {name}\ndescription: A skill.\n---\n").as_bytes(),
        );
    }
    fixture.repo.commit_all("two skills");
    fixture.repo.git(&["tag", "two"]);
    fixture.define("");
    let source = |reference: &str| AddSource::Git {
        url: fixture.git_url(),
        path: Some("skills".to_owned()),
        git_ref: Some(GitRef::Tag(reference.to_owned())),
    };
    add_in(
        &fixture,
        NetworkMode::Online,
        source("two"),
        ComponentKind::Skill,
        &["a", "b"],
    )
    .await
    .expect("added");
    for name in ["a", "b"] {
        fixture.repo.write(
            &format!("skills/{name}/SKILL.md"),
            format!("{OTHER_SKILL}{name}\n").as_bytes(),
        );
    }
    fixture.repo.commit_all("same names");
    fixture.repo.git(&["tag", "renamed"]);
    let before = definition(&fixture);
    let kept = fixture.kept_sources();
    assert_eq!(
        code(
            add_in(
                &fixture,
                NetworkMode::Online,
                source("renamed"),
                ComponentKind::Skill,
                &["*"]
            )
            .await
        ),
        ErrorCode::SourceInvalid
    );
    assert_eq!(definition(&fixture), before);
    assert_eq!(
        fixture.kept_sources(),
        kept,
        "nothing of the refused skills was kept"
    );
}

#[tokio::test]
async fn pinned_source_still_validates_skill_selectors() {
    let fixture = Fixture::new();
    fixture.define("");
    let source = tdd(&fixture, "v1");
    add_skill(&fixture, &source).await.expect("added");
    let before = definition(&fixture);
    assert_eq!(
        code(
            add_in(
                &fixture,
                NetworkMode::Offline,
                input(&source),
                ComponentKind::Skill,
                &["nonexistent"]
            )
            .await
        ),
        ErrorCode::SkillNotFound
    );
    assert_eq!(definition(&fixture), before);
}

#[tokio::test]
async fn browser_source_reuses_its_pin_offline() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    let github = "https://github.com/owner/repo";
    let old = fixture.git_url();
    let definition = definition(&fixture).replace(&old, github);
    fs::write(fixture.project().join("pandra.toml"), definition).expect("definition");
    fs::write(
        fixture.project().join("pandra.lock"),
        fixture.lockfile().replace(&old, github),
    )
    .expect("lockfile");
    let again = add_in(
        &fixture,
        NetworkMode::Offline,
        input(&format!("{github}/tree/v1/skills/tdd")),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("re-added offline");
    assert_eq!(again.unchanged.len(), 1);
}

#[tokio::test]
async fn a_missing_local_skill_is_removed_by_its_path() {
    let fixture = Fixture::new();
    fixture.define("\n[skills.gone]\npath = \"skills/gone\"\n");

    remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Skill("./skills/gone".to_owned())),
        },
    )
    .await
    .expect("removed");

    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}

/// The project directory itself has no relative path, so `pandra.toml` names it as `.`.
#[tokio::test]
async fn the_project_directory_is_written_as_a_dot() {
    let fixture = Fixture::new();
    fixture.define("");
    fs::write(fixture.project().join("SKILL.md"), OTHER_SKILL).expect("write");

    add_in(
        &fixture,
        NetworkMode::Offline,
        input("."),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");

    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[skills.review]\npath = \".\"\n"
    );
}

#[tokio::test]
async fn a_respelled_source_is_not_another_source() {
    let fixture = Fixture::new();
    fixture.define("");
    add_skill(&fixture, &tdd(&fixture, "v1"))
        .await
        .expect("added");
    // pandra.toml spells the host differently from the lockfile, which stays fresh.
    let respelled = definition(&fixture).replacen("localhost", "LOCALHOST", 1);
    fs::write(fixture.project().join("pandra.toml"), respelled).expect("respell");

    let updated = add_skill(&fixture, &tdd(&fixture, "main"))
        .await
        .expect("updated");
    assert_eq!(updated.updated.len(), 1);
}
