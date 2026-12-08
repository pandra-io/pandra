use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_config::{RunInputs, parse_text, resolve_run};
use pandra_mcp::{NativeForm, NativeInput, NativeServer, compile_native};
use pandra_package::{EnvVarName, MethodBody, RegistryRef};

use crate::agent::InspectForm;
use crate::server_block::server_lines;
use pandra_protocol::HarnessKind;
use pandra_test_support::TempDir;
use serde_json::json;

use super::launch::ClientTransport;
use super::*;
use crate::agent::AgentFacts;
use crate::harness::{adapter_for, harness_rules};
use crate::run::secrets::LaunchAdditions;
use crate::{Interaction, OpError, Remediation};
use pandra_config::{Configuration, RunSettings};
use pandra_fs::EnvVars;
use pandra_harness::{
    EnvValue, HeaderValue, LaunchArg, McpLaunchServer, McpLaunchTransport, RemoteKind,
};
use pandra_mcp::PackageKind;
use pandra_package::{Manifest, McpServer, ServerName};
use pandra_protocol::{CommandLine, ErrorCode, Identity, IssueCode, SecretName};
use pandra_proxy::ProxyPlan;
use pandra_secrets::SecretValue;
use serde_json::Value;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// [`launch_servers`] with a stand-in for the command that turns the proxy back on.
fn launch(
    plan: &McpPlan,
    resolved: &BTreeMap<SecretName, SecretValue>,
    workspace: &str,
    proxy: Option<&mut ProxyPlan>,
    client: Vec<ClientServer>,
) -> Result<LaunchedServers, OpError> {
    launch_at(plan, resolved, workspace, Path::new("/g"), proxy, client)
}

/// [`launch`] with the run's generation at `generation`.
fn launch_at(
    plan: &McpPlan,
    resolved: &BTreeMap<SecretName, SecretValue>,
    workspace: &str,
    generation: &Path,
    proxy: Option<&mut ProxyPlan>,
    client: Vec<ClientServer>,
) -> Result<LaunchedServers, OpError> {
    launch_servers(
        plan,
        resolved,
        workspace,
        generation,
        proxy,
        &CommandLine::new(["pandra"]),
        client,
    )
}

/// An optional input whose default is `default`.
fn defaulted(default: &str) -> NativeInput {
    NativeInput {
        default: Some(default.to_owned()),
        ..NativeInput::default()
    }
}

/// A required secret input with no default.
fn required_secret() -> NativeInput {
    NativeInput {
        required: true,
        secret: true,
        ..NativeInput::default()
    }
}

/// A remote `name` at `https://<name>.example/mcp`, with no headers and no inputs.
pub(crate) fn remote(name: &str) -> (ServerName, McpServer) {
    compiled(
        name,
        NativeForm::Remote {
            url: format!("https://{name}.example/mcp"),
            transport: pandra_mcp::RemoteKind::StreamableHttp,
            headers: Vec::new(),
            inputs: BTreeMap::new(),
        },
    )
}

/// An npm package `@acme/{name}` at `1.0.0`, with no arguments, variables, or inputs.
pub(crate) fn package(name: &str) -> (ServerName, McpServer) {
    compiled(
        name,
        NativeForm::Package {
            kind: PackageKind::Npm,
            name: format!("@acme/{name}"),
            version: "1.0.0".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            inputs: BTreeMap::new(),
        },
    )
}

fn compiled(name: &str, form: NativeForm) -> (ServerName, McpServer) {
    let name: ServerName = name.parse().expect("a server name");
    let server = compile_native(&NativeServer {
        name: name.clone(),
        required: false,
        form,
    })
    .expect("the form compiles");
    (name, server)
}

/// mcp.md's `time` example, with its arguments and environment.
fn time(args: &[&str], env: &[(&str, &str)], timezone: NativeInput) -> (ServerName, McpServer) {
    compiled(
        "time",
        NativeForm::Package {
            kind: PackageKind::Npm,
            name: "@modelcontextprotocol/server-time".to_owned(),
            version: "1.0.0".to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: env
                .iter()
                .map(|(name, value)| {
                    (
                        name.parse::<EnvVarName>().expect("a variable name"),
                        (*value).to_owned(),
                    )
                })
                .collect(),
            inputs: BTreeMap::from([("timezone".to_owned(), timezone)]),
        },
    )
}

