//! Reading MCP configurations, and the rules they break.

use pandra_config::{HeaderTemplate, Replacement, Rule, ServerChange, ValueSpec};
use pandra_mcp::{CommandServer, PackageKind, RemoteKind};

use super::{EXAMPLE, configuration, issues, secret};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "each form of an MCP configuration, checked value by value"
)]
fn mcp_configurations_parse() {
    let (_written, config) = configuration(EXAMPLE);
    let slack_work = &config.mcp["slack-work"].value;
    assert_eq!(
        slack_work.inputs["token"].value,
        ValueSpec::Secret {
            name: secret("slack-token"),
            format: None
        }
    );
    assert_eq!(
        slack_work.inputs["tenant-id"].value,
        ValueSpec::Literal("T0123".into())
    );
    assert_eq!(slack_work.change, None);
    let corp = &config.mcp["corp-slack"].value;
    let change = corp.change.as_ref().expect("a replacement");
    assert_eq!(
        (change.value.clone(), change.at.line),
        (
            ServerChange::Replace(Replacement::Package {
                kind: PackageKind::Npm,
                name: "@acme/slack-mcp".into(),
                version: "2.1.0".into(),
                args: Vec::new(),
                env: Vec::new(),
            }),
            36
        )
    );
    assert_eq!(
        corp.inputs["token"].value,
        ValueSpec::Secret {
            name: secret("slack-token"),
            format: None
        }
    );
    assert_eq!(
        config
            .agent("ghcr.io/acme/reporter")
            .expect("reporter")
            .value
            .mcp["slack"]
            .value,
        "corp-slack"
    );

    let (_written, config) = configuration(
        "[mcp.github]\ninputs.Authorization = { secret = \"github-token\", format = \"Bearer {}\" }\n[secrets.github-token]\ncommand = \"gh auth token\"",
    );
    let template = HeaderTemplate::try_new("Bearer {}").expect("a template");
    assert_eq!(
        config.mcp["github"].value.inputs["Authorization"].value,
        ValueSpec::Secret {
            name: secret("github-token"),
            format: Some(template.clone())
        }
    );
    assert_eq!(template.apply("ghp_x"), "Bearer ghp_x");

    let (_written, config) = configuration(
        "[mcp.github-dev]\ncommand = \"/home/me/src/github-mcp/bin/server\"\nargs = [\"stdio\"]\nenv.GITHUB_PERSONAL_ACCESS_TOKEN = \"{token}\"\ninputs.token = { secret = \"github-token\" }\n[secrets.github-token]\ncommand = \"gh auth token\"",
    );
    let dev = &config.mcp["github-dev"].value;
    assert_eq!(
        dev.change.as_ref().map(|change| change.value.clone()),
        Some(ServerChange::Replace(Replacement::Command(CommandServer {
            program: "/home/me/src/github-mcp/bin/server".into(),
            args: vec!["stdio".into()],
            env: vec![("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "{token}".into())],
        })))
    );
    assert_eq!(
        dev.inputs["token"].value,
        ValueSpec::Secret {
            name: secret("github-token"),
            format: None
        }
    );

    // A method switch, a remote replacement in the inline form, and a relative program, which
    // the reader resolves against the file's directory while a bare name stays for PATH.
    // A secret input in a header of a remote replacement is accepted.
    let (_written, config) = configuration(
        "[mcp.s]\nurl = \"https://h.example/mcp\"\nheaders.Authorization = \"Bearer {tok}\"\ninputs.tok = { secret = \"s\" }\n[secrets.s]\nenv = \"S\"",
    );
    assert!(config.mcp["s"].value.change.is_some(), "secret header");

    let (written, config) = configuration(
        "mcp.m = { method = \"npm\" }\nmcp.r = { url = \"https://h.example/{tenant}\", headers = { X-Tenant = \"{tenant}\" }, transport = \"sse\", inputs = { tenant = \"t1\" } }\n[mcp.rel]\ncommand = \"bin/server\"\n[mcp.bare]\ncommand = \"github-mcp\"",
    );
    assert_eq!(
        config.mcp["m"]
            .value
            .change
            .as_ref()
            .map(|c| c.value.clone()),
        Some(ServerChange::Method("npm".into()))
    );
    assert_eq!(
        config.mcp["r"]
            .value
            .change
            .as_ref()
            .map(|c| c.value.clone()),
        Some(ServerChange::Replace(Replacement::Remote {
            url: "https://h.example/{tenant}".into(),
            transport: RemoteKind::Sse,
            headers: vec![("X-Tenant".into(), "{tenant}".into())],
        }))
    );
    let program = |name: &str| match config.mcp[name].value.change.as_ref().map(|c| &c.value) {
        Some(ServerChange::Replace(Replacement::Command(command))) => command.program.clone(),
        other => panic!("{name} is no command: {other:?}"),
    };
    assert_eq!(
        program("rel"),
        written.dir.path().join("bin/server").to_string_lossy()
    );
    assert_eq!(program("bare"), "github-mcp");
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn mcp_invalid_rows() {
    let template = Rule::InvalidValue {
        expected: "a template with exactly one {} and no other braces",
    };
    let rows: Vec<(&str, &str, (&str, u32, Rule))> = vec![
        (
            "two placeholders",
            "[mcp.x]\ninputs.a = { secret = \"s\", format = \"Bearer {} {}\" }\n[secrets.s]\nenv = \"S\"",
            ("mcp.x.inputs.a.format", 2, template.clone()),
        ),
        (
            "no placeholder",
            "[mcp.x]\ninputs.a = { secret = \"s\", format = \"Bearer\" }\n[secrets.s]\nenv = \"S\"",
            ("mcp.x.inputs.a.format", 2, template),
        ),
        (
            "format on a literal",
            "[mcp.x]\ninputs.a = { format = \"Bearer {}\" }",
            (
                "mcp.x.inputs.a.format",
                2,
                Rule::InvalidValue {
                    expected: "a format only on a { secret = } source",
                },
            ),
        ),
        (
            "format outside mcp inputs",
            "[agents.\"a\"]\nenv.X = { secret = \"s\", format = \"Bearer {}\" }\n[secrets.s]\ncommand = \"c\"",
            ("agents.\"a\".env.X.format", 2, Rule::UnknownKey),
        ),
        (
            "package without a version",
            "[mcp.x]\npackage = \"npm\"\nname = \"a\"",
            (
                "mcp.x.version",
                1,
                Rule::InvalidValue {
                    expected: "an exact version (`pandra config mcp set` resolves one)",
                },
            ),
        ),
        (
            "package with a range",
            "[mcp.x]\npackage = \"npm\"\nname = \"a\"\nversion = \"^1.0.0\"",
            (
                "mcp.x.version",
                4,
                Rule::InvalidValue {
                    expected: "an exact SemVer version",
                },
            ),
        ),
        (
            "workspace in a remote",
            "[mcp.x]\nurl = \"https://h/${WORKSPACE}\"",
            (
                "mcp.x.url",
                2,
                Rule::WorkspaceInRemote { server: "x".into() },
            ),
        ),
        (
            "workspace in a header",
            "[mcp.x]\nurl = \"https://h/mcp\"\nheaders.X-Dir = \"${WORKSPACE}\"",
            (
                "mcp.x.headers.X-Dir",
                3,
                Rule::WorkspaceInRemote { server: "x".into() },
            ),
        ),
        (
            "secret in an argument",
            "[mcp.x]\ncommand = \"/b\"\nargs = [\"{tok}\"]\ninputs.tok = { secret = \"s\" }\n[secrets.s]\nenv = \"S\"",
            (
                "mcp.x.args",
                3,
                Rule::InvalidValue {
                    expected: "a secret input only in env or headers",
                },
            ),
        ),
        (
            "secret in a URL",
            "[mcp.x]\nurl = \"https://h/{tok}\"\ninputs.tok = { secret = \"s\" }\n[secrets.s]\nenv = \"S\"",
            (
                "mcp.x.url",
                2,
                Rule::InvalidValue {
                    expected: "a secret input only in env or headers",
                },
            ),
        ),
        (
            "an input with an invalid source is not also undefined",
            "[mcp.x]\ncommand = \"/b\"\nenv.T = \"{tok}\"\ninputs.tok = { secret = \"Bad Name\" }",
            (
                "mcp.x.inputs.tok.secret",
                4,
                Rule::InvalidValue {
                    expected: "a name of 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit",
                },
            ),
        ),
        (
            "unknown placeholder",
            "[mcp.x]\ncommand = \"/b\"\nargs = [\"{nope}\"]",
            (
                "mcp.x.args",
                3,
                Rule::UndefinedReference {
                    kind: "input",
                    name: "nope".into(),
                },
            ),
        ),
        (
            "undefined configuration",
            "[agents.\"a\"]\nmcp.slack = \"nope\"",
            (
                "agents.\"a\".mcp.slack",
                2,
                Rule::UndefinedReference {
                    kind: "mcp configuration",
                    name: "nope".into(),
                },
            ),
        ),
        (
            "undefined secret",
            "[mcp.x]\ninputs.a = { secret = \"nope\" }",
            (
                "mcp.x.inputs.a",
                2,
                Rule::UndefinedReference {
                    kind: "secret",
                    name: "nope".into(),
                },
            ),
        ),
        (
            "input declaration keys",
            "[mcp.x]\ninputs.t.description = \"d\"",
            ("mcp.x.inputs.t.description", 2, Rule::UnknownKey),
        ),
        (
            "a method beside a replacement",
            "[mcp.x]\ncommand = \"/b\"\nmethod = \"npm\"",
            ("mcp.x.method", 3, Rule::UnknownKey),
        ),
        (
            "a control character in a template",
            "[mcp.x]\ninputs.a = { secret = \"s\", format = \"Bearer {}\\r\\nX-Evil: y\" }\n[secrets.s]\nenv = \"S\"",
            (
                "mcp.x.inputs.a.format",
                2,
                Rule::InvalidValue {
                    expected: "a header value without control characters",
                },
            ),
        ),
        (
            "registry replacement",
            "[mcp.x]\nregistry = \"io.github.a/b\"",
            ("mcp.x.registry", 2, Rule::UnknownKey),
        ),
        (
            "two forms",
            "[mcp.x]\nurl = \"https://h/mcp\"\ncommand = \"/b\"",
            (
                "mcp.x",
                1,
                Rule::InvalidValue {
                    expected: "one of package, url, or command",
                },
            ),
        ),
        (
            "a key of another form",
            "[mcp.x]\ncommand = \"/b\"\ntransport = \"sse\"",
            ("mcp.x.transport", 3, Rule::UnknownKey),
        ),
        (
            "an empty program",
            "[mcp.x]\ncommand = \"\"",
            (
                "mcp.x.command",
                2,
                Rule::InvalidValue {
                    expected: "a program name or path",
                },
            ),
        ),
    ];
    for (row, text, (key, line, rule)) in rows {
        assert_eq!(issues(text), [(key.to_owned(), line, rule)], "{row}");
    }
}
