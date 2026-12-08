use super::*;

/// The parts of a parsed URL: as written, scheme, user, host, port, path.
type Parts<'a> = (
    &'a str,
    GitScheme,
    Option<&'a str>,
    &'a str,
    Option<u16>,
    &'a str,
);

fn parts(url: &GitUrl) -> Parts<'_> {
    (
        url.as_written(),
        url.scheme(),
        url.user(),
        url.host(),
        url.port(),
        url.path(),
    )
}

#[test]
fn definitions_take_https_and_ssh_urls_as_written() {
    use GitScheme::{Https, Ssh};
    for (input, want) in [
        // The host is lowercased for connecting, the spelling and `.git` are kept.
        (
            "https://GitHub.com/acme/skills.git",
            (
                "https://GitHub.com/acme/skills.git",
                Https,
                None,
                "github.com",
                None,
                "/acme/skills.git",
            ),
        ),
        (
            "ssh://git@[2001:DB8::1]:2222/srv/a",
            (
                "ssh://git@[2001:DB8::1]:2222/srv/a",
                Ssh,
                Some("git"),
                "[2001:db8::1]",
                Some(2222),
                "/srv/a",
            ),
        ),
        // Over HTTPS `~` is an ordinary path, not a home directory.
        (
            "https://git.example.com/~/",
            (
                "https://git.example.com/~/",
                Https,
                None,
                "git.example.com",
                None,
                "/~/",
            ),
        ),
    ] {
        let url = GitUrl::parse(input, GitUrlInput::Definition).expect(input);
        assert_eq!(parts(&url), want, "{input}");
        assert_eq!(url.to_string(), input, "{input}");
    }
    // A definition is written by hand, so the spellings `pandra add` converts are errors.
    assert_eq!(
        GitUrl::parse("git@github.com:acme/skills.git", GitUrlInput::Definition),
        Err(GitUrlError::ScpLike {
            ssh: "ssh://git@github.com/acme/skills.git".to_owned()
        })
    );
    assert!(
        matches!(
            GitUrl::parse("git+https://h/x", GitUrlInput::Definition),
            Err(GitUrlError::Scheme { .. })
        ),
        "git+ in a definition"
    );
}

#[test]
fn arguments_drop_git_plus_and_convert_scp_like_addresses() {
    use GitScheme::{Https, Ssh};
    for (input, want) in [
        // On the recognized hosts the scp-like path starts at the root, in any letter case.
        (
            "git@github.com:acme/skills.git",
            (
                "ssh://git@github.com/acme/skills.git",
                Ssh,
                Some("git"),
                "github.com",
                None,
                "/acme/skills.git",
            ),
        ),
        (
            "GitHub.com:acme/skills",
            (
                "ssh://GitHub.com/acme/skills",
                Ssh,
                None,
                "github.com",
                None,
                "/acme/skills",
            ),
        ),
        // Elsewhere a relative path is in the user's home directory.
        (
            "git@git.example.com:team/a.git",
            (
                "ssh://git@git.example.com/~/team/a.git",
                Ssh,
                Some("git"),
                "git.example.com",
                None,
                "/~/team/a.git",
            ),
        ),
        (
            "git@git.example.com:/srv/a.git",
            (
                "ssh://git@git.example.com/srv/a.git",
                Ssh,
                Some("git"),
                "git.example.com",
                None,
                "/srv/a.git",
            ),
        ),
        // `~user` already names a home directory, which `/~/` would put inside another.
        (
            "git@git.example.com:~alice/a",
            (
                "ssh://git@git.example.com/~alice/a",
                Ssh,
                Some("git"),
                "git.example.com",
                None,
                "/~alice/a",
            ),
        ),
        (
            "git@[2001:db8::1]:a",
            (
                "ssh://git@[2001:db8::1]/~/a",
                Ssh,
                Some("git"),
                "[2001:db8::1]",
                None,
                "/~/a",
            ),
        ),
        (
            "git+https://GitHub.com/o/r",
            (
                "https://GitHub.com/o/r",
                Https,
                None,
                "github.com",
                None,
                "/o/r",
            ),
        ),
        (
            "git+ssh://git@h.example:22/o/r",
            (
                "ssh://git@h.example:22/o/r",
                Ssh,
                Some("git"),
                "h.example",
                Some(22),
                "/o/r",
            ),
        ),
    ] {
        let url = GitUrl::parse(input, GitUrlInput::Argument).expect(input);
        assert_eq!(parts(&url), want, "{input}");
        assert_eq!(url.to_string(), want.0, "{input}");
    }
}