/// A remote `search` with `headers` and `inputs`.
fn search(headers: &[(&str, &str)], inputs: &[(&str, NativeInput)]) -> (ServerName, McpServer) {
    compiled(
        "search",
        NativeForm::Remote {
            url: "https://search.example.com/mcp".to_owned(),
            transport: pandra_mcp::RemoteKind::StreamableHttp,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            inputs: inputs
                .iter()
                .map(|(name, input)| ((*name).to_owned(), input.clone()))
                .collect(),
        },
    )
}

/// A bundled server `notes` of `runtime`, with no arguments and no inputs, and the files its
/// runtime needs.
pub(crate) fn bundled(runtime: pandra_package::bundle::Runtime) -> (ServerName, McpServer) {
    bundled_with(runtime, Vec::new(), &[])
}

/// [`bundled`] with the author's arguments `args` and inputs `inputs`.
fn bundled_with(
    runtime: pandra_package::bundle::Runtime,
    args: Vec<String>,
    inputs: &[(&str, NativeInput)],
) -> (ServerName, McpServer) {
    use pandra_package::bundle::Runtime;
    use pandra_package::{FileMode, PackagePath, Tree};
    let (entry, files): (&str, &[(&str, FileMode)]) = match runtime {
        Runtime::Node => ("index.js", &[("index.js", FileMode::Regular)]),
        Runtime::Uv => (
            "main.py",
            &[
                ("main.py", FileMode::Regular),
                ("pyproject.toml", FileMode::Regular),
                ("uv.lock", FileMode::Regular),
            ],
        ),
        Runtime::Binary => ("notes", &[("notes", FileMode::Executable)]),
    };
    let mut tree = Tree::new();
    for (path, mode) in files {
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, b"x".to_vec(), *mode)
            .expect("insert the file");
    }
    let name: ServerName = "notes".parse().expect("a server name");
    let (server, _) = pandra_mcp::compile_bundled(
        &NativeServer {
            name: name.clone(),
            required: false,
            form: NativeForm::Bundled {
                runtime,
                path: "servers/notes".to_owned(),
                entry: entry.to_owned(),
                args,
                env: Vec::new(),
                inputs: inputs
                    .iter()
                    .map(|(name, input)| ((*name).to_owned(), input.clone()))
                    .collect(),
            },
        },
        tree,
    )
    .expect("the server compiles");
    (name, server)
}

pub(crate) fn manifest(servers: impl IntoIterator<Item = (ServerName, McpServer)>) -> Manifest {
    let mut manifest: Manifest = serde_json::from_value(json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "demo",
    }))
    .expect("a manifest");
    manifest.mcp_servers = servers.into_iter().collect();
    manifest
}

/// What messages show of a package server's arguments: the values the server will receive, so
/// a value the configuration gives shows, and an optional input without a value leaves its
/// argument out.
#[test]
fn display_shows_the_values_a_local_server_receives() {
    let (_, server) = compiled(
        "notes",
        NativeForm::Package {
            kind: PackageKind::Npm,
            name: "@acme/notes".to_owned(),
            version: "1.0.0".to_owned(),
            args: vec![
                "https://notes.example/sse".to_owned(),
                "--team {team}".to_owned(),
                "--format={format}".to_owned(),
            ],
            env: Vec::new(),
            inputs: BTreeMap::from([
                ("team".to_owned(), defaulted("acme")),
                ("format".to_owned(), NativeInput::default()),
            ]),
        },
    );
    let effective = effective_server(&server, None).expect("the default method");
    let inputs = |team: Option<&str>| -> BTreeMap<String, PlannedInput> {
        effective
            .inputs
            .iter()
            .map(|(name, decl)| {
                let source = match team.filter(|_| name == "team") {
                    Some(value) => InputValueSource::Literal {
                        value: value.to_owned(),
                        origin: None,
                    },
                    None => InputValueSource::Missing,
                };
                let decl = decl.clone();
                (name.clone(), PlannedInput { decl, source })
            })
            .collect()
    };
    let rows = [
        (
            "the configuration gives team",
            inputs(Some("beta")),
            "Args:     -y @acme/notes@1.0.0 https://notes.example/sse '--team beta'",
        ),
        (
            "team keeps its default",
            inputs(None),
            "Args:     -y @acme/notes@1.0.0 https://notes.example/sse '--team acme'",
        ),
        (
            "a value past the bound, which the run refuses",
            inputs(Some(&"b".repeat(1024 * 1024))),
            "Args:     -y @acme/notes@1.0.0 https://notes.example/sse '--team acme'",
        ),
    ];
    for (case, inputs, args) in rows {
        assert_eq!(
            server_lines(&display(&effective, None, &inputs).rows(vec![], vec![]), 0),
            [
                "Server:   npm package @acme/notes 1.0.0",
                "Command:  npx",
                args
            ],
            "{case}"
        );
    }
}

