//! `pandra pull` of Git projects against a local smart-HTTP server: the build with the source's
//! provenance, the records of refs and commits, the claim check after the frozen build, the
//! lockfile errors, the temporary checkout, and the offline and nested rules.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, LockRequest, LockRequestMode, LockfileMode,
    OpError, PullRequest, build, lock, pull, summary_text,
};
use pandra_package::{Digest, Limits, Package, SourceProvenance};
use pandra_project::LockMode;
use pandra_protocol::{ErrorCode, Identity, IssueCode, PullDocument, RegistryNameState, SessionId};
use pandra_state::{RemoteRef, Store};
use pandra_test_support::{
    FakeRegistry, GitFixture, PlainServer, RegistryScenario, ScenarioEntry, TempDir, TlsServer,
    UploadPack, skip_as_root,
};

use crate::common::sessions::{Unusable, plant_unusable_record};
use crate::common::{Recorder, built_subjects, make_unreadable, plant_fetched, stored_package_dir};
use crate::remote::{FixedClock, simple};

const PROJECT: &str = "name = \"reviewer\"\nversion = \"1.2.0\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n[skills.review]\npath = \"skills/review\"\n";
const SKILL: &str =
    "---\nname: review\ndescription: Reviews code\nallowed-tools: Bash(git diff:*)\n---\nReview.\n";

/// A repository `acme/agents.git` with the project under `reviewer/`, served over HTTPS, and a
/// home of its own.
struct GitServer {
    root: TempDir,
    repo: GitFixture,
    server: TlsServer,
    home: TempDir,
}

impl GitServer {
    fn new() -> Self {
        let root = TempDir::new();
        let repo = GitFixture::init(&root.path().join("remote/acme/agents.git"));
        repo.write("reviewer/pandra.toml", PROJECT.as_bytes());
        repo.write("reviewer/instructions.md", b"Review.\n");
        repo.write("reviewer/skills/review/SKILL.md", SKILL.as_bytes());
        repo.write("docs/README.md", b"Docs.\n");
        repo.commit_all("v1");
        repo.git(&["tag", "v1"]);
        fs::write(root.path().join("gitconfig"), "").expect("global Git configuration");
        let server = TlsServer::start(UploadPack::new(&root.path().join("remote")).smart_http());
        let home = TempDir::new();
        fs::create_dir(home.path().join("home")).expect("home");
        Self {
            root,
            repo,
            server,
            home,
        }
    }

    fn url(&self) -> String {
        self.server.url("/acme/agents.git")
    }

    fn reference(&self, suffix: &str) -> String {
        format!("{}//reviewer{suffix}", self.url())
    }

    fn identity(&self) -> Identity {
        Identity::Git(format!("{}//reviewer", self.url()))
    }

