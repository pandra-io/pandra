//! `pandra add` inputs: every form the specification lists becomes the explicit source it stands
//! for, and ref hints settle against the remote's refs.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use pandra_project::{
    AddInput, AddInputError, GitRef, RefHint, RefKind, ResolvedRef, parse_add_input,
    resolve_ref_hint,
};
use pandra_protocol::{ComponentKind, GitUrl, GitUrlInput};
use pandra_test_support::TempDir;

fn git(url: &str) -> GitUrl {
    GitUrl::parse(url, GitUrlInput::Argument).expect("test URL")
}

fn segments(text: &[&str]) -> Vec<String> {
    text.iter().map(|segment| (*segment).to_owned()).collect()
}

/// One `pandra add` input with the `--path` beside it, and what it must become.
struct InputRow {
    name: &'static str,
    input: &'static str,
    path: Option<&'static str>,
    kind: ComponentKind,
    expected: Result<AddInput, AddInputError>,
}

#[expect(clippy::too_many_lines, reason = "one table with a row per input form")]
fn input_rows(cwd: &Path) -> Vec<InputRow> {
    use ComponentKind::{Instructions, Prompt, Skill};
    vec![
        (
            "a .git URL with a ref on another host",
            "https://git.example.com/acme/skills.git@v1",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://git.example.com/acme/skills.git"),
                path: None,
                git_ref: Some(RefHint::FromReference("v1".to_owned())),
            }),
        ),
        (
            "a single file with @ in its path",
            "https://example.com/prompt.md@v1",
            None,
            Prompt,
            Ok(AddInput::Https {
                url: "https://example.com/prompt.md@v1".to_owned(),
                path: None,
                sha256: None,
            }),
        ),
        (
            "local directory",
            "./skills/review",
            None,
            Skill,
            Ok(AddInput::Local {
                path: cwd.join("skills/review"),
            }),
        ),
        (
            "repository URL",
            "https://github.com/obra/superpowers",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/obra/superpowers"),
                path: None,
                git_ref: None,
            }),
        ),
        (
            "GitHub tree URL",
            "https://github.com/obra/superpowers/tree/v4.0.0/skills/tdd",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/obra/superpowers"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPath(segments(&[
                    "v4.0.0", "skills", "tdd",
                ]))),
            }),
        ),
        (
            "GitHub blob URL of SKILL.md names its directory",
            "https://github.com/o/r/blob/main/skills/x/SKILL.md",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/o/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPath(segments(&["main", "skills", "x"]))),
            }),
        ),
        (
            "GitLab tree URL with a group",
            "https://gitlab.com/g/s/r/-/tree/main/p",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://gitlab.com/g/s/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPath(segments(&["main", "p"]))),
            }),
        ),
        (
            "Bitbucket src URL",
            "https://bitbucket.org/w/r/src/main/p",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://bitbucket.org/w/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPath(segments(&["main", "p"]))),
            }),
        ),
        (
            "Codeberg URL states the ref's kind",
            "https://codeberg.org/o/r/src/tag/v1/p",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://codeberg.org/o/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPathOfKind(
                    RefKind::Tag,
                    segments(&["v1", "p"]),
                )),
            }),
        ),
        (
            "GitHub release URL names its tag",
            "https://github.com/o/r/releases/tag/v1.5.0",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/o/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPathOfKind(
                    RefKind::Tag,
                    segments(&["v1.5.0"]),
                )),
            }),
        ),
        (
            "a release URL's tag keeps its slashes and names no path",
            "https://codeberg.org/o/r/releases/tag/skills/v1/",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://codeberg.org/o/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPathOfKind(
                    RefKind::Tag,
                    segments(&["skills/v1"]),
                )),
            }),
        ),
        (
            "GitLab tag URL with a group",
            "https://gitlab.com/g/s/r/-/tags/v1",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://gitlab.com/g/s/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPathOfKind(
                    RefKind::Tag,
                    segments(&["v1"]),
                )),
            }),
        ),
        (
            "GitHub commit URL",
            "https://github.com/o/r/commit/0123456789abcdef0123456789abcdef01234567#diff-1",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/o/r"),
                path: None,
                git_ref: Some(RefHint::Explicit(GitRef::Rev("0123456789abcdef0123456789abcdef01234567".to_owned()))),
            }),
        ),
        (
            "GitLab commit URL",
            "https://gitlab.com/g/r/-/commit/0123456789ABCDEF0123456789ABCDEF01234567",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://gitlab.com/g/r"),
                path: None,
                git_ref: Some(RefHint::Explicit(GitRef::Rev("0123456789abcdef0123456789abcdef01234567".to_owned()))),
            }),
        ),
        (
            "Bitbucket commit URL",
            "https://bitbucket.org/w/r/commits/0123456789abcdef0123456789abcdef01234567",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://bitbucket.org/w/r"),
                path: None,
                git_ref: Some(RefHint::Explicit(GitRef::Rev("0123456789abcdef0123456789abcdef01234567".to_owned()))),
            }),
        ),
        (
            "a commit URL with a short commit",
            "https://github.com/o/r/commit/0123abc",
            None,
            Skill,
            Err(AddInputError::ShortCommit {
                prefix: "0123abc".to_owned(),
            }),
        ),
        (
            "the latest release names no tag",
            "https://github.com/o/r/releases/latest",
            None,
            Skill,
            Err(AddInputError::Invalid {
                input: "https://github.com/o/r/releases/latest".to_owned(),
                reason: "it names no tag; write the repository with the tag, as `https://github.com/o/r@<tag>`".to_owned(),
            }),
        ),
        (
            "GitLab's latest release names no tag",
            "https://gitlab.com/g/r/-/releases/permalink/latest",
            None,
            Skill,
            Err(AddInputError::Invalid {
                input: "https://gitlab.com/g/r/-/releases/permalink/latest".to_owned(),
                reason: "it names no tag; write the repository with the tag, as `https://gitlab.com/g/r@<tag>`".to_owned(),
            }),
        ),
        (
            "a GitLab tag named permalink",
            "https://gitlab.com/g/r/-/releases/permalink",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://gitlab.com/g/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPathOfKind(
                    RefKind::Tag,
                    segments(&["permalink"]),
                )),
            }),
        ),
        (
            "GitLab's list of releases names no tag",
            "https://gitlab.com/g/r/-/releases",
            None,
            Skill,
            Err(AddInputError::Invalid {
                input: "https://gitlab.com/g/r/-/releases".to_owned(),
                reason: "it names no tag; write the repository with the tag, as `https://gitlab.com/g/r@<tag>`".to_owned(),
            }),
        ),
        (
            "a fragment is dropped",
            "https://github.com/o/r/tree/main/p#L10",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/o/r"),
                path: None,
                git_ref: Some(RefHint::FromBrowserPath(segments(&["main", "p"]))),
            }),
        ),
        (
            "a query is an error",
            "https://github.com/o/r/tree/main/p?x=1",
            None,
            Skill,
            Err(AddInputError::Query {
                input: "https://github.com/o/r/tree/main/p?x=1".to_owned(),
            }),
        ),
        (
            "scheme-less reference with @ref",
            "github.com/o/r/skills/x@v1",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("https://github.com/o/r"),
                path: Some("skills/x".to_owned()),
                git_ref: Some(RefHint::FromReference("v1".to_owned())),
            }),
        ),
        (
            "scp-like address",
            "git@github.com:o/r.git",
            None,
            Skill,
            Ok(AddInput::Git {
                url: git("ssh://git@github.com/o/r.git"),
                path: None,
                git_ref: None,
            }),
        ),
        (
            "archive URL",
            "https://example.com/a.tar.gz",
            None,
            Skill,
            Ok(AddInput::Https {
                url: "https://example.com/a.tar.gz".to_owned(),
                path: None,
                sha256: None,
            }),
        ),
        (
            "archive URL with --path",
            "https://example.com/a.zip",
            Some("skills/review"),
            Skill,
            Ok(AddInput::Https {
                url: "https://example.com/a.zip".to_owned(),
                path: Some("skills/review".to_owned()),
                sha256: None,
            }),
        ),
        (
            "--path with a browser URL that names its path",
            "https://github.com/o/r/tree/main/p",
            Some("q"),
            Skill,
            Err(AddInputError::PathNotAllowed {
                input: "https://github.com/o/r/tree/main/p".to_owned(),
            }),
        ),
        (
            "a single file for the prompt",
            "https://example.com/prompt.md",
            None,
            Prompt,
            Ok(AddInput::Https {
                url: "https://example.com/prompt.md".to_owned(),
                path: None,
                sha256: None,
            }),
        ),
        (
            "a single file for a skill",
            "https://example.com/prompt.md",
            None,
            Skill,
            Err(AddInputError::FileForSkill {
                input: "https://example.com/prompt.md".to_owned(),
            }),
        ),
        (
            "an existing local file without ./",
            "prompts/review.md",
            None,
            Prompt,
            Ok(AddInput::Local {
                path: cwd.join("prompts/review.md"),
            }),
        ),
        (
            "owner/repo without a host",
            "obra/superpowers",
            None,
            Skill,
            Err(AddInputError::NotAHost {
                input: "obra/superpowers".to_owned(),
            }),
        ),
        (
            "a ref that would be an option",
            "github.com/o/r@-x",
            None,
            Skill,
            Err(AddInputError::Invalid {
                input: "github.com/o/r@-x".to_owned(),
                reason: "`-x` is not a valid Git ref name".to_owned(),
            }),
        ),
        (
            "a dot segment the request would remove",
            "https://example.com/a/../b.md",
            None,
            Instructions,
            Err(AddInputError::Invalid {
                input: "https://example.com/a/../b.md".to_owned(),
                reason: "an HTTPS source is an `https://` URL with a host and without user information, a fragment, or `.` and `..` segments".to_owned(),
            }),
        ),
    ]
    .into_iter()
    .map(|(name, input, path, kind, expected)| InputRow {
        name,
        input,
        path,
        kind,
        expected,
    })
    .collect()
}