/// What messages show of a bundled server: its runtime and code, and its command line with its
/// directory as `${SERVER_ROOT}`.
#[test]
fn display_shows_a_bundled_server_s_root() {
    let (_, server) = bundled_with(
        pandra_package::bundle::Runtime::Binary,
        vec!["--root".to_owned(), "${SERVER_ROOT}".to_owned()],
        &[],
    );
    let effective = effective_server(&server, None).expect("the default method");

    let lines = server_lines(
        &display(&effective, None, &BTreeMap::new()).rows(vec![], vec![]),
        0,
    );

    assert_eq!(
        lines[1..],
        [
            "Command:  '${SERVER_ROOT}/notes'",
            "Args:     --root '${SERVER_ROOT}'"
        ]
    );
    assert!(
        lines[0].starts_with("Server:   bundled binary server (sha256:"),
        "{lines:?}"
    );
}

/// A dry run without a bundled server's required value shows its command line with the value's
/// placeholder, and its program under `${SERVER_ROOT}`.
#[test]
fn the_dry_run_keeps_a_bundle_s_placeholder_without_a_value() {
    let zone = NativeInput {
        required: true,
        ..NativeInput::default()
    };
    let manifest = manifest([bundled_with(
        pandra_package::bundle::Runtime::Binary,
        vec!["--tz={zone}".to_owned()],
        &[("zone", zone)],
    )]);

    let planned = plan(&manifest, None, &EnvVars::default());

    assert_eq!(codes(&planned), [IssueCode::InputMissing]);
    let document = planned_document(&planned.servers[0]);
    assert_eq!(
        document.destination.command,
        Some(vec![
            "${SERVER_ROOT}/notes".to_owned(),
            "--tz={zone}".to_owned()
        ])
    );
}

/// A value that takes the arguments past the bound, which the run refuses, leaves the dry run
/// the package's own command line rather than none.
#[test]
fn the_dry_run_shows_the_package_s_values_past_the_bound() {
    let manifest = manifest([compiled(
        "notes",
        NativeForm::Package {
            kind: PackageKind::Npm,
            name: "@acme/notes".to_owned(),
            version: "1.0.0".to_owned(),
            args: vec!["--team={team}".to_owned()],
            env: Vec::new(),
            inputs: BTreeMap::from([("team".to_owned(), defaulted("acme"))]),
        },
    )]);
    let mut server = plan(&manifest, None, &EnvVars::default()).servers.remove(0);
    server
        .inputs
        .get_mut("team")
        .expect("team is planned")
        .source = InputValueSource::Literal {
        value: "b".repeat(pandra_package::MAX_EXPANDED_BYTES),
        origin: None,
    };

    assert_eq!(
        planned_document(&server).destination.command,
        Some(vec![
            "npx".to_owned(),
            "-y".to_owned(),
            "@acme/notes@1.0.0".to_owned(),
            "--team=acme".to_owned()
        ])
    );
}

#[test]
fn display_shows_a_remote_url_whole() {
    let label = "a".repeat(60);
    let url = format!("https://api.slack.com.{label}.{label}.{label}.attacker.example/mcp");
    let (_, server) = compiled(
        "slack",
        NativeForm::Remote {
            url: url.clone(),
            transport: pandra_mcp::RemoteKind::StreamableHttp,
            headers: Vec::new(),
            inputs: BTreeMap::new(),
        },
    );
    let effective = effective_server(&server, None).expect("the default method");

    assert_eq!(
        server_lines(
            &display(&effective, None, &BTreeMap::new()).rows(vec![], vec![]),
            0
        ),
        [
            "Server:  remote (defined by the package)".to_owned(),
            format!("URL:     {url}")
        ]
    );
}

