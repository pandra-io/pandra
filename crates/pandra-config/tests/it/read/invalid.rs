//! The rules a file breaks while it is read: invalid values, identity keys, and unreadable files.

use pandra_config::{ConfigRead, ProblemKind, Rule};
use pandra_test_support::TempDir;

use super::{configuration, issues, read_at, write};

const NAME_GRAMMAR: &str =
    "a name of 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit";

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn invalid_rows() {
    let rows: Vec<(&str, &str, (&str, u32, Rule))> = vec![
        (
            "unknown key",
            "[defaults]\npermission = \"auto\"",
            ("defaults.permission", 2, Rule::UnknownKey),
        ),
        (
            "permission-mode",
            "[defaults]\npermission-mode = \"root\"",
            (
                "defaults.permission-mode",
                2,
                Rule::InvalidValue {
                    expected: "auto, bypass, or read-only",
                },
            ),
        ),
        (
            "hooks",
            "[defaults]\nhooks = \"no\"",
            (
                "defaults.hooks",
                2,
                Rule::Shape {
                    expected: "a boolean",
                },
            ),
        ),
        (
            "missing harness",
            "[targets.x]\nmodel = \"m\"",
            ("targets.x.harness", 1, Rule::MissingKey),
        ),
        (
            "undefined secret",
            "[targets.x]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"nope\" }",
            (
                "targets.x.env.ANTHROPIC_API_KEY",
                3,
                Rule::UndefinedReference {
                    kind: "secret",
                    name: "nope".into(),
                },
            ),
        ),
        (
            "undefined target",
            "[defaults]\ntarget = \"work\"",
            (
                "defaults.target",
                2,
                Rule::UndefinedReference {
                    kind: "target",
                    name: "work".into(),
                },
            ),
        ),
        (
            "secret name",
            "[secrets.Bad_Name]\nenv = \"X\"",
            (
                "secrets.Bad_Name",
                1,
                Rule::InvalidValue {
                    expected: NAME_GRAMMAR,
                },
            ),
        ),
        (
            "two sources",
            "[secrets.s]\nenv = \"X\"\nfile = \"/y\"",
            ("secrets.s", 1, Rule::OneSource),
        ),
        (
            "no source",
            "[secrets.s]\njson-key = \"k\"",
            ("secrets.s", 1, Rule::OneSource),
        ),
        (
            "another program's keychain item",
            "[secrets.s]\nkeychain = { service = \"gh:github.com\", account = \"me\" }",
            (
                "secrets.s.keychain",
                2,
                Rule::ForeignKeychainItem {
                    service: "gh:github.com".into(),
                    account: "me".into(),
                },
            ),
        ),
        (
            "aws name without a region",
            "[secrets.s]\naws-secrets-manager = \"prod/x\"",
            (
                "secrets.s.aws-secrets-manager",
                2,
                Rule::InvalidValue {
                    expected: "an ARN, or a table { name, region }",
                },
            ),
        ),
        (
            "negative depth",
            "[nested]\nmax-depth = -1",
            (
                "nested.max-depth",
                2,
                Rule::Shape {
                    expected: "an integer from 0 to 1000",
                },
            ),
        ),
        (
            "depth over the limit",
            "[nested]\nmax-depth = 1001",
            (
                "nested.max-depth",
                2,
                Rule::InvalidValue {
                    expected: "0 to 1000",
                },
            ),
        ),
        (
            "version and path",
            "[harnesses.claude-code]\nversion = \"2.1.0\"\npath = \"/c\"",
            (
                "harnesses.claude-code",
                1,
                Rule::InvalidValue {
                    expected: "version or path, not both",
                },
            ),
        ),
        (
            "unknown harness",
            "[harnesses.other]\nversion = \"1\"",
            (
                "harnesses.other",
                1,
                Rule::InvalidValue {
                    expected: "claude-code, codex, pi, or antigravity",
                },
            ),
        ),
        (
            "secret in a literal layer",
            "[defaults.env]\nX = { secret = \"s\" }\n[secrets.s]\nenv = \"Y\"",
            (
                "defaults.env.X",
                2,
                Rule::Shape {
                    expected: "a string (this layer takes literal values only)",
                },
            ),
        ),
        (
            "format is not read yet",
            "[agents.\"a\"]\nenv.X = { secret = \"s\", format = \"Bearer {}\" }\n[secrets.s]\nfile = \"/y\"",
            ("agents.\"a\".env.X.format", 2, Rule::UnknownKey),
        ),
        (
            "bitwarden table",
            "[secrets.b]\nbitwarden = { item = \"Deploy\" }",
            (
                "secrets.b.bitwarden",
                2,
                Rule::Shape {
                    expected: "a string",
                },
            ),
        ),
        (
            "a defined but invalid target is not also undefined",
            "[targets.work]\nharness = \"claud-code\"\n[defaults]\ntarget = \"work\"",
            (
                "targets.work.harness",
                2,
                Rule::InvalidValue {
                    expected: "claude-code, codex, pi, or antigravity",
                },
            ),
        ),
        ("unknown table", "[x]\ny = 1", ("x", 1, Rule::UnknownKey)),
        (
            "git client is gone",
            "[git]\nclient = \"host\"",
            ("git", 1, Rule::UnknownKey),
        ),
        (
            "allow-new-agents is gone",
            "[nested]\nallow-new-agents = true",
            ("nested.allow-new-agents", 2, Rule::UnknownKey),
        ),
        (
            "instructions mode",
            "[agents.\"a\"]\ninstructions-mode = \"both\"",
            (
                "agents.\"a\".instructions-mode",
                2,
                Rule::InvalidValue {
                    expected: "append or replace",
                },
            ),
        ),
        (
            "instructions mode in defaults",
            "[defaults]\ninstructions-mode = \"replace\"",
            ("defaults.instructions-mode", 2, Rule::UnknownKey),
        ),
        (
            "instructions mode in a target",
            "[targets.t]\nharness = \"claude-code\"\ninstructions-mode = \"replace\"",
            ("targets.t.instructions-mode", 3, Rule::UnknownKey),
        ),
        (
            "instructions mode in a harness",
            "[harnesses.claude-code]\ninstructions-mode = \"replace\"",
            (
                "harnesses.claude-code.instructions-mode",
                2,
                Rule::UnknownKey,
            ),
        ),
        (
            "agents is no table",
            "\nagents = 5",
            (
                "agents",
                2,
                Rule::Shape {
                    expected: "a table",
                },
            ),
        ),
    ];
    for (row, text, (key, line, rule)) in rows {
        assert_eq!(issues(text), [(key.to_owned(), line, rule)], "{row}");
    }
}

