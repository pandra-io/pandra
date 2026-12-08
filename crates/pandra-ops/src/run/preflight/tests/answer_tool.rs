//! The preflight of a run whose output schema Pandra's answer tool answers, and the server
//! names reserved for that tool.

use super::*;

/// A harness without structured answers of its own takes a schema given as a value, as a
/// quest's step gives it, with a keyword Claude Code's own structured answers cannot enforce,
/// since the answer tool checks it.
#[tokio::test]
async fn a_harness_with_the_answer_tool_takes_any_schema() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).expect("create the harness directory");
    HarnessFixture::install_as(&bin, "pi", &Scenario::pi_answer("done"));
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let mut options = request("./");
    options.harness = Some(HarnessKind::Pi);
    options.options.permission = Some(PermissionMode::Bypass);
    options.output_schema = Some(OutputSchemaSource::Value(
        json!({"type": "object", "properties": {"day": {"type": "string", "format": "date"}}}),
    ));

    preflight(&cx, &options, &run_id(), &session_id())
        .await
        .expect("the preflight passes");
}

/// A stored package built by another tool may name a server as Pandra's answer tool is named:
/// the preflight's server plan refuses it, naming the server, and offers no rerun of the package
/// after its approval.
#[tokio::test]
async fn a_stored_package_s_reserved_server_name_is_refused() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let built = crate::build_project(&cx, &project_dir(&temp), LockfileMode::Frozen)
        .await
        .expect("build");
    let mut manifest = built.package.manifest().clone();
    let body = Map::from_iter([
        ("type".to_owned(), json!("streamable-http")),
        ("url".to_owned(), json!("https://mcp.example.com/mcp")),
    ]);
    let id = MethodId::for_body(&MethodBody::Remote(body.clone())).expect("an ID");
    manifest.mcp_servers.insert(
        "pandra-answer-x".parse().expect("a server name"),
        McpServer {
            bundle: None,
            methods: vec![Method {
                id: id.clone(),
                body: MethodBody::Remote(body),
            }],
            default: id,
            registry: None,
            required: false,
        },
    );
    load_manifest(&temp, &cx, &manifest).await;

    let error = failure(&cx, &request("reviewer")).await;

    let reserved: Vec<_> = error
        .issues
        .iter()
        .filter(|issue| issue.code == IssueCode::McpServerNameReserved)
        .map(|issue| issue.details.clone())
        .collect();
    assert_eq!(reserved, [Some(json!({"server": "pandra-answer-x"}))]);
    // Approving the package changes no name, so no step runs it again.
    let steps = commands(&error);
    assert!(
        steps.iter().all(|step| !step.starts_with("pandra run")),
        "{steps:?}"
    );
}