/// Builds the error a row expects, to compare its variant.
type Make = fn(String) -> GitUrlError;

#[test]
fn each_rule_has_its_error_in_both_modes() {
    let rows: [(&str, Make); 30] = [
        ("https://h/a b", |url| GitUrlError::Character { url }),
        ("http://h/x", |url| GitUrlError::Scheme { url }),
        ("https::https://example.com/team/repo", |url| {
            GitUrlError::Scheme { url }
        }),
        ("acme/skills", |url| GitUrlError::Scheme { url }),
        ("https://user:pw@h/x", |url| GitUrlError::UserInfo { url }),
        ("ssh://u:pw@h/x", |url| GitUrlError::Password { url }),
        // A user name is never read as an option.
        ("ssh://-oProxyCommand=x@h.example/x", |url| {
            GitUrlError::User { url }
        }),
        ("-V@h.example:x", |url| GitUrlError::User { url }),
        // Nor does it hold shell syntax, raw or percent-encoded, which an `ssh` configuration
        // could hand to a shell.
        ("ssh://$(id)@h.example/x", |url| GitUrlError::User { url }),
        ("ssh://x%60id%60@h.example/x", |url| GitUrlError::User {
            url,
        }),
        ("ssh://%2Dx@h.example/x", |url| GitUrlError::User { url }),
        ("https://h/x?y", |url| GitUrlError::Query { url }),
        ("https://h/x#y", |url| GitUrlError::Fragment { url }),
        ("https://h:70000/x", |url| GitUrlError::Port { url }),
        ("https://bücher.example/x", |url| {
            GitUrlError::NonAsciiHost { url }
        }),
        ("https://acme_corp.example/x", |url| GitUrlError::Host {
            url,
        }),
        ("https://[zz]/x", |url| GitUrlError::Host { url }),
        ("https://h.example", |url| GitUrlError::NoRepository { url }),
        ("https://h.example/", |url| GitUrlError::NoRepository {
            url,
        }),
        ("git@h.example:", |url| GitUrlError::NoRepository { url }),
        // The home directory is not a repository either.
        ("ssh://h.example/~/", |url| GitUrlError::NoRepository {
            url,
        }),
        ("https://h.example/a/../b", |url| GitUrlError::DotSegment {
            url,
        }),
        ("https://h.example/a/%2E%2e/b", |url| {
            GitUrlError::DotSegment { url }
        }),
        ("ssh://git@h.example/a/./b", |url| GitUrlError::DotSegment {
            url,
        }),
        // An identity separates a subdirectory with `//`, so the repository's path holds none.
        ("https://h.example/a//b", |url| GitUrlError::EmptySegment {
            url,
        }),
        ("ssh://git@h.example//a", |url| GitUrlError::EmptySegment {
            url,
        }),
        ("https://h.example/a//", |url| GitUrlError::EmptySegment {
            url,
        }),
        ("https://h.example/ü", |url| GitUrlError::PathCharacter {
            url,
        }),
        ("https://h.example/%zz", |url| GitUrlError::PathCharacter {
            url,
        }),
        // Git reads `/~alice` as a directory in an scp-like path and as a home directory in
        // a URL.
        ("git@h.example:/~alice/repo", |url| {
            GitUrlError::ScpLikeHomePath { url }
        }),
    ];
    for mode in [GitUrlInput::Definition, GitUrlInput::Argument] {
        for (input, make) in rows {
            let error = GitUrl::parse(input, mode).expect_err(input);
            assert_eq!(
                std::mem::discriminant(&error),
                std::mem::discriminant(&make(String::new())),
                "{input} ({mode:?}): {error:?}"
            );
        }
    }
}