    fn env(&self, extra: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        let mut vars: Vec<(OsString, OsString)> = vec![
            ("HOME".into(), self.home.path().join("home").into()),
            ("PATH".into(), std::env::var_os("PATH").expect("PATH")),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                self.root.path().join("gitconfig").into(),
            ),
            ("GIT_SSL_CAINFO".into(), self.server.ca_file().into()),
        ];
        vars.extend(
            extra
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into())),
        );
        vars
    }

    fn context_with(&self, network: NetworkMode, extra: &[(&str, &str)]) -> Context {
        ContextBuilder::new(self.home.path())
            .vars(self.env(extra))
            .clock(Arc::new(FixedClock))
            .options(ContextOptions {
                network,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
    }

    fn context(&self) -> Context {
        self.context_with(NetworkMode::Online, &[])
    }

    async fn pull(&self, suffix: &str) -> Result<PullDocument, OpError> {
        self.pull_in(&self.context(), suffix).await
    }

    async fn pull_in(&self, cx: &Context, suffix: &str) -> Result<PullDocument, OpError> {
        pull(
            cx,
            PullRequest {
                reference: self.reference(suffix),
            },
        )
        .await
    }

    fn head(&self) -> String {
        self.repo.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }

    fn references(&self) -> BTreeMap<String, Digest> {
        Store::read_only(self.context().dirs())
            .reference_record(&self.identity())
            .expect("read")
            .map_or_default(|record| {
                record
                    .installed
                    .into_iter()
                    .map(|held| (held.key, held.digest))
                    .chain(record.pins.into_iter().map(|pin| (pin.key, pin.digest)))
                    .collect()
            })
    }

    fn stored(&self, digest: &Digest) -> bool {
        Store::read_only(self.context().dirs())
            .package(digest)
            .expect("read")
            .is_some()
    }

    fn checkouts_left(&self) -> Vec<String> {
        let tmp = self.context().dirs().data_dir().join("tmp");
        fs::read_dir(tmp).map_or_default(|entries| {
            entries
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .filter(|name| name.starts_with("pull-"))
                .collect()
        })
    }

    /// Whether any request after the first `skip` fetched objects, rather than listing refs.
    fn fetched_objects_after(&self, skip: usize) -> bool {
        self.server.requests().iter().skip(skip).any(|request| {
            request.method == "POST"
                && request.path.ends_with("/git-upload-pack")
                && String::from_utf8_lossy(&request.body).contains("command=fetch")
        })
    }
}

#[tokio::test]
async fn builds_the_commit_with_the_given_provenance() {
    let git = GitServer::new();
    let commit = git.head();

    let document = git.pull("").await.expect("pulled");

    let digest = document.pulled.package.package_digest;
    let package = Store::read_only(git.context().dirs())
        .package(&digest)
        .expect("read")
        .expect("stored")
        .manifest()
        .expect("manifest");
    assert_eq!(
        package.provenance.and_then(|provenance| provenance.source),
        Some(SourceProvenance {
            uri: format!("git+{}", git.url()),
            revision: commit.clone(),
            path: Some("reviewer".to_owned()),
        })
    );
    assert_eq!(
        git.references(),
        BTreeMap::from([("default".to_owned(), digest)])
    );
    let record = Store::read_only(git.context().dirs())
        .reference_record(&git.identity())
        .expect("read")
        .expect("recorded");
    assert_eq!(
        record.packages[&digest].commit.as_deref(),
        Some(commit.as_str())
    );
    assert_eq!(
        document.pulled.package.revision.as_deref(),
        Some(commit.as_str())
    );
}

#[tokio::test]
async fn each_pull_replaces_the_installed_reference() {
    let git = GitServer::new();
    let first = git.head();
    let tagged = git.pull("@v1").await.expect("pulled the tag");
    let pinned = git
        .pull(&format!("@{first}"))
        .await
        .expect("pulled the commit");
    let default = git.pull("").await.expect("pulled the default branch");
    assert_eq!(
        tagged.pulled.package.package_digest,
        pinned.pulled.package.package_digest
    );
    let old = default.pulled.package.package_digest;
    assert_eq!(
        git.references(),
        BTreeMap::from([("default".to_owned(), old)])
    );

    let seen = git.server.requests().len();
    let again = git.pull("").await.expect("pulled again");
    assert!(again.pulled.package.unchanged);
    assert!(
        !git.fetched_objects_after(seen),
        "an unmoved branch is only listed"
    );

    git.repo
        .write("reviewer/instructions.md", b"Review carefully.\n");
    git.repo.commit_all("v2");
    let moved = git.pull("").await.expect("pulled the moved branch");
    let new = moved.pulled.package.package_digest;
    assert_ne!(new, old);
    assert_eq!(git.references()["default"], new);
    assert!(!git.stored(&old), "nothing else holds the replaced package");
    assert!(git.stored(&new));
}

#[tokio::test]
async fn a_moved_branch_keeps_the_package_while_a_record_cannot_be_used() {
    let git = GitServer::new();
    let old = git
        .pull("")
        .await
        .expect("pulled")
        .pulled
        .package
        .package_digest;
    let session = SessionId::from_random_bytes([9; 16]);
    plant_unusable_record(&git.context(), session, Unusable::OlderForm);
    git.repo
        .write("reviewer/instructions.md", b"Review carefully.\n");
    git.repo.commit_all("v2");

    let moved = git.pull("").await.expect("the branch moves");

    assert_ne!(moved.pulled.package.package_digest, old);
    assert!(git.stored(&old), "the old revision stays");
    let [warning] = moved.warnings.as_slice() else {
        panic!("one warning: {:?}", moved.warnings);
    };
    assert_eq!(warning.code, IssueCode::PackageKept);
    let details = warning.details.as_ref().expect("details");
    assert_eq!(
        details["remediation"][0]["command"].as_str(),
        Some(format!("pandra session remove --force {session}").as_str()),
        "{details}"
    );
}

#[tokio::test]
async fn a_bad_ref_names_the_repository() {
    let git = GitServer::new();

    let error = git
        .pull("@nosuch")
        .await
        .expect_err("no such ref")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::RefNotFound);
    assert_eq!(
        error.message,
        format!("the repository {} has no tag or branch `nosuch`", git.url())
    );
    assert_eq!(
        error.details.as_ref().expect("details")["repository"],
        git.url()
    );
}

