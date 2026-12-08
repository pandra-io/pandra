//! The MCP values Codex cannot be given: secret variables that collide or that Codex would
//! receive under a name already in use, and a blank secret header.

use std::fmt::Write as _;
use std::fs;

use pandra_protocol::{ErrorCode, ErrorObject, Issue, IssueCode};
use pandra_test_support::{Scenario, assert_secret_absent};

use super::{fixture, host_config, request};
use crate::common::runs::RunFixture;

/// An npm server `name` whose variable `variable` takes its secret input `token`.
pub(super) fn stdio_server(name: &str, variable: &str) -> String {
    package_server("npm", name, variable)
}

/// A server of the package type `kind` (`npm` or `pypi`), as [`stdio_server`] is.
fn package_server(kind: &str, name: &str, variable: &str) -> String {
    format!(
        "\n[mcp-servers.{name}]\npackage = \"{kind}\"\nname = \"{name}-mcp\"\nversion = \"1.0.0\"\nenv.{variable} = \"{{token}}\"\n\n[mcp-servers.{name}.inputs.token]\nsecret = true\nrequired = true\n"
    )
}

/// The configuration that gives each of `servers` (name, secret) its token from the secret,
/// which reads the variable of the secret's name in capitals, and allows it.
pub(super) fn assigned(
    f: &RunFixture,
    servers: &[(&str, &str)],
    allowed: &dyn Fn(&str) -> String,
) -> String {
    let id = f.identity();
    let mut text = format!("[agents.\"{id}\".mcp]\n");
    for (server, _) in servers {
        writeln!(text, "{server} = \"{server}-work\"").expect("a String takes text");
    }
    for (server, secret) in servers {
        write!(
            text,
            "\n[secrets.{secret}]\nenv = \"{}\"\n\n[mcp.{server}-work]\ninputs.token = {{ secret = \"{secret}\" }}\n\n[allowed-servers.\"{id}\".{server}]\ninputs = {{ token = {{ secret = \"{secret}\" }} }}\n{}",
            secret.to_uppercase(),
            allowed(server),
        )
        .expect("a String takes text");
    }
    text
}

pub(super) fn npm_grant(server: &str) -> String {
    format!("method = \"npm:{server}-mcp\"\nargs = []\n")
}

/// The run's refusal, before the harness started.
async fn refused(f: &RunFixture) -> ErrorObject {
    let outcome = f.run(request()).await;
    assert_eq!(outcome.exit_code(), 1, "the run is refused");
    assert_eq!(f.conversations().len(), 0, "the harness started");
    f.last_error()
}

#[tokio::test]
async fn colliding_server_variables_refuse() {
    let values = [("A", "a-7f3a9c"), ("B", "b-7f3a9c"), ("C", "c-7f3a9c")];
    let f = fixture("", &values, &Scenario::codex_headless("ok")).await;

    // Different values under one name.
    f.define(&stdio_server("one", "TOKEN"));
    f.define(&stdio_server("two", "TOKEN"));
    f.configure(&assigned(&f, &[("one", "a"), ("two", "b")], &npm_grant));
    let error = refused(&f).await;
    assert_eq!(error.code, ErrorCode::McpValueUndeliverable, "{error:?}");
    assert!(
        error.message.contains("one") && error.message.contains("two"),
        "{}",
        error.message
    );
    // The step runs the agent on another harness, with the file the run used.
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    let file = f.temp.path().join("config.toml");
    assert_eq!(
        steps,
        [format!(
            "pandra --config-file {} run . --harness HARNESS --prompt ...",
            file.display()
        )]
    );
    assert_secret_absent(&f.data_dir(), "a-7f3a9c");
    assert_secret_absent(&f.data_dir(), "b-7f3a9c");
}

/// A server's secret variable that Codex would receive under a name already in use: Codex's
/// own variable, a Pandra name, a credential the run removes, a variable npm's `node` reads
/// (which a pypi server may set for itself but which would reach the harness's launcher), one
/// Codex hands every server, one a host model provider reads its key from, and one the run's
/// configuration sets. Each is refused by the preflight, before anything is written. (A
/// package's `HTTPS_PROXY` is refused before that, as any runner's configuration.)
#[tokio::test]
async fn names_in_use_refuse_before_anything_is_written() {
    let values = [("C", "c-7f3a9c")];
    let corp = "[model_providers.corp]\nname = \"Corp\"\nbase_url = \"https://llm.corp.example/v1\"\nenv_key = \"CORP_TOKEN\"\n";
    let rows: [(&str, &str, &str, &str); 7] = [
        ("npm", "CODEX_HOME", "", ""),
        ("npm", "PANDRA_X", "", ""),
        ("npm", "OPENAI_API_KEY", "", ""),
        ("pypi", "NODE_OPTIONS", "", ""),
        ("npm", "LANG", "", ""),
        ("npm", "CORP_TOKEN", "", corp),
        (
            "npm",
            "GITHUB_TOKEN",
            "[harnesses.codex.env]\nGITHUB_TOKEN = \"configured\"\n\n",
            "",
        ),
    ];
    for (kind, variable, config, host) in rows {
        let f = fixture("", &values, &Scenario::codex_headless("ok")).await;
        if !host.is_empty() {
            host_config(&f, host);
        }
        f.define(&package_server(kind, "one", variable));
        let grant = |server: &str| format!("method = \"{kind}:{server}-mcp\"\nargs = []\n");
        f.configure(&format!(
            "{config}{}",
            assigned(&f, &[("one", "c")], &grant)
        ));

        let error = refused(&f).await;

        assert_eq!(
            error.code,
            ErrorCode::PreflightFailed,
            "{variable}: {error:?}"
        );
        let issue = error
            .issues
            .iter()
            .find(|issue| issue.code == IssueCode::McpValueUndeliverable)
            .unwrap_or_else(|| panic!("{variable}: {error:?}"));
        assert!(issue.message.contains(variable), "{}", issue.message);
        let sessions = f.sessions().list().expect("list the sessions");
        assert!(sessions.is_empty(), "{variable}: a session was recorded");
        let workspaces = f.data_dir().join("workspaces");
        assert!(
            fs::read_dir(&workspaces).map_or(true, |mut dir| dir.next().is_none()),
            "{variable}: a workspace was made"
        );
    }
}

