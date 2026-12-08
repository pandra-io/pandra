//! The launch of a run whose output schema Pandra's answer tool answers.

use super::*;

/// Only the server the operation added as the run's answer tool gets the tool in `read-only`,
/// direct exposure, and the instruction naming it, not a server of the same name an ACP client
/// gave a run without an output schema, nor the agent's own server.
#[test]
fn the_answer_server_alone_has_its_read_only_tool_and_exposure() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let name = |name: &str| name.parse::<ServerName>().expect("a server name");
    let stdio = |server: &str| McpLaunchServer {
        name: name(server),
        transport: McpLaunchTransport::Stdio {
            program: "/usr/bin/runner".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
        },
    };
    let servers = [stdio("notes"), stdio("pandra-answer-5ab43a2c")];
    let answer = name("pandra-answer-5ab43a2c");
    let instruction = "When your work is done, call the `submit` tool of the `pandra-answer-5ab43a2c` MCP server once, with your final answer as its arguments. Do not write the answer as text.";
    let cases = [
        (
            "the run's answer server",
            Some(&answer),
            "read,grep,find,ls,mcp__pandra_answer_5ab43a2c__submit",
            Some("direct"),
        ),
        ("a client's server", None, "read,grep,find,ls", None),
    ];
    for (row, answer_server, tools, exposure) in cases {
        let ask = Ask {
            mcp: &servers,
            answer_server,
            permission: Some(PermissionMode::ReadOnly),
            ..Ask::default()
        };
        let description = launch(&ask, &snapshot).expect("a launch");
        let args = &description.args;
        let at = args
            .iter()
            .position(|arg| *arg == text("--tools"))
            .expect("--tools in read-only");
        assert_eq!(args[at + 1], text(tools), "{row}");
        let appended: Vec<&LaunchArg> = args
            .iter()
            .enumerate()
            .filter(|(at, _)| *at > 0 && args[at - 1] == text("--append-system-prompt"))
            .map(|(_, arg)| arg)
            .collect();
        assert_eq!(
            appended.contains(&&text(instruction)),
            answer_server.is_some(),
            "{row}: {appended:?}"
        );
        let document: Value = serde_json::from_slice(&description.files[0].contents).expect("JSON");
        let servers = &document["mcpServers"];
        assert_eq!(
            servers["pandra-answer-5ab43a2c"].get("exposure"),
            exposure.map(|exposure| json!(exposure)).as_ref(),
            "{row}"
        );
        assert_eq!(servers["notes"].get("exposure"), None, "{row}");
    }
}