#[tokio::test]
async fn git_pulls_check_registry_claims_after_the_build() {
    let entry = ScenarioEntry {
        name: "io.github.acme/notes".to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: serde_json::json!({
            "name": "io.github.acme/notes",
            "version": "1.0.0",
            "packages": [{
                "registryType": "npm",
                "identifier": "@acme/notes",
                "version": "1.0.0",
                "transport": {"type": "stdio"}
            }]
        }),
    };
    let requests = Arc::new(Mutex::new(0_usize));
    let counted = Arc::clone(&requests);
    let scenario = RegistryScenario {
        entries: vec![entry],
        page_size: 0,
    };
    let mcp = PlainServer::start(move |request| {
        *counted.lock().expect("not poisoned") += 1;
        FakeRegistry::new(scenario.clone()).handler()(request)
    });
    let git = GitServer::new();
    let tables = format!(
        "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
        mcp.url("")
    );
    // The author locks the project, then commits it with its lockfile.
    let author = TempDir::new();
    let project = author.path().join("reviewer");
    fs::create_dir_all(project.join("skills/review")).expect("project");
    fs::write(project.join("pandra.toml"), format!("{PROJECT}{tables}")).expect("pandra.toml");
    fs::write(project.join("instructions.md"), "Review.\n").expect("instructions");
    fs::write(project.join("skills/review/SKILL.md"), SKILL).expect("SKILL.md");
    let author_cx = ContextBuilder::new(&project)
        .vars(git.env(&[]))
        .clock(Arc::new(FixedClock))
        .build()
        .expect("HOME is set");
    build(
        &author_cx,
        BuildRequest {
            project: None,
            output: BuildOutput::File(author.path().join("agent.tar")),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("the author's build");
    for file in ["pandra.toml", "pandra.lock"] {
        git.repo.write(
            &format!("reviewer/{file}"),
            &fs::read(project.join(file)).expect("project file"),
        );
    }
    git.repo.commit_all("notes");
    git.pull("@v1").await.expect("an earlier pull");

    let before = *requests.lock().expect("not poisoned");
    let document = git.pull("").await.expect("pulled");

    assert_eq!(
        *requests.lock().expect("not poisoned") - before,
        1,
        "the frozen build asks nothing; the claim check asks once"
    );
    let record = Store::read_only(git.context().dirs())
        .reference_record(&git.identity())
        .expect("read")
        .expect("recorded");
    assert_eq!(
        record.packages[&document.pulled.package.package_digest].registry_names,
        BTreeMap::from([(
            "notes".parse().expect("a name"),
            RegistryNameState::Verified
        )])
    );
    // The summary names the registry the package chose, which is all the check vouches for.
    let summary = summary_text(
        &document.pulled.package.summary,
        pandra_protocol::Backend::Host,
        pandra_ops::ConfiguredPolicy::Unset,
    );
    // With its port, which tells apart two registries on one host such as this loopback one.
    let registry = mcp.url("");
    let registry = registry.trim_start_matches("http://");
    assert!(
        summary.contains(&format!(
            "\n      Server:            io.github.acme/notes 1.0.0\n      Registry:          MCP Registry, {registry}\n                         the registry serves this entry (checked when fetched)\n"
        )),
        "{summary}"
    );
}

#[tokio::test]
async fn a_wrong_key_is_not_renamed_by_the_puller() {
    let git = GitServer::new();
    git.repo.write(
        "reviewer/pandra.toml",
        PROJECT
            .replace("[skills.review]", "[skills.reviewer]")
            .as_bytes(),
    );
    git.repo.commit_all("a key that is not the skill's name");

    let error = git.pull("").await.expect_err("the key is not the name");
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillNameMismatch);
    let details = object.issues[0].details.as_ref().expect("details");
    assert_eq!(details["key"], "reviewer");
    assert!(
        details.get("rename_to").is_none(),
        "the person pulling does not edit the project: {details}"
    );
    assert!(object.remediation.is_empty(), "{:?}", object.remediation);
}

#[tokio::test]
async fn a_duplicate_name_is_not_fixed_by_the_puller() {
    let git = GitServer::new();
    git.repo.write(
        "reviewer/pandra.toml",
        format!("{PROJECT}\n[plugins.demo]\npath = \"p\"\n").as_bytes(),
    );
    git.repo.write(
        "reviewer/p/.claude-plugin/plugin.json",
        br#"{"name":"demo"}"#,
    );
    git.repo
        .write("reviewer/p/skills/review/SKILL.md", SKILL.as_bytes());
    git.repo.commit_all("a plugin with a skill the project has");

    let error = git.pull("").await.expect_err("two skills named review");
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::SkillDuplicate);
    assert!(
        object
            .details
            .as_ref()
            .is_none_or(|details| details.get("exclude").is_none()),
        "the person pulling does not edit the project: {:?}",
        object.details
    );
}

