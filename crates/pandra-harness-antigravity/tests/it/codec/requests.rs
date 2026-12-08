//! The permission requests the codec allows itself, relays, or withdraws.

use super::*;

/// Whether the codec relays a permission request for `tool`, rather than allowing it itself, in
/// a headless run in `auto` unless `start` says otherwise.
fn relays(start: AcpStart, tool: &str) -> bool {
    let (_, _, mut codec) = started(start, &opened(None), &BTreeMap::new());
    let mut io = CodecIo::default();
    codec.submit(&submission(), "go", &mut io).expect("ready");
    io.take_lines();
    let request = json!({"jsonrpc": "2.0", "id": "1", "method": "session/request_permission", "params": {
        "sessionId": "s",
        "toolCall": {"toolCallId": "c1", "name": tool, "title": tool, "status": "pending"},
        "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}, {"optionId": "deny", "name": "Deny", "kind": "reject_once"}],
    }});
    codec
        .receive(&serde_json::to_vec(&request).expect("JSON"), &mut io)
        .expect("the request is read");
    let lines: Vec<Value> = io.take_lines().iter().map(|line| parse(line)).collect();
    let events = io.take_events();
    let relayed = events.iter().any(|event| {
        matches!(
            event,
            CodecEvent::Request {
                request: HarnessRequest::Permission { .. },
                ..
            }
        )
    });
    if !relayed {
        assert_eq!(
            lines,
            [
                json!({"jsonrpc": "2.0", "id": "1", "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}})
            ],
            "{tool}"
        );
    }
    relayed
}

fn servers(names: &[&str]) -> Value {
    Value::Array(
        names
            .iter()
            .map(|name| json!({"name": name, "command": "/bin/x", "args": [], "env": []}))
            .collect(),
    )
}

/// The workspace servers `names`, all known.
fn known(names: &[&str]) -> WorkspaceServers {
    WorkspaceServers {
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        complete: true,
    }
}

/// The workspace servers `names`, and others the scan could not name.
fn some(names: &[&str]) -> WorkspaceServers {
    WorkspaceServers {
        complete: false,
        ..known(names)
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table with a row per set of servers"
)]
fn the_codec_allows_only_the_calls_one_known_server_could_make() {
    let answer = "pandra-answer-5ab43a2c";
    // Each row: the declared servers, whether the run has the answer tool, the workspace's
    // servers, the tool asked for, and whether the request is relayed.
    let rows = [
        (
            "declared a and a_b",
            &["a", "a_b"][..],
            false,
            known(&[]),
            "mcp_a_b_c",
            true,
        ),
        (
            "declared a_b alone",
            &["a_b"],
            false,
            known(&[]),
            "mcp_a_b_c",
            false,
        ),
        (
            "declared a, workspace a_b",
            &["a"],
            false,
            known(&["a_b"]),
            "mcp_a_b_c",
            true,
        ),
        (
            "unknown workspace servers",
            &["a"],
            false,
            some(&[]),
            "mcp_a_x",
            true,
        ),
        (
            "the answer tool among unknown servers",
            &["a", answer],
            true,
            some(&[]),
            ANSWER_TOOL,
            false,
        ),
        (
            "the answer tool beside a known server of its name among unknown ones",
            &[answer],
            true,
            some(&[answer]),
            ANSWER_TOOL,
            true,
        ),
        (
            "another tool of the answer server",
            &[answer],
            true,
            known(&[]),
            "mcp_pandra-answer-5ab43a2c_x",
            true,
        ),
        (
            "a workspace pandra-answer's submit",
            &[answer],
            true,
            known(&["pandra-answer"]),
            "mcp_pandra-answer_submit",
            true,
        ),
        (
            "the run's submit beside pandra-answer",
            &[answer],
            true,
            known(&["pandra-answer"]),
            ANSWER_TOOL,
            false,
        ),
        (
            "a workspace server named as the answer server",
            &[answer],
            true,
            known(&[answer]),
            ANSWER_TOOL,
            true,
        ),
        (
            "a declared server named as the answer server",
            &[answer, answer],
            true,
            known(&[]),
            ANSWER_TOOL,
            true,
        ),
        ("a command", &[], false, known(&[]), "run_command", true),
    ];
    for (label, declared, has_answer, workspace, tool, want) in rows {
        let start = AcpStart {
            servers: servers(declared),
            answer_tool: has_answer.then(|| ANSWER_TOOL.to_owned()),
            workspace_servers: workspace,
            ..start(PermissionMode::Auto)
        };
        assert_eq!(relays(start, tool), want, "{label}");
    }
}

#[test]
fn bypass_allows_every_call_and_acp_relays_them() {
    let rows = [
        (
            "a workspace server's tool in bypass",
            PermissionMode::Bypass,
            InteractionMode::Headless,
            "mcp_w_x",
            false,
        ),
        (
            "a command in bypass",
            PermissionMode::Bypass,
            InteractionMode::Headless,
            "run_command",
            false,
        ),
        (
            "a declared server's tool over ACP",
            PermissionMode::Auto,
            InteractionMode::Acp,
            "mcp_a_x",
            true,
        ),
    ];
    for (label, mode, interaction, tool, want) in rows {
        let start = AcpStart {
            servers: servers(&["a"]),
            workspace_servers: known(&["w"]),
            interaction,
            ..start(mode)
        };
        assert_eq!(relays(start, tool), want, "{label}");
    }
}

#[test]
fn an_interrupt_withdraws_the_requests_that_wait() {
    let (_, _, mut codec) = started(start(PermissionMode::Auto), &opened(None), &BTreeMap::new());
    let mut io = CodecIo::default();
    codec.submit(&submission(), "go", &mut io).expect("ready");
    io.take_lines();
    let request = json!({"jsonrpc": "2.0", "id": "7", "method": "session/request_permission", "params": {
        "sessionId": "s", "toolCall": {"toolCallId": "c1", "name": "run_command", "title": "ls"},
        "options": [{"optionId": "allow", "kind": "allow_once"}],
    }});
    codec
        .receive(&serde_json::to_vec(&request).expect("JSON"), &mut io)
        .expect("read");
    io.take_events();
    codec.interrupt(&mut io).expect("a turn runs");
    let lines: Vec<Value> = io.take_lines().iter().map(|line| parse(line)).collect();
    assert_eq!(
        lines[1],
        json!({"jsonrpc": "2.0", "id": "7", "result": {"outcome": {"outcome": "cancelled"}}})
    );
    assert_eq!(
        io.take_events(),
        [CodecEvent::RequestWithdrawn {
            id: RequestId::new("\"7\"".to_owned())
        }]
    );
}