#[test]
fn errors_show_no_credentials() {
    // Input, the secret in it, the text the error shows, and the error.
    let rows: [(&str, &str, &str, Make); 7] = [
        (
            "https://oauth2:DUMMYTOKEN@gitlab.example/o/r",
            "DUMMY",
            "https://***@gitlab.example/o/r",
            |url| GitUrlError::UserInfo { url },
        ),
        (
            "ssh://git:DUMMYTOKEN@h.example/o/r",
            "DUMMY",
            "ssh://***@h.example/o/r",
            |url| GitUrlError::Password { url },
        ),
        // A problem found before the user information is read hides it too, also when the
        // password holds a character that would end the authority.
        (
            "https://u:DUMMYTOKEN@h.example/o/r?x",
            "DUMMY",
            "https://***@h.example/o/r?x",
            |url| GitUrlError::Query { url },
        ),
        (
            "https://u:DUMMY?x@h/repo",
            "DUMMY",
            "https://***@h/repo",
            |url| GitUrlError::Query { url },
        ),
        (
            "ssh://u:DUMMY#x@h/repo",
            "DUMMY",
            "ssh://***@h/repo",
            |url| GitUrlError::Fragment { url },
        ),
        ("ssh://u:p/w@h/x", "p/w", "ssh://***@h/x", |url| {
            GitUrlError::Port { url }
        }),
        ("https://u:pa#ss@h/x", "pa#ss", "https://***@h/x", |url| {
            GitUrlError::Fragment { url }
        }),
    ];
    for mode in [GitUrlInput::Definition, GitUrlInput::Argument] {
        for (input, secret, shown, make) in rows {
            let error = GitUrl::parse(input, mode).expect_err(input);
            assert_eq!(error, make(shown.to_owned()), "{input} ({mode:?})");
            assert!(!error.to_string().contains(secret), "{error}");
        }
    }
}

#[test]
fn messages_show_the_input_inert() {
    let error = GitUrl::parse("https://h/\u{1b}]0;x\u{7}", GitUrlInput::Argument)
        .expect_err("a control character");
    let message = error.to_string();
    assert!(
        !message.chars().any(char::is_control) && message.contains(r"\u{1b}]0;x\u{7}"),
        "{message:?}"
    );
}

#[test]
fn identity_keys_follow_configuration_md() {
    for (input, key) in [
        (
            "https://github.com/Acme/Agents.git/",
            "github.com/acme/agents",
        ),
        (
            "https://github.com:443/Acme/Agents.git",
            "github.com/acme/agents",
        ),
        ("ssh://git@github.com/acme/agents", "github.com/acme/agents"),
        (
            "ssh://git@github.com:22/acme/agents",
            "ssh://git@github.com:22/acme/agents",
        ),
        ("ssh://deploy@gitlab.com/g/r", "ssh://deploy@gitlab.com/g/r"),
        ("https://gitlab.com/Group/Repo.git", "gitlab.com/Group/Repo"),
        (
            "https://github.com/acme/agents.GIT",
            "github.com/acme/agents",
        ),
        (
            "https://github.com:8443/Acme/Agents.git",
            "https://github.com:8443/Acme/Agents.git",
        ),
        (
            "https://git.example.com:443/team/agents.git",
            "https://git.example.com/team/agents.git",
        ),
        (
            "https://GIT.example.com/team/agents.git/",
            "https://git.example.com/team/agents.git",
        ),
    ] {
        let url = GitUrl::parse(input, GitUrlInput::Definition).expect(input);
        assert_eq!(url.identity_key(), key, "{input}");
    }
}

#[test]
fn a_subdirectory_is_joined_as_a_reference_on_its_host_writes_it() {
    for (input, joined) in [
        (
            "https://github.com/acme/skills",
            "https://github.com/acme/skills/review",
        ),
        (
            "https://github.com/acme/skills.git",
            "https://github.com/acme/skills.git/review",
        ),
        (
            "https://github.com/acme/skills/",
            "https://github.com/acme/skills/review",
        ),
        (
            "ssh://git@bitbucket.org/acme/skills.git/",
            "ssh://git@bitbucket.org/acme/skills.git/review",
        ),
        (
            "https://codeberg.org/acme/skills",
            "https://codeberg.org/acme/skills/review",
        ),
        (
            "https://git.example.com/team/skills.git",
            "https://git.example.com/team/skills.git//review",
        ),
        (
            "https://git.example.com/team/skills/",
            "https://git.example.com/team/skills//review",
        ),
        (
            "ssh://git@gitlab.com/group/sub/skills",
            "ssh://git@gitlab.com/group/sub/skills//review",
        ),
    ] {
        let url = GitUrl::parse(input, GitUrlInput::Definition).expect(input);
        assert_eq!(url.with_subdir("review"), joined, "{input}");
    }
}
