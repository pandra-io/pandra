//! How every agent reference routes, row by row from the command-line specification's list.

use std::mem;

use pandra_package::Digest;
use pandra_protocol::{
    GitReference, GitUrl, GitUrlInput, LocalName, OciReference, Reference, ReferenceError,
};

/// The hex digits of the digest the rows use.
const HEX: &str = "4f2a1c3b5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f7a8";

fn digest() -> Digest {
    format!("sha256:{HEX}").parse().expect("a valid digest")
}

fn local_name(name: &str) -> LocalName {
    LocalName::try_new(name).expect(name)
}

fn git(repository: &str, subdir: Option<&str>, git_ref: Option<&str>) -> Reference {
    Reference::Git(GitReference {
        repository: GitUrl::parse(repository, GitUrlInput::Argument).expect(repository),
        subdir: subdir.map(str::to_owned),
        git_ref: git_ref.map(str::to_owned),
    })
}

fn oci(registry: &str, repository: &str, tag: Option<&str>, digest: Option<Digest>) -> Reference {
    Reference::Oci(OciReference {
        registry: registry.to_owned(),
        repository: repository.to_owned(),
        tag: tag.map(str::to_owned),
        digest,
    })
}

fn assert_routes<const N: usize>(rows: [(String, Reference); N]) {
    for (input, want) in rows {
        assert_eq!(Reference::parse(&input), Ok(want), "{input}");
    }
}

#[test]
fn local_forms_route_to_a_path_or_the_store() {
    assert_routes([
        (".".to_owned(), Reference::LocalPath(".".to_owned())),
        (
            "../agents/reviewer".to_owned(),
            Reference::LocalPath("../agents/reviewer".to_owned()),
        ),
        (
            "/abs/r.agent.tar".to_owned(),
            Reference::LocalPath("/abs/r.agent.tar".to_owned()),
        ),
        (
            "reviewer".to_owned(),
            Reference::LocalName(local_name("reviewer")),
        ),
        (
            format!("reviewer@sha256:{HEX}"),
            Reference::PinnedLocalName {
                name: local_name("reviewer"),
                digest: digest(),
            },
        ),
        (format!("sha256:{HEX}"), Reference::Digest(digest())),
    ]);
}

#[test]
fn git_forms_route_to_a_repository() {
    assert_routes([
        // On an owner/name host the rest of the path is the subdirectory, and the ref follows `@`.
        (
            "github.com/acme/agents".to_owned(),
            git("https://github.com/acme/agents", None, None),
        ),
        (
            "github.com/acme/agents/reviewer@v1.2.0".to_owned(),
            git(
                "https://github.com/acme/agents",
                Some("reviewer"),
                Some("v1.2.0"),
            ),
        ),
        // Elsewhere only `//` starts the subdirectory; a trailing slash ends it.
        (
            "gitlab.com/acme/agents//reviewer/".to_owned(),
            git("https://gitlab.com/acme/agents", Some("reviewer"), None),
        ),
        (
            "gitlab.com/group/sub/agents".to_owned(),
            git("https://gitlab.com/group/sub/agents", None, None),
        ),
        (
            "https://git.example.com/team/agents.git//reviewer@feature/x".to_owned(),
            git(
                "https://git.example.com/team/agents.git",
                Some("reviewer"),
                Some("feature/x"),
            ),
        ),
        (
            "git+https://git.example.com/team/agents.git".to_owned(),
            git("https://git.example.com/team/agents.git", None, None),
        ),
        (
            "git@github.com:acme/agents.git".to_owned(),
            git("ssh://git@github.com/acme/agents.git", None, None),
        ),
        // A recognized host routes to Git with any port.
        (
            "github.com:443/acme/agents/tools:release".to_owned(),
            git(
                "https://github.com:443/acme/agents",
                Some("tools:release"),
                None,
            ),
        ),
        // The ref follows the last `@` after the host, so the path may hold an `@`.
        (
            "ssh://git@github.com/acme/a@b/c@v1".to_owned(),
            git("ssh://git@github.com/acme/a@b", Some("c"), Some("v1")),
        ),
    ]);
}

#[test]
fn oci_forms_route_to_a_registry() {
    assert_routes([
        (
            "ghcr.io/acme/reviewer:1.2.0".to_owned(),
            oci("ghcr.io", "acme/reviewer", Some("1.2.0"), None),
        ),
        (
            format!("localhost:5000/r@sha256:{HEX}"),
            oci("localhost:5000", "r", None, Some(digest())),
        ),
        (
            "oci://ghcr.io/acme/reviewer:1".to_owned(),
            oci("ghcr.io", "acme/reviewer", Some("1"), None),
        ),
        // Parses, and the command reports `reference_without_tag`.
        (
            "ghcr.io/acme/reviewer".to_owned(),
            oci("ghcr.io", "acme/reviewer", None, None),
        ),
        // A first segment is a registry when it is a host; Docker Hub is always named.
        (
            "docker.io/library/x:1".to_owned(),
            oci("docker.io", "library/x", Some("1"), None),
        ),
        (
            "index.docker.io/x:1".to_owned(),
            oci("docker.io", "x", Some("1"), None),
        ),
        (
            "registry-1.docker.io/x:1".to_owned(),
            oci("docker.io", "x", Some("1"), None),
        ),
        (
            "localhost/x:1".to_owned(),
            oci("localhost", "x", Some("1"), None),
        ),
        (
            "[::1]:5000/x:1".to_owned(),
            oci("[::1]:5000", "x", Some("1"), None),
        ),
    ]);
}