#[tokio::test]
async fn lockfile_errors_are_for_the_author() {
    let git = GitServer::new();
    git.repo.write(
        "reviewer/pandra.toml",
        format!(
            "{PROJECT}\n[skills.review-upstream]\ngit = \"{}\"\npath = \"reviewer/skills/review\"\ntag = \"v1\"\n",
            git.url()
        )
        .as_bytes(),
    );
    git.repo.commit_all("a Git skill without a lockfile");

    let error = git.pull("").await.expect_err("no lockfile");
    let object = error.to_error_object();
    assert!(
        object.code == ErrorCode::LockfileMissing,
        "{:?}",
        object.code
    );
    assert!(
        object
            .message
            .ends_with("the project's author has to update pandra.lock"),
        "{}",
        object.message
    );
    assert!(object.remediation.is_empty(), "{:?}", object.remediation);

    // The author locks a project with a Git skill, and the lockfile is then at a version an older
    // Pandra wrote.
    git.repo.write(
        "upstream/SKILL.md",
        b"---\nname: upstream\ndescription: Upstream.\n---\nUpstream.\n",
    );
    git.repo.write(
        "reviewer/pandra.toml",
        format!(
            "{PROJECT}\n[skills.upstream]\ngit = \"{}\"\npath = \"upstream\"\ntag = \"upstream-v1\"\n",
            git.url()
        )
        .as_bytes(),
    );
    git.repo.commit_all("a Git skill");
    git.repo.git(&["tag", "upstream-v1"]);
    let dir = git.repo.path().join("reviewer");
    let author_cx = ContextBuilder::new(&dir)
        .vars(git.env(&[]))
        .build()
        .expect("HOME is set");
    lock(
        &author_cx,
        LockRequest {
            mode: LockRequestMode::Run(LockMode::Sync),
        },
    )
    .await
    .expect("the author's lock");
    let lockfile = fs::read_to_string(dir.join("pandra.lock")).expect("the lockfile");
    fs::write(
        dir.join("pandra.lock"),
        lockfile.replacen("version = 1\n", "version = 0\n", 1),
    )
    .expect("an older lockfile");
    git.repo.commit_all("a lockfile of an older version");

    let error = git.pull("").await.expect_err("an older lockfile");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::LockfileStale);
    assert!(
        object
            .message
            .ends_with("the project's author has to update pandra.lock"),
        "{}",
        object.message
    );
    assert!(object.remediation.is_empty(), "{:?}", object.remediation);

    for subdir in ["reviewer2", "docs"] {
        let error = pull(
            &git.context(),
            PullRequest {
                reference: format!("{}//{subdir}@v1", git.url()),
            },
        )
        .await
        .expect_err(subdir);
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::ProjectNotFound, "{subdir}");
        assert!(
            object.message.contains(subdir),
            "{subdir}: {}",
            object.message
        );
    }
}