#[test]
fn every_input_form_becomes_the_explicit_source() {
    let dir = TempDir::new();
    let cwd = dir.path();
    fs::create_dir(cwd.join("prompts")).expect("create directory");
    fs::write(cwd.join("prompts/review.md"), "Review.\n").expect("write file");
    for InputRow {
        name,
        input,
        path,
        kind,
        expected,
    } in input_rows(cwd)
    {
        assert_eq!(parse_add_input(input, path, kind, cwd), expected, "{name}");
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per ref hint")]
fn resolve_ref_hint_settles_against_the_remote() {
    let names =
        |list: &[&str]| -> BTreeSet<String> { list.iter().map(|n| (*n).to_owned()).collect() };
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let rows = vec![
        (
            "a branch with a slash is the longest prefix",
            RefHint::FromBrowserPath(segments(&["feature", "x", "skills", "tdd"])),
            names(&[]),
            names(&["feature", "feature/x"]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Branch("feature/x".to_owned())),
                path: Some("skills/tdd".to_owned()),
                shadowed_tag: None,
            }),
        ),
        (
            "a full commit needs no ref",
            RefHint::FromBrowserPath(segments(&[commit, "p"])),
            names(&[]),
            names(&[]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Rev(commit.to_owned())),
                path: Some("p".to_owned()),
                shadowed_tag: None,
            }),
        ),
        (
            "a short commit naming no ref",
            RefHint::FromBrowserPath(segments(&["abc123", "p"])),
            names(&["v1"]),
            names(&["main"]),
            Err(AddInputError::ShortCommit {
                prefix: "abc123".to_owned(),
            }),
        ),
        (
            "a short commit in capitals naming no ref",
            RefHint::FromBrowserPath(segments(&["ABC123", "p"])),
            names(&["v1"]),
            names(&["main"]),
            Err(AddInputError::ShortCommit {
                prefix: "ABC123".to_owned(),
            }),
        ),
        (
            "a branch is preferred to a tag of its name",
            RefHint::FromReference("v1".to_owned()),
            names(&["v1"]),
            names(&["v1"]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Branch("v1".to_owned())),
                path: None,
                shadowed_tag: Some("v1".to_owned()),
            }),
        ),
        (
            "a tag",
            RefHint::FromBrowserPath(segments(&["v4.0.0", "skills", "tdd"])),
            names(&["v4.0.0"]),
            names(&["main"]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Tag("v4.0.0".to_owned())),
                path: Some("skills/tdd".to_owned()),
                shadowed_tag: None,
            }),
        ),
        (
            "a Codeberg branch with a slash, not a tag of its first segment",
            RefHint::FromBrowserPathOfKind(RefKind::Branch, segments(&["feature", "x", "p"])),
            names(&["feature"]),
            names(&["feature/x"]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Branch("feature/x".to_owned())),
                path: Some("p".to_owned()),
                shadowed_tag: None,
            }),
        ),
        (
            "a release page's hexadecimal tag is a tag, not a commit",
            RefHint::FromBrowserPathOfKind(RefKind::Tag, segments(&[commit])),
            names(&[commit]),
            names(&[]),
            Ok(ResolvedRef {
                git_ref: Some(GitRef::Tag(commit.to_owned())),
                path: None,
                shadowed_tag: None,
            }),
        ),
        (
            "a release page's hexadecimal tag the remote lacks",
            RefHint::FromBrowserPathOfKind(RefKind::Tag, segments(&[commit])),
            names(&[]),
            names(&[]),
            Err(AddInputError::RefNotFound {
                segments: segments(&[commit]),
            }),
        ),
        (
            "a ref the remote lacks",
            RefHint::FromBrowserPath(segments(&["nope", "p"])),
            names(&[]),
            names(&["main"]),
            Err(AddInputError::RefNotFound {
                segments: segments(&["nope", "p"]),
            }),
        ),
    ];
    for (name, hint, tags, branches, expected) in rows {
        let (tags, branches): (BTreeSet<String>, BTreeSet<String>) = (tags, branches);
        assert_eq!(
            resolve_ref_hint(Some(&hint), &tags, &branches),
            expected,
            "{name}"
        );
    }
}