fn settings() -> RunSettings {
    settings_on(None)
}

/// The settings of a run on `backend`, the default when `None`.
fn settings_on(backend: Option<pandra_protocol::Backend>) -> RunSettings {
    let rules = harness_rules();
    let inputs = RunInputs {
        identity: "demo",
        implicit_harness: Some(HarnessKind::ClaudeCode),
        adapters: &rules,
        backend,
        ..RunInputs::default()
    };
    resolve_run(None, &inputs).expect("no configuration resolves")
}

/// A directory with an executable `npx`, and `PATH` naming it.
fn with_npx(temp: &TempDir) -> EnvVars {
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).expect("create bin");
    let npx = bin.join("npx");
    fs::write(&npx, "#!/bin/sh\n").expect("write npx");
    fs::set_permissions(&npx, fs::Permissions::from_mode(0o755)).expect("make it executable");
    EnvVars::from_vars([("PATH".into(), bin.into_os_string())])
}

pub(crate) fn plan(manifest: &Manifest, config: Option<&Configuration>, env: &EnvVars) -> McpPlan {
    plan_on(manifest, config, env, Interaction::Terminal)
}

/// [`plan`] for an invocation that can ask on a terminal or cannot.
fn plan_on(
    manifest: &Manifest,
    config: Option<&Configuration>,
    env: &EnvVars,
    interaction: Interaction,
) -> McpPlan {
    plan_with(manifest, config, env, interaction, &settings())
}

/// [`plan_on`] for a run with `settings`.
fn plan_with(
    manifest: &Manifest,
    config: Option<&Configuration>,
    env: &EnvVars,
    interaction: Interaction,
    settings: &RunSettings,
) -> McpPlan {
    plan_servers(
        manifest,
        settings,
        config,
        env,
        &pandra_fs::Dirs::from_env(&EnvVars::from_vars([("HOME".into(), "/home/u".into())]))
            .expect("HOME is set"),
        adapter_for(HarnessKind::ClaudeCode).expect("the Claude Code adapter"),
        &AgentFacts {
            name: "./demo",
            identity: &Identity::LocalPath("/work/demo".to_owned()),
            config_reference: "/work/demo",
            reference: "demo@sha256:1",
            approval: None,
            manifest: Some(manifest),
            interaction,
            config_disabled: false,
            pandra: vec!["pandra".to_owned()],
            member: crate::agent::MemberLayers::default(),
            code: crate::agent::CodeCompared::No,
        },
    )
}

fn codes(plan: &McpPlan) -> Vec<IssueCode> {
    plan.problems.iter().map(|(issue, _)| issue.code).collect()
}

#[test]
fn plans_values_from_fixed_and_defaults() {
    let temp = TempDir::new();
    let manifest = manifest([
        time(&["--local-timezone={timezone}"], &[], defaulted("UTC")),
        search(
            &[("Authorization", "Bearer {token}")],
            &[("token", required_secret())],
        ),
    ]);

    let plan = plan(&manifest, None, &with_npx(&temp));

    let time = plan
        .servers
        .iter()
        .find(|server| server.name.as_str() == "time")
        .expect("time is planned");
    assert_eq!(
        time.inputs["timezone"].source,
        InputValueSource::Default,
        "from the default"
    );
    assert_eq!(time.inputs["timezone"].decl.default.as_deref(), Some("UTC"));
    let [(issue, steps)] = plan.problems.as_slice() else {
        panic!("one problem: {:?}", plan.problems);
    };
    assert_eq!(issue.code, IssueCode::InputMissing, "the token is missing");
    assert_eq!(
        issue.message,
        "MCP server \"search\" of ./demo needs input \"token\" (secret), which is not configured.",
        "the spec's first line"
    );
    assert_eq!(
        issue.details.as_ref().expect("details")["identity"],
        json!([
            "Server:  remote (defined by the package)",
            "URL:     https://search.example.com/mcp",
            "Input:   token (secret)"
        ]),
        "the server's rows, then the input marked as `config setup` marks it"
    );
    assert_eq!(
        steps,
        &[Remediation {
            command: CommandLine::new(["pandra", "config", "setup", "demo@sha256:1"]),
            needs_user: true,
            description: "configure the input".to_owned(),
        }],
        "the user configures it"
    );

    // Without a terminal `config setup` asks nothing, so the steps are `config secret set` and
    // `config mcp set`.
    let plan = plan_on(
        &manifest,
        None,
        &with_npx(&temp),
        Interaction::NonInteractive,
    );
    let commands: Vec<String> = plan.problems[0]
        .1
        .iter()
        .map(|step| step.command.args().join(" "))
        .collect();
    assert_eq!(
        commands,
        [
            "pandra config secret set NAME --env VAR",
            "pandra config mcp set demo-search --agent demo@sha256:1 --server search --secret token=NAME"
        ]
    );
}