/// A key of `[agents]` or `[allowed-servers]` passes only as the identity Pandra shows; another
/// spelling gets the key to write, and text that names no agent gets none.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table with a row per kind of key"
)]
fn identity_keys() {
    for (row, text, key) in [
        (
            "a Git subdirectory on an owner/name host",
            "[agents.\"github.com/acme/agents/reviewer\"]\npermission-mode = \"auto\"",
            "github.com/acme/agents/reviewer",
        ),
        (
            "a GitLab subdirectory",
            "[agents.\"gitlab.com/acme/tools/agents//reviewer\"]\npermission-mode = \"auto\"",
            "gitlab.com/acme/tools/agents//reviewer",
        ),
        (
            "an OCI repository",
            "[agents.\"ghcr.io/acme/reporter\"]\npermission-mode = \"auto\"",
            "ghcr.io/acme/reporter",
        ),
        (
            "a local name",
            "[agents.\"reviewer\"]\npermission-mode = \"auto\"",
            "reviewer",
        ),
        (
            "an OCI repository on a recognized Git host",
            "[agents.\"oci://codeberg.org:5000/acme/x\"]\npermission-mode = \"auto\"",
            "oci://codeberg.org:5000/acme/x",
        ),
        (
            "an absolute path",
            "[agents.\"/work/demo\"]\npermission-mode = \"auto\"",
            "/work/demo",
        ),
    ] {
        let (_written, config) = configuration(text);
        assert!(config.agent(key).is_some(), "{row}");
    }
    let rows: Vec<(&str, &str, &str, Option<&str>)> = vec![
        (
            "// on an owner/name host",
            "[agents.\"github.com/acme/agents//reviewer\"]\npermission-mode = \"auto\"",
            "agents.\"github.com/acme/agents//reviewer\"",
            Some("agents.\"github.com/acme/agents/reviewer\""),
        ),
        (
            "an inline table",
            "agents = { \"github.com/acme/agents//reviewer\" = { permission-mode = \"auto\" } }",
            "agents.\"github.com/acme/agents//reviewer\"",
            Some("agents.\"github.com/acme/agents/reviewer\""),
        ),
        (
            "a scheme, letter case, and .git",
            "[agents.\"https://github.com/Acme/agents.git//reviewer\"]\npermission-mode = \"auto\"",
            "agents.\"https://github.com/Acme/agents.git//reviewer\"",
            Some("agents.\"github.com/acme/agents/reviewer\""),
        ),
        (
            "an OCI tag",
            "[agents.\"ghcr.io/acme/reporter:1.0\"]\npermission-mode = \"auto\"",
            "agents.\"ghcr.io/acme/reporter:1.0\"",
            Some("agents.\"ghcr.io/acme/reporter\""),
        ),
        (
            "a Git ref",
            "[agents.\"github.com/acme/agents/reviewer@v1\"]\npermission-mode = \"auto\"",
            "agents.\"github.com/acme/agents/reviewer@v1\"",
            Some("agents.\"github.com/acme/agents/reviewer\""),
        ),
        (
            "a local name pinned to a digest",
            "[agents.\"reviewer@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"]\npermission-mode = \"auto\"",
            "agents.\"reviewer@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"",
            Some("agents.\"reviewer\""),
        ),
        (
            "a relative path",
            "[agents.\"./reviewer\"]\npermission-mode = \"auto\"",
            "agents.\"./reviewer\"",
            None,
        ),
        (
            "no reference",
            "[agents.\"a/b\"]\npermission-mode = \"auto\"",
            "agents.\"a/b\"",
            None,
        ),
        (
            "a bare digest",
            "[agents.\"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"]\npermission-mode = \"auto\"",
            "agents.\"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"",
            None,
        ),
        (
            "an allowed server",
            "[allowed-servers.\"github.com/acme/agents//reviewer\"]\nslack = { method = \"npm:x\" }",
            "allowed-servers.\"github.com/acme/agents//reviewer\"",
            Some("allowed-servers.\"github.com/acme/agents/reviewer\""),
        ),
        (
            "an inline allowed server",
            "allowed-servers = { \"github.com/acme/agents//reviewer\" = { slack = { method = \"npm:x\" } } }",
            "allowed-servers.\"github.com/acme/agents//reviewer\"",
            Some("allowed-servers.\"github.com/acme/agents/reviewer\""),
        ),
    ];
    for (row, text, key, key_to_write) in rows {
        assert_eq!(
            issues(text),
            [(
                key.to_owned(),
                1,
                Rule::IdentityKey {
                    key_to_write: key_to_write.map(str::to_owned),
                },
            )],
            "{row}"
        );
    }
}