#[tokio::test]
async fn one_value_under_one_name_reaches_both_servers() {
    let f = fixture(
        "",
        &[("A", "same-7f3a9c"), ("B", "same-7f3a9c")],
        &Scenario::codex_with_servers("ok", &["one", "two"]),
    )
    .await;
    f.define(&stdio_server("one", "TOKEN"));
    f.define(&stdio_server("two", "TOKEN"));
    f.configure(&assigned(&f, &[("one", "a"), ("two", "b")], &npm_grant));

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    assert_eq!(f.warnings(), Vec::<Issue>::new(), "both servers connected");
    let [start] = f.conversations().try_into().expect("one start");
    assert_eq!(
        start.env.get("TOKEN").map(String::as_str),
        Some("same-7f3a9c")
    );
    assert_secret_absent(&f.data_dir(), "same-7f3a9c");
    assert!(
        !start.env.keys().any(|name| name.starts_with("PANDRA_MCP_")),
        "{:?}",
        start.env.keys()
    );
}

#[tokio::test]
async fn a_blank_secret_header_refuses() {
    let remote = "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n";
    let grant = |_: &str| "url = \"https://search.example.com/mcp\"\n".to_owned();
    for proxy in ["", "[harnesses.codex]\nsecret-proxy = false\n\n"] {
        let f = fixture("", &[("S", "  ")], &Scenario::codex_headless("ok")).await;
        f.define(remote);
        f.configure(&format!(
            "{proxy}{}",
            assigned(&f, &[("search", "s")], &grant)
        ));
        let error = refused(&f).await;
        assert_eq!(
            error.code,
            ErrorCode::McpValueUndeliverable,
            "{proxy}: {error:?}"
        );
        assert!(
            error.message.contains("search") && error.message.contains("Authorization"),
            "{}",
            error.message
        );
    }

    let scenario = Scenario::codex_with_servers("ok", &["search"]);
    let f = fixture("", &[("S", "x")], &scenario).await;
    f.define(remote);
    f.configure(&assigned(&f, &[("search", "s")], &grant));
    let outcome = f.run(request()).await;
    f.assert_ok(&outcome);
    assert_eq!(f.warnings(), Vec::<Issue>::new(), "the server connected");
}

/// A local server that did not connect on Codex, a package server or a `command` replacement,
/// says it gets only a baseline of variables.
#[tokio::test]
async fn a_local_server_that_did_not_connect_on_codex_names_the_baseline() {
    let f = fixture(
        "",
        &[("A", "one-7f3a9c")],
        &Scenario::codex_with_server_statuses("ok", &[("one", "failed"), ("two", "failed")]),
    )
    .await;
    f.define(&stdio_server("one", "ONE_TOKEN"));
    f.define("\n[mcp-servers.two]\npackage = \"npm\"\nname = \"two-mcp\"\nversion = \"1.0.0\"\n");
    let program = f.temp.path().join("two-server");
    fs::write(&program, "#!/bin/sh\nexit 0\n").expect("write the program");
    let mut mode = fs::metadata(&program).expect("the program").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
    fs::set_permissions(&program, mode).expect("make it executable");
    let program = program.display().to_string();
    let id = f.identity();
    // `two` joins the agent's assignments, which `assigned` opens with `one`.
    let assignments = assigned(&f, &[("one", "a")], &npm_grant).replacen(
        "one = \"one-work\"\n",
        "one = \"one-work\"\ntwo = \"two-dev\"\n",
        1,
    );
    f.configure(&format!(
        "{assignments}\n[mcp.two-dev]\ncommand = \"{program}\"\n\n[allowed-servers.\"{id}\".two]\nmethod = \"command:{program}\"\nargs = []\n"
    ));

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let warnings: Vec<String> = f
        .warnings()
        .into_iter()
        .map(|issue| issue.message)
        .collect();
    assert_eq!(
        warnings,
        ["one", "two"].map(|name| format!(
            "MCP server \"{name}\" of {id} did not connect (Codex reported: failed); a local server gets only a baseline of environment variables, not your shell's; continuing without it."
        ))
    );
}