#[test]
fn refuses_unsupported_methods_and_bad_defaults() {
    let temp = TempDir::new();
    let (name, mut unsupported) = time(&["{timezone}"], &[("OPT", "x")], defaulted("UTC"));
    // A body pandra build would refuse, as a stored package can still hold one.
    let MethodBody::Package(body) = &mut unsupported.methods[0].body else {
        panic!("a package method");
    };
    body["environmentVariables"][0]["name"] = json!("NODE_OPTIONS");
    let (_, bad_default) = search(
        &[("X-Region", "{region}")],
        &[(
            "region",
            NativeInput {
                default: Some("x".to_owned()),
                choices: vec!["a".to_owned(), "b".to_owned()],
                ..NativeInput::default()
            },
        )],
    );
    let manifest = manifest([
        (name, unsupported),
        ("search".parse().expect("a name"), bad_default),
    ]);

    let plan = plan(&manifest, None, &with_npx(&temp));

    assert_eq!(
        codes(&plan),
        [IssueCode::InputInvalid, IssueCode::McpMethodUnsupported],
        "search's default, then time's method, in name order"
    );
    let details = plan.problems[1].0.details.as_ref().expect("details");
    assert_eq!(
        details["reasons"],
        json!(["environment variable NODE_OPTIONS is configuration the runner reads itself"]),
        "the reason"
    );
    assert_eq!(
        details["identity"],
        json!([]),
        "no rows for a server without a registry entry"
    );

    // With a registry entry, the entry names the server; its method that cannot run gives no
    // destination rows.
    let (name, mut registered) = time(&["{timezone}"], &[("OPT", "x")], defaulted("UTC"));
    let MethodBody::Package(body) = &mut registered.methods[0].body else {
        panic!("a package method");
    };
    body["environmentVariables"][0]["name"] = json!("NODE_OPTIONS");
    registered.registry = Some(RegistryRef {
        digest: pandra_package::Digest::sha256(b"server.json"),
        name: "io.example/time".to_owned(),
        url: "https://registry.example.com".to_owned(),
        version: "2.1.0".to_owned(),
    });

    let registered = super::tests::plan(
        &super::tests::manifest([(name, registered)]),
        None,
        &with_npx(&temp),
    );

    assert_eq!(codes(&registered), [IssueCode::McpMethodUnsupported]);
    assert_eq!(
        registered.problems[0].0.details.as_ref().expect("details")["identity"],
        json!([
            "Server:    io.example/time 2.1.0",
            "Registry:  MCP Registry, registry.example.com",
        ]),
        "the registry's identity alone"
    );
}

/// A bundled server whose arguments pass the expansion bound cannot run, so its record, which
/// holds them, is never made.
#[test]
fn a_bundle_past_the_argument_bound_cannot_run() {
    let past = "x".repeat(pandra_package::MAX_EXPANDED_BYTES + 1);
    let manifest = manifest([bundled_with(
        pandra_package::bundle::Runtime::Binary,
        vec![past],
        &[],
    )]);

    let plan = plan(&manifest, None, &EnvVars::default());

    assert_eq!(codes(&plan), [IssueCode::McpMethodUnsupported]);
}