#[test]
fn unreadable_files_use_every_name() {
    let big = vec![b' '; 5 * 1024 * 1024];
    let rows: [(&str, &[u8], ProblemKind); 5] = [
        ("not toml", b"[a\n", ProblemKind::NotToml { line: 1 }),
        (
            "not toml later",
            b"a = 1\nb = = 2\n",
            ProblemKind::NotToml { line: 2 },
        ),
        (
            "byte order mark",
            b"\xef\xbb\xbf[nested]\n",
            ProblemKind::ByteOrderMark,
        ),
        ("5 MiB", &big, ProblemKind::TooLarge),
        ("not utf-8", b"a = \"\xff\"\n", ProblemKind::NotUtf8),
    ];
    for (row, contents, want) in rows {
        let written = write(contents);
        match read_at(&written.file) {
            unreadable @ ConfigRead::Unreadable(_) => {
                assert!(unreadable.uses_name("anything"), "{row}");
                let ConfigRead::Unreadable(problem) = unreadable else {
                    unreachable!()
                };
                assert_eq!(problem.kind, want, "{row}");
            }
            other => panic!("{row}: {other:?}"),
        }
    }
    // A directory is not a regular file.
    let dir = TempDir::new();
    match read_at(dir.path()) {
        ConfigRead::Unreadable(problem) => {
            assert_eq!(problem.kind, ProblemKind::NotRegularFile);
        }
        other => panic!("directory: {other:?}"),
    }
}