#[tokio::test]
async fn temporary_checkout_is_removed() {
    let git = GitServer::new();
    git.pull("@v1").await.expect("pulled");
    assert_eq!(git.checkouts_left(), Vec::<String>::new());

    git.repo
        .write("reviewer/pandra.toml", b"name = \"Not A Name\"\n");
    git.repo.commit_all("broken");
    git.pull("").await.expect_err("the build fails");
    assert_eq!(git.checkouts_left(), Vec::<String>::new());
}

#[tokio::test]
async fn offline_git_rules() {
    let git = GitServer::new();
    let commit = git.head();
    git.pull(&format!("@{commit}")).await.expect("pulled");

    let offline = git.context_with(NetworkMode::Offline, &[]);
    let document = git
        .pull_in(&offline, &format!("@{commit}"))
        .await
        .expect("a recorded commit needs no connection");
    assert!(document.pulled.package.unchanged);
    let error = git.pull_in(&offline, "@main").await.expect_err("offline");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);

    // A pinned commit whose package cannot be read is no longer answered by its record.
    make_unreadable(&offline, &document.pulled.package.package_digest);
    let error = git
        .pull_in(&offline, &format!("@{commit}"))
        .await
        .expect_err("the record no longer answers");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
}

#[tokio::test]
async fn an_unreadable_recorded_package_is_built_again() {
    let git = GitServer::new();
    let cx = git.context();
    let other = simple("Other.\n").await;
    let other = Package::from_archive(other.layer(), &Limits::default()).expect("a package");
    let planted = plant_fetched(
        &cx,
        &other,
        &git.identity(),
        RemoteRef::DefaultBranch,
        Some(git.head()),
    );
    make_unreadable(&cx, &planted);

    let document = git.pull("").await.expect("built again");

    let built = document.pulled.package.package_digest;
    assert!(!document.pulled.package.unchanged);
    assert_ne!(built, planted);
    assert_eq!(git.references()["default"], built);
    assert!(
        !git.stored(&planted),
        "the record released the planted package"
    );
}

#[tokio::test]
async fn a_rebuilt_package_with_the_same_digest_is_refused_before_recording() {
    let git = GitServer::new();
    let digest = git
        .pull("@v1")
        .await
        .expect("pulled the tag")
        .pulled
        .package
        .package_digest;
    make_unreadable(&git.context(), &digest);
    let events = Arc::new(Recorder::default());
    let cx = git.context().with_events(Arc::<Recorder>::clone(&events));

    let error = git
        .pull_in(&cx, "")
        .await
        .expect_err("the stored copy of the digest cannot be read")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    let start = format!(
        "the local store's copy of {} ({digest}) cannot be read: ",
        git.identity()
    );
    assert!(error.message.starts_with(&start), "{}", error.message);
    assert_eq!(error.remediation, []);
    assert_eq!(
        built_subjects(&events).len(),
        1,
        "the commit was built again"
    );
    // The default branch, at the tag's commit, is recorded under no key before or after.
    assert_eq!(
        git.references(),
        BTreeMap::from([("ref:v1".to_owned(), digest)])
    );
}