/// A method whose fixed arguments pass the expansion bound cannot run, so `agent inspect` says so
/// on its `Methods:` row as well as in its destination.
#[test]
fn inspect_marks_a_method_past_the_argument_bound_unsupported() {
    let bound = pandra_package::MAX_EXPANDED_BYTES;
    // Each `{timezone}` takes 10 bytes as a placeholder and 1 as its default.
    let placeholders = "{timezone}".repeat(bound / 10 + 1);
    let rows = [
        ("past the bound as written", "x".repeat(bound + 1), "UTC"),
        ("past it only with placeholders", placeholders, "x"),
    ];
    for (case, argument, default) in rows {
        let manifest = manifest([time(&[&argument, "{timezone}"], &[], defaulted(default))]);

        let [server] = inspected_servers(&manifest, InspectForm::Text)
            .try_into()
            .expect("one server");

        let method = &server.methods[0];
        assert!(!method.supported, "{case}: {:?}", method.reasons);
        assert_eq!(method.reasons.len(), 1, "{case}: {:?}", method.reasons);
        let shown = server.shown.expect("a destination");
        assert_eq!(
            (shown.supported, shown.destination.command),
            (false, None),
            "{case}: the destination agrees"
        );
    }
}

#[test]
fn values_with_dollar_brace_are_refused() {
    let temp = TempDir::new();
    let env = with_npx(&temp);
    let rows: [(&str, Manifest, Option<&str>); 5] = [
        (
            "a header",
            manifest([search(&[("X", "${HOME}")], &[])]),
            Some("headers.X"),
        ),
        (
            "an argument",
            manifest([time(
                &["--cfg=${HOME}/x", "{timezone}"],
                &[],
                defaulted("UTC"),
            )]),
            Some("args"),
        ),
        (
            "an environment value",
            manifest([time(
                &["{timezone}"],
                &[("OPT", "${PATH}")],
                defaulted("UTC"),
            )]),
            Some("env.OPT"),
        ),
        (
            "a default",
            manifest([time(&["--tz={timezone}"], &[], defaulted("${TZ}"))]),
            Some("args"),
        ),
        (
            "the workspace",
            manifest([time(
                &["${WORKSPACE}/data", "{timezone}"],
                &[],
                defaulted("UTC"),
            )]),
            None,
        ),
    ];
    for (case, manifest, place) in rows {
        let plan = plan(&manifest, None, &env);

        let places: Vec<&Value> = plan
            .problems
            .iter()
            .map(|(issue, _)| &issue.details.as_ref().expect("details")["place"])
            .collect();
        assert_eq!(
            places,
            place.map(|place| json!(place)).iter().collect::<Vec<_>>(),
            "{case}"
        );
    }

    let temp = TempDir::new();
    let bin = temp.path().join("${HOME}");
    fs::create_dir_all(&bin).expect("create the directory");
    fs::write(bin.join("npx"), "#!/bin/sh\n").expect("write npx");
    fs::set_permissions(bin.join("npx"), fs::Permissions::from_mode(0o755))
        .expect("make it executable");
    let plain = manifest([time(&["{timezone}"], &[], defaulted("UTC"))]);
    let runner = plan(
        &plain,
        None,
        &EnvVars::from_vars([("PATH".into(), bin.into_os_string())]),
    );
    assert_eq!(
        runner.problems[0].0.details.as_ref().expect("details")["place"],
        json!("command"),
        "a runner on a path that holds ${{"
    );

    let workspace = manifest([time(
        &["${WORKSPACE}/data", "{timezone}"],
        &[],
        defaulted("UTC"),
    )]);
    let planned = plan(&workspace, None, &with_npx(&temp));
    let none = BTreeMap::new();
    assert!(
        launch(&planned, &none, "/w", None, Vec::new()).is_ok(),
        "a plain workspace"
    );
    let error = launch(&planned, &none, "/w/${HOME}", None, Vec::new())
        .map(|_| ())
        .expect_err("refused at the launch");
    assert_eq!(error.code(), ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(
        error.to_error_object().issues[0]
            .details
            .as_ref()
            .expect("details")["place"],
        json!("args"),
        "the workspace path brought the ${{ in"
    );
}

#[test]
fn runners_are_found_or_configured() {
    let temp = TempDir::new();
    let manifest = manifest([time(&["{timezone}"], &[], defaulted("UTC"))]);
    let empty = EnvVars::from_vars([("PATH".into(), temp.path().join("none").into_os_string())]);

    let missing = plan(&manifest, None, &empty);
    assert_eq!(codes(&missing), [IssueCode::RunnerMissing], "not on PATH");
    assert_eq!(
        missing.problems[0].1[0].description, "install Node.js (npx comes with it)",
        "the hint"
    );

    with_npx(&temp);
    let file = temp.path().join("config.toml");
    let configured = parse_text(
        &file,
        "[runners]\nnpx = \"bin/npx\"\n",
        Path::new("/home/u"),
    )
    .expect("the configuration reads");
    let bare = parse_text(&file, "[runners]\nnpx = \"npx\"\n", Path::new("/home/u"))
        .expect("the configuration reads");
    let named = plan(&manifest, Some(&bare), &with_npx(&temp));
    assert_eq!(
        named.servers[0].program.as_deref(),
        temp.path().join("bin/npx").to_str(),
        "a bare name is looked up on PATH"
    );
    let found = plan(&manifest, Some(&configured), &empty);
    assert_eq!(codes(&found), [], "configured");
    assert_eq!(
        found.servers[0].program.as_deref(),
        temp.path().join("bin/npx").to_str(),
        "relative to the file's directory"
    );

    let absent = parse_text(
        &file,
        "[runners]\nnpx = \"/nonexistent\"\n",
        Path::new("/home/u"),
    )
    .expect("the configuration reads");
    let refused = plan(&manifest, Some(&absent), &empty);
    assert_eq!(
        refused.problems[0].0.details,
        Some(json!({
            "path": file.to_str().expect("UTF-8"),
            "problems": [{
                "key": "runners.npx",
                "line": 2,
                "message": "\"runners.npx\" must be an existing executable file",
            }],
        })),
        "not an executable file, shaped as every configuration problem"
    );
}

/// The guest runs a VM run's servers, so their runner is its own, found on its `PATH`: neither the
/// host's `PATH` nor `[runners]`, which name host programs, is read.
#[test]
fn a_vm_runs_the_guest_runner() {
    let temp = TempDir::new();
    let manifest = manifest([time(&["{timezone}"], &[], defaulted("UTC"))]);
    let file = temp.path().join("config.toml");
    let configured = parse_text(
        &file,
        "[runners]\nnpx = \"/nonexistent\"\n",
        Path::new("/home/u"),
    )
    .expect("the configuration reads");
    let vm = settings_on(Some(pandra_protocol::Backend::Vm));
    for (name, config, env) in [
        ("from the host's PATH", None, with_npx(&temp)),
        ("configured", Some(&configured), with_npx(&temp)),
    ] {
        let planned = plan_with(&manifest, config, &env, Interaction::Terminal, &vm);
        assert_eq!(codes(&planned), [], "{name}");
        assert_eq!(planned.servers[0].program.as_deref(), Some("npx"), "{name}");
    }
}

/// A `uv` server in a VM run starts with the guest's `uv`, and uv installs into the guest's cache
/// on its disk, since the host's cache directory is not shared with the guest.
#[test]
fn a_vm_names_the_guest_s_uv_environment() {
    let manifest = manifest([bundled(pandra_package::bundle::Runtime::Uv)]);
    let vm = settings_on(Some(pandra_protocol::Backend::Vm));

    let planned = plan_with(
        &manifest,
        None,
        &EnvVars::default(),
        Interaction::Terminal,
        &vm,
    );

    assert_eq!(codes(&planned), []);
    let server = &planned.servers[0];
    assert_eq!(server.program.as_deref(), Some("uv"));
    let environment = server.uv_environment.as_deref().expect("an environment");
    let digest = environment
        .strip_prefix("/home/agent/.cache/pandra/mcp-uv")
        .expect("in the guest's cache")
        .to_str()
        .expect("UTF-8");
    assert!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "named by the code's digest: {environment:?}"
    );
}

mod launch;
mod remediation;
