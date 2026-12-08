//! Provenance: the remote URL conversion and the cases where a package records its source or
//! says why not.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::Repositories;
use pandra_package::{Limits, SourceProvenance};
use pandra_project::{
    BuildInputs, BuildWarning, ExternalContent, FileProblem, OmitReason, Project, SourceInput,
    UncommittedFile, build, provenance_uri, source_provenance,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::{GitFixture, TempDir};

#[test]
fn remote_urls_convert_to_provenance_uris() {
    let rows = [
        (
            "git@github.com:acme/agents.git",
            Some("git+https://github.com/acme/agents"),
        ),
        (
            "git@github.com:Acme/Agents.git",
            Some("git+https://github.com/acme/agents"),
        ),
        (
            "https://GitHub.com/acme/agents.git",
            Some("git+https://github.com/acme/agents"),
        ),
        (
            "https://token@gitlab.com:443/Group/Sub/Repo/",
            Some("git+https://gitlab.com/Group/Sub/Repo"),
        ),
        (
            "ssh://git@gitlab.com:22/Group/Sub/Repo.git",
            Some("git+ssh://git@gitlab.com:22/Group/Sub/Repo.git"),
        ),
        (
            "ssh://deploy@github.com/acme/agents.git",
            Some("git+ssh://deploy@github.com/acme/agents.git"),
        ),
        (
            "https://token@git.example/Acme/Agents.git",
            Some("git+https://git.example/Acme/Agents.git"),
        ),
        (
            "ssh://git:pw@host.example/x",
            Some("git+ssh://git@host.example/x"),
        ),
        (
            "git@host.example:team/a.git",
            Some("git+ssh://git@host.example/~/team/a.git"),
        ),
        ("http://github.com/a/b", None),
        ("git://github.com/a/b", None),
        ("/srv/repo", None),
        ("file:///srv/repo", None),
        ("https://h:65536/x", None),
        ("https://h/x?y=1", None),
        ("https://b\u{fc}cher.example/x", None),
    ];
    for (url, expected) in rows {
        assert_eq!(provenance_uri(url).as_deref(), expected, "{url}");
    }
}

/// A repository `repo` beside a `home` directory, with the project at `sub/dir` in it.
struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    git: GitFixture,
}

impl Fixture {
    fn new() -> Self {
        Self::with_remote(Some("git@github.com:acme/agents.git"))
    }

    /// A fixture whose `origin` has the URL `remote`, or no `origin` at all.
    fn with_remote(remote: Option<&str>) -> Self {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        fs::create_dir(root.join("home")).expect("create home");
        let repo = root.join("repo");
        fs::create_dir(&repo).expect("create repo");
        let git = GitFixture::init(&repo);
        git.write("sub/dir/pandra.toml", b"name = \"agent\"\n");
        git.write("sub/dir/skills/a/SKILL.md", b"skill\n");
        if let Some(remote) = remote {
            git.set_config("remote.origin.url", remote);
        }
        Self {
            _dir: dir,
            root,
            git,
        }
    }

    fn project_dir(&self) -> PathBuf {
        self.git.path().join("sub/dir")
    }

    fn skill(&self) -> PathBuf {
        self.project_dir().join("skills/a/SKILL.md")
    }

    fn provenance(
        &self,
        project_dir: &Path,
        packaged: &[PathBuf],
    ) -> (Option<SourceProvenance>, Option<BuildWarning>) {
        source_provenance(project_dir, &Repositories::new(&self.env()), packaged)
            .expect("provenance")
    }

    /// The environment Git reads, with `HOME` in the fixture.
    fn env(&self) -> EnvVars {
        crate::common::git_home_env(&self.root.join("home"))
    }
}

fn file(path: PathBuf, problem: FileProblem) -> UncommittedFile {
    UncommittedFile { path, problem }
}

fn omitted(warning: Option<BuildWarning>) -> OmitReason {
    match warning {
        Some(BuildWarning::ProvenanceOmitted { reason }) => reason,
        other => panic!("expected an omission, got {other:?}"),
    }
}

#[test]
fn clean_project_records_remote_commit_and_path() {
    let fixture = Fixture::new();
    let commit = fixture.git.commit_all("first");
    let (provenance, warning) = fixture.provenance(&fixture.project_dir(), &[fixture.skill()]);
    assert_eq!(warning, None);
    assert_eq!(
        provenance,
        Some(SourceProvenance {
            uri: "git+https://github.com/acme/agents".to_owned(),
            revision: commit,
            path: Some("sub/dir".to_owned()),
        })
    );
}

#[test]
fn project_at_the_root_has_no_path() {
    let fixture = Fixture::new();
    fixture.git.write("pandra.toml", b"name = \"agent\"\n");
    fixture.git.commit_all("first");
    let (provenance, warning) = fixture.provenance(fixture.git.path(), &[]);
    assert_eq!(warning, None);
    assert_eq!(provenance.expect("recorded").path, None);
}

#[test]
fn outside_a_repository_omits_silently() {
    let fixture = Fixture::new();
    let home = fixture.root.join("home");
    assert_eq!(fixture.provenance(&home, &[]), (None, None));
}