#[tokio::test]
async fn a_package_that_cannot_be_opened_is_not_fetched_again() {
    if skip_as_root() {
        return;
    }
    let git = GitServer::new();
    let digest = git
        .pull("")
        .await
        .expect("pulled")
        .pulled
        .package
        .package_digest;
    let dir = stored_package_dir(&git.context(), &digest);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");
    let seen = git.server.requests().len();
    let events = Arc::new(Recorder::default());
    let cx = git.context().with_events(Arc::<Recorder>::clone(&events));

    let error = git
        .pull_in(&cx, "")
        .await
        .expect_err("the package cannot be opened");

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("open the package");
    assert_eq!(error.code(), ErrorCode::IoError);
    assert!(
        !git.fetched_objects_after(seen),
        "the commit was not fetched"
    );
    // The commit is in the Git cache, so a rebuild would need no request.
    assert_eq!(
        built_subjects(&events),
        Vec::<String>::new(),
        "nothing was built"
    );
}

#[tokio::test]
async fn a_moved_branch_reads_nothing_of_the_package_it_named() {
    if skip_as_root() {
        return;
    }
    let git = GitServer::new();
    let old = git
        .pull("")
        .await
        .expect("pulled")
        .pulled
        .package
        .package_digest;
    git.repo
        .write("reviewer/instructions.md", b"Review carefully.\n");
    git.repo.commit_all("v2");
    // A read of the package the branch named would fail.
    let dir = stored_package_dir(&git.context(), &old);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");

    let moved = git.pull("").await;

    // Released by the move, the package may be gone, or kept with its mode.
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o555));
    let moved = moved.expect("the moved branch is built");
    assert_ne!(moved.pulled.package.package_digest, old);
}