#[test]
fn oci_reference_is_pinned_by_a_tag_or_a_digest() {
    for (input, pinned) in [
        ("ghcr.io/acme/reviewer:1".to_owned(), true),
        (format!("ghcr.io/acme/reviewer@sha256:{HEX}"), true),
        ("ghcr.io/acme/reviewer".to_owned(), false),
    ] {
        let Ok(Reference::Oci(reference)) = Reference::parse(&input) else {
            panic!("{input} is not an OCI reference");
        };
        assert_eq!(reference.is_pinned(), pinned, "{input}");
    }
}

/// Builds the error a row expects, to compare its variant.
type Make = fn() -> ReferenceError;

#[test]
fn each_rule_has_its_error() {
    let not_a_local_name: Make = || ReferenceError::NotALocalName {
        input: String::new(),
    };
    let not_a_host: Make = || ReferenceError::NotAHost {
        input: String::new(),
    };
    let invalid_git: Make = || ReferenceError::InvalidGit {
        input: String::new(),
        reason: "",
    };
    let invalid_oci: Make = || ReferenceError::InvalidOci {
        input: String::new(),
        reason: "",
    };
    let invalid_digest: Make = || ReferenceError::InvalidDigest {
        input: String::new(),
    };
    let rows = [
        ("Reviewer", not_a_local_name),
        ("reviewer:1.0", not_a_local_name),
        ("reviewer.agent.tar", not_a_local_name),
        // No Docker Hub short names: a first segment that is not a host is no registry.
        ("acme/reviewer", not_a_host),
        ("acme/reviewer:1", not_a_host),
        ("github.com/acme/agents/../x", invalid_git),
        ("github.com/acme/agents/%2e", invalid_git),
        ("github.com/acme/a\\b", invalid_git),
        ("github.com/acme/a\u{7}", invalid_git),
        ("https://github.com/acme/a?x=1", invalid_git),
        ("https://github.com/acme/a#f", invalid_git),
        ("gitlab.com/acme/agents//a//b", invalid_git),
        ("github.com/acme/agents@", invalid_git),
        ("github.com/acme", invalid_git),
        ("http://github.com/acme/agents", invalid_git),
        ("ghcr.io/Acme/reviewer:1", invalid_oci),
        ("ghcr.io/acme/reviewer:-x", invalid_oci),
        ("gh_cr.io/acme/reviewer:1", invalid_oci),
        ("ghcr.io/acme/reviewer@sha256:ABC", invalid_oci),
        ("sha256:ABC", invalid_digest),
        ("reviewer@sha256:ABC", invalid_digest),
    ];
    for (input, make) in rows {
        let error = Reference::parse(input).expect_err(input);
        assert_eq!(
            mem::discriminant(&error),
            mem::discriminant(&make()),
            "{input}: {error:?}"
        );
        let message = error.to_string();
        assert!(
            !message.chars().any(char::is_control),
            "{input}: {message:?}"
        );
    }
}

#[test]
fn errors_hide_passwords_but_not_names() {
    // The input and the secret in it.
    for (input, secret) in [
        ("https://u:DUMMYTOKEN@h.example/x//..", "DUMMY"),
        // A password with `/` ends the host early, so the `@` after it reads as the ref's.
        ("https://u:DUMMY/TOKEN@h.example/o/r", "DUMMY"),
        ("oci://u:DUMMYTOKEN@ghcr.io/acme/reviewer:1", "DUMMY"),
        // Without a scheme, user information ends at the last `@` before the first `/`.
        ("user:DUMMYTOKEN@ghcr.io/acme/reviewer:1", "DUMMY"),
        ("user:DUMMYTOKEN@h.example:repo", "DUMMY"),
    ] {
        let error = Reference::parse(input).expect_err(input);
        assert!(!error.to_string().contains(secret), "{error}");
        assert!(!format!("{error:?}").contains(secret), "{error:?}");
    }
    // A name before `@` without a password is no secret, and the error keeps it.
    assert_eq!(
        Reference::parse("reviewer@sha256:ABC"),
        Err(ReferenceError::InvalidDigest {
            input: "reviewer@sha256:ABC".to_owned()
        })
    );
}