#[test]
fn each_omission_reason_warns() {
    // Unborn HEAD, with a remote and without one, which `git status` need not tell.
    for remote in [Some("git@github.com:acme/agents.git"), None] {
        let fixture = Fixture::with_remote(remote);
        let (provenance, warning) = fixture.provenance(&fixture.project_dir(), &[]);
        assert_eq!(provenance, None, "{remote:?}");
        assert_eq!(omitted(warning), OmitReason::NoCommit, "{remote:?}");
    }

    // No remote, and only a remote the package cannot record.
    for remote in [None, Some("file:///srv/repo")] {
        let fixture = Fixture::with_remote(remote);
        fixture.git.commit_all("first");
        let (_, warning) = fixture.provenance(&fixture.project_dir(), &[]);
        assert_eq!(omitted(warning), OmitReason::NoRemote, "{remote:?}");
    }

    // Files that differ from the commit.
    let fixture = Fixture::new();
    fixture.git.commit_all("first");
    let toml = fixture.project_dir().join("pandra.toml");
    fs::write(&toml, "name = \"changed\"\n").expect("write");
    fs::write(fixture.skill(), "changed\n").expect("write");
    let (_, warning) = fixture.provenance(&fixture.project_dir(), &[fixture.skill()]);
    assert_eq!(
        omitted(warning),
        OmitReason::Files(vec![
            file(fixture.skill(), FileProblem::Modified),
            file(toml.clone(), FileProblem::Modified),
        ])
    );
    fs::write(&toml, "name = \"agent\"\n").expect("restore");
    fs::write(fixture.skill(), "skill\n").expect("restore");

    // A change that is only staged.
    fs::write(fixture.skill(), "staged\n").expect("write");
    fixture.git.stage("sub/dir/skills/a/SKILL.md");
    fs::write(fixture.skill(), "skill\n").expect("restore");
    let (_, warning) = fixture.provenance(&fixture.project_dir(), &[fixture.skill()]);
    assert_eq!(
        omitted(warning),
        OmitReason::Files(vec![file(fixture.skill(), FileProblem::Modified)])
    );

    // Files the index marks, so that `git status` does not compare them, by their marks.
    let fixture = Fixture::new();
    fixture.git.commit_all("first");
    fixture.git.git(&[
        "update-index",
        "--assume-unchanged",
        "sub/dir/skills/a/SKILL.md",
    ]);
    fixture
        .git
        .git(&["update-index", "--skip-worktree", "sub/dir/pandra.toml"]);
    let marked_toml = fixture.project_dir().join("pandra.toml");
    let (_, warning) = fixture.provenance(&fixture.project_dir(), &[fixture.skill()]);
    assert_eq!(
        omitted(warning),
        OmitReason::Files(vec![
            file(fixture.skill(), FileProblem::AssumeUnchanged),
            file(marked_toml, FileProblem::SkipWorktree),
        ])
    );

    // An untracked lockfile, and a source outside the work tree.
    let fixture = Fixture::new();
    fixture.git.commit_all("first");
    let lock = fixture.project_dir().join("pandra.lock");
    fs::write(&lock, "").expect("write");
    let (_, warning) = fixture.provenance(&fixture.project_dir(), &[]);
    assert_eq!(
        omitted(warning),
        OmitReason::Files(vec![file(lock.clone(), FileProblem::Untracked)])
    );
    let outside = fixture.git.path().join("../outside.md");
    fs::write(&outside, "").expect("write");
    let (_, warning) = fixture.provenance(&fixture.project_dir(), std::slice::from_ref(&outside));
    assert_eq!(
        omitted(warning),
        OmitReason::Files(vec![
            file(outside, FileProblem::Outside),
            file(lock, FileProblem::Untracked),
        ])
    );
}

/// The message names ten files and counts the others.
#[test]
fn provenance_files_past_ten_are_counted() {
    for (count, message) in [
        (
            11,
            "the package records no source repository: /p/0.md is not committed, /p/1.md is not committed, /p/2.md is not committed, /p/3.md is not committed, /p/4.md is not committed, /p/5.md is not committed, /p/6.md is not committed, /p/7.md is not committed, /p/8.md is not committed, /p/9.md is not committed, and 1 other file has a problem",
        ),
        (
            12,
            "the package records no source repository: /p/0.md is not committed, /p/1.md is not committed, /p/2.md is not committed, /p/3.md is not committed, /p/4.md is not committed, /p/5.md is not committed, /p/6.md is not committed, /p/7.md is not committed, /p/8.md is not committed, /p/9.md is not committed, and 2 other files have a problem",
        ),
    ] {
        let files = (0..count)
            .map(|index| {
                file(
                    PathBuf::from(format!("/p/{index}.md")),
                    FileProblem::Untracked,
                )
            })
            .collect();
        let warning = BuildWarning::ProvenanceOmitted {
            reason: OmitReason::Files(files),
        };
        assert_eq!(warning.to_string(), message, "{count} files");
    }
}

/// A bundled server's files are packaged, so a change to one of them keeps the package from
/// claiming the commit, as a change to a skill's file does.
#[test]
fn a_changed_bundle_file_is_not_clean() {
    let fixture = Fixture::new();
    fixture.git.write(
        "sub/dir/pandra.toml",
        b"name = \"agent\"\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"index.js\"\n",
    );
    fixture
        .git
        .write("sub/dir/servers/notes/index.js", b"main();\n");
    fixture.git.commit_all("first");
    let index = fixture.project_dir().join("servers/notes/index.js");
    fs::write(&index, "changed();\n").expect("write");

    let project = Project::open(&fixture.project_dir(), &ReservedEnv::pandra()).expect("opens");
    let built = build(
        &project,
        &BuildInputs {
            repositories: &Repositories::new(&fixture.env()),
            external: &ExternalContent::none(),
            limits: Limits::default(),
            source: SourceInput::Discover,
        },
    )
    .expect("built");

    assert_eq!(
        built.warnings,
        [BuildWarning::ProvenanceOmitted {
            reason: OmitReason::Files(vec![file(index, FileProblem::Modified)]),
        }]
    );
}