#[tokio::test]
async fn a_planted_git_directory_is_refused() {
    let git = GitServer::new();
    let marker = git.home.path().join("PWNED");
    // A tree Git would never check out: `reviewer/.git` with a configuration that runs a program.
    let blob = |text: &str| {
        let file = git.root.path().join("blob");
        fs::write(&file, text).expect("blob");
        git.repo
            .git(&["hash-object", "-w", file.to_str().expect("UTF-8")])
            .trim()
            .to_owned()
    };
    let config = blob(&format!(
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tfsmonitor = touch {}\n",
        marker.display()
    ));
    let head = blob("ref: refs/heads/main\n");
    let empty = blob("");
    let mktree = |entries: &str| {
        let file = git.root.path().join("entries");
        fs::write(&file, entries).expect("entries");
        let output = std::process::Command::new("git")
            .args(["mktree"])
            .current_dir(git.repo.path())
            .stdin(fs::File::open(&file).expect("entries"))
            .output()
            .expect("git mktree");
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned()
    };
    let objects = mktree(&format!("100644 blob {empty}\tkeep\n"));
    let dot_git = mktree(&format!(
        "100644 blob {config}\tconfig\n100644 blob {head}\tHEAD\n040000 tree {objects}\tobjects\n040000 tree {objects}\trefs\n"
    ));
    let reviewer = git.repo.git(&["ls-tree", "HEAD:reviewer"]);
    let reviewer = mktree(&format!(
        "{}\n040000 tree {dot_git}\t.git\n",
        reviewer.trim_end()
    ));
    let root = git.repo.git(&["ls-tree", "HEAD"]);
    let root: String = root
        .lines()
        .map(|line| {
            if line.ends_with("\treviewer") {
                format!("040000 tree {reviewer}\treviewer\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    let root = mktree(&root);
    let commit = git
        .repo
        .git(&["commit-tree", &root, "-p", "HEAD", "-m", "planted"])
        .trim()
        .to_owned();
    git.repo.git(&["update-ref", "refs/heads/main", &commit]);

    let error = git.pull("").await.expect_err("a planted .git");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert!(!marker.exists(), "no program the server chose ran");
}

#[tokio::test]
async fn local_paths_stay_in_the_fetched_project() {
    let git = GitServer::new();
    // What `../../../registry-credentials.json` reaches from `<data>/tmp/pull-<n>/reviewer/`.
    let data = git.context().dirs().data_dir().to_owned();
    fs::create_dir_all(&data).expect("data");
    fs::write(data.join("registry-credentials.json"), "secret\n").expect("credentials");
    git.repo.write(
        "reviewer/pandra.toml",
        PROJECT
            .replace("instructions.md", "../../../registry-credentials.json")
            .as_bytes(),
    );
    git.repo.commit_all("reach out");

    let error = git.pull("").await.expect_err("a path out of the checkout");

    let object = error.to_error_object();
    assert!(
        object.message.contains("outside the fetched repository"),
        "{}",
        object.message
    );
}

#[tokio::test]
async fn git_never_runs_in_the_fetched_files() {
    let git = GitServer::new();
    let marker = git.home.path().join("PWNED");
    // A skill directory shaped as a repository's Git directory, with no `.git` anywhere: were
    // `git` run there, its configuration would run a program and its exclude file would drop
    // `SKILL.md`.
    let skill = "reviewer/skills/review";
    git.repo.write(
        &format!("{skill}/config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = touch {}\n",
            marker.display()
        )
        .as_bytes(),
    );
    git.repo
        .write(&format!("{skill}/HEAD"), b"ref: refs/heads/main\n");
    git.repo.write(&format!("{skill}/objects/keep"), b"");
    git.repo.write(&format!("{skill}/refs/keep"), b"");
    git.repo
        .write(&format!("{skill}/info/exclude"), b"SKILL.md\n");
    git.repo.commit_all("a skill shaped as a Git directory");

    let document = git.pull("").await.expect("the files are read as they are");

    assert_eq!(document.pulled.package.summary.skills[0].name, "review");
    assert!(!marker.exists(), "no program the server chose ran");
}

/// A pull of a ref whose commit's package the store holds, though not under that ref, builds
/// nothing: the listing finds the commit, and the package of its fetch entry is installed.
#[tokio::test]
async fn a_git_pull_reuses_a_held_commit() {
    type Hold = fn(&GitServer, Digest, String);
    let rows: [(&str, Hold); 2] = [
        ("a_pin_holds_it", |git, digest, commit| {
            crate::common::record_held(
                &git.context(),
                (&git.identity(), RemoteRef::DefaultBranch),
                digest,
                Some(commit),
                pandra_state::FetchHolder::Pin {
                    lockfile: git.home.path().join("w/pandra-guild.lock"),
                },
            );
        }),
        ("only_a_session_holds_it", |git, digest, _| {
            crate::common::record_session(&git.context(), &git.identity(), digest);
        }),
    ];
    for (row, hold) in rows {
        let git = GitServer::new();
        let commit = git.head();
        let a = git
            .pull("@v1")
            .await
            .expect("pull v1")
            .pulled
            .package
            .package_digest;
        hold(&git, a, commit);
        git.repo
            .write("reviewer/instructions.md", b"Review carefully.\n");
        git.repo.commit_all("v2");
        git.repo.git(&["tag", "v2"]);
        git.pull("@v2").await.expect("pull v2");
        let seen = git.server.requests().len();
        let events = Arc::new(Recorder::default());
        let cx = git.context().with_events(Arc::<Recorder>::clone(&events));

        let again = git.pull_in(&cx, "@v1").await.expect("pull v1 again");

        assert_eq!(again.pulled.package.package_digest, a, "{row}");
        assert!(!git.fetched_objects_after(seen), "{row}: nothing fetched");
        assert_eq!(
            built_subjects(&events),
            Vec::<String>::new(),
            "{row}: nothing built"
        );
        let installed = Store::read_only(git.context().dirs())
            .reference_record(&git.identity())
            .expect("read the record")
            .and_then(|record| record.installed)
            .map(|held| (held.key, held.digest));
        assert_eq!(installed, Some(("ref:v1".to_owned(), a)), "{row}");
    }
}
