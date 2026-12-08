//! The JSON-RPC connection over in-memory pipes.

use std::time::Duration;

use pandra_acp::connection::Connection;
use pandra_acp::message::{
    Incoming, Method, PermissionOutcome, PermissionToolCall, RequestId, RequestPermission,
};
use pandra_test_support::assert_valid_acp;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};

/// The longest line the connection takes.
const MAX_LINE: usize = 64 * 1024 * 1024;

/// How long a test waits for something that should come at once.
const PATIENCE: Duration = Duration::from_secs(10);

/// The client's side of a connection.
struct Client {
    write: DuplexStream,
    read: Lines<BufReader<DuplexStream>>,
}

impl Client {
    async fn send(&mut self, message: Value) {
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        self.write
            .write_all(&line)
            .await
            .expect("the connection reads");
    }

    /// The next line the connection wrote, checked against the schema.
    async fn receive(&mut self) -> Value {
        let line = tokio::time::timeout(PATIENCE, self.read.next_line())
            .await
            .expect("a line in time")
            .expect("the pipe reads")
            .expect("a line before the end");
        assert_valid_acp(&line);
        serde_json::from_str(&line).expect("JSON")
    }

    async fn initialize(&mut self, connection: &mut Connection) {
        self.send(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": 1}}))
            .await;
        let Some(Incoming::Request {
            method: Method::Initialize(_),
            ..
        }) = next(connection).await
        else {
            panic!("initialize reaches the endpoint");
        };
    }
}

/// The request ID `n`.
fn id(n: u64) -> RequestId {
    serde_json::from_value(json!(n)).expect("an ID")
}

fn connect() -> (Connection, Client) {
    let (client_write, endpoint_read) = duplex(1024 * 1024);
    let (endpoint_write, client_read) = duplex(1024 * 1024);
    let connection = Connection::new(endpoint_read, endpoint_write);
    let client = Client {
        write: client_write,
        read: BufReader::new(client_read).lines(),
    };
    (connection, client)
}

async fn next(connection: &mut Connection) -> Option<Incoming> {
    tokio::time::timeout(PATIENCE, connection.next())
        .await
        .expect("a message in time")
}

fn permission() -> RequestPermission {
    RequestPermission {
        session_id: "0123456789abcdef0123456789abcdef".to_owned(),
        tool_call: PermissionToolCall {
            tool_call_id: "t1".to_owned(),
            title: "ls".to_owned(),
            raw_input: None,
        },
        options: Vec::new(),
    }
}

#[tokio::test]
async fn requests_before_initialize_are_refused() {
    let (mut connection, mut client) = connect();

    client
        .send(json!({"jsonrpc": "2.0", "id": 7, "method": "session/new", "params": {"cwd": "/w", "mcpServers": []}}))
        .await;

    // An unknown method and invalid parameters are refused the same way before `initialize`.
    client
        .send(json!({"jsonrpc": "2.0", "id": 8, "method": "session/set_mode", "params": {}}))
        .await;
    client
        .send(json!({"jsonrpc": "2.0", "id": 9, "method": "session/new", "params": {"cwd": 1}}))
        .await;

    for id in [7, 8, 9] {
        let answer = client.receive().await;
        assert_eq!(answer["id"], id);
        assert_eq!(answer["error"]["code"], -32600, "request {id}");
    }
    client.initialize(&mut connection).await;
}

#[tokio::test]
async fn invalid_parameters_never_quote_a_value() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;

    // An environment entry written as a string, which the parser cannot read, holds a token.
    let servers =
        json!([{"name": "s", "command": "srv", "args": [], "env": ["TOKEN=canary-7c1f"]}]);
    client
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/w", "mcpServers": servers}}))
        .await;

    let answer = client.receive().await;
    assert_eq!(answer["error"]["code"], -32602);
    assert!(
        !answer.to_string().contains("canary-7c1f"),
        "the value is not repeated: {answer}"
    );
}

#[tokio::test]
async fn unknown_methods_get_method_not_found() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;

    client
        .send(json!({"jsonrpc": "2.0", "id": "a", "method": "session/set_mode", "params": {}}))
        .await;

    let answer = client.receive().await;
    assert_eq!(answer["id"], "a");
    assert_eq!(answer["error"]["code"], -32601);
}

#[tokio::test]
async fn unknown_notifications_are_ignored() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;

    client
        .send(json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": 3}}))
        .await;
    client
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "session/close", "params": {"sessionId": "x"}}))
        .await;

    let Some(Incoming::Request {
        method: Method::SessionClose(params),
        ..
    }) = next(&mut connection).await
    else {
        panic!("the request after the notification reaches the endpoint");
    };
    assert_eq!(params.session_id, "x");
}

#[tokio::test]
async fn a_permission_request_waits_for_its_response() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;
    let sender = connection.sender();
    let asked = tokio::spawn(async move { sender.request_permission(permission()).await });

    let request = client.receive().await;
    assert_eq!(request["method"], "session/request_permission");
    client
        .send(json!({"jsonrpc": "2.0", "id": request["id"], "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}}))
        .await;

    let outcome = tokio::time::timeout(PATIENCE, asked)
        .await
        .expect("answered in time")
        .expect("the task ends");
    assert_eq!(
        outcome,
        PermissionOutcome::Selected("allow_once".to_owned())
    );
}

#[tokio::test]
async fn a_response_nobody_waits_for_is_ignored() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;

    client
        .send(json!({"jsonrpc": "2.0", "id": 99, "result": {"outcome": {"outcome": "cancelled"}}}))
        .await;
    client
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "session/close", "params": {"sessionId": "x"}}))
        .await;

    let Some(Incoming::Request {
        method: Method::SessionClose(_),
        ..
    }) = next(&mut connection).await
    else {
        panic!("the request after the stray response reaches the endpoint");
    };
}

#[tokio::test]
async fn an_overlong_line_ends_the_connection() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;
    let sender = connection.sender();
    let asked = tokio::spawn(async move { sender.request_permission(permission()).await });
    let _request = client.receive().await;
    let head = b"{\"jsonrpc\": \"2.0\", \"method\": \"x\", \"params\": \"";

    let writer = tokio::spawn(async move {
        let mut line = head.to_vec();
        line.resize(MAX_LINE + 1, b'a');
        // The connection stops reading once the line is over the limit.
        let _ = client.write.write_all(&line).await;
        client
    });

    assert!(
        next(&mut connection).await.is_none(),
        "the connection ended"
    );
    let outcome = tokio::time::timeout(PATIENCE, asked)
        .await
        .expect("answered in time")
        .expect("the task ends");
    assert_eq!(
        outcome,
        PermissionOutcome::Cancelled,
        "nobody can answer any more"
    );
    drop(writer);
}

#[tokio::test]
async fn a_line_that_is_not_json_gets_a_parse_error() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;

    client
        .write
        .write_all(b"not json\n")
        .await
        .expect("written");

    let answer = client.receive().await;
    assert_eq!(answer["id"], Value::Null);
    assert_eq!(answer["error"]["code"], -32700);
}

#[tokio::test]
async fn requests_with_missing_or_wrong_jsonrpc_version_are_refused() {
    let rows = [
        (
            "missing jsonrpc",
            json!({"id": 7, "method": "session/close", "params": {"sessionId": "x"}}),
            Value::Null,
        ),
        (
            "wrong jsonrpc version",
            json!({"jsonrpc": "1.0", "id": 7, "method": "session/close", "params": {"sessionId": "x"}}),
            json!(7),
        ),
    ];
    for (name, request, want_id) in rows {
        let (mut connection, mut client) = connect();
        client.initialize(&mut connection).await;

        client.send(request).await;

        let answer = client.receive().await;
        assert_eq!(answer["id"], want_id, "{name}");
        assert_eq!(answer["error"]["code"], -32600, "{name}");
    }
}

#[tokio::test]
async fn requests_before_the_input_ends_all_arrive() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;
    for id in 1..=3 {
        client
            .send(json!({"jsonrpc": "2.0", "id": id, "method": "session/close", "params": {"sessionId": "x"}}))
            .await;
    }

    drop(client.write);

    let mut arrived = Vec::new();
    while let Some(message) = next(&mut connection).await {
        let Incoming::Request { id, .. } = message else {
            panic!("only requests: {message:?}");
        };
        arrived.push(id.as_value().clone());
    }
    assert_eq!(arrived, [json!(1), json!(2), json!(3)]);
}

#[tokio::test]
async fn a_failed_write_ends_the_connection() {
    let (mut connection, client) = connect();
    let Client {
        write: _write,
        read,
    } = client;
    drop(read);
    let sender = connection.sender();

    let outcome = tokio::time::timeout(PATIENCE, sender.request_permission(permission()))
        .await
        .expect("answered in time");

    assert_eq!(outcome, PermissionOutcome::Cancelled, "nobody can answer");
    assert!(
        next(&mut connection).await.is_none(),
        "the connection ended"
    );
}

#[tokio::test]
async fn closing_writes_everything_queued() {
    let (mut connection, mut client) = connect();
    client.initialize(&mut connection).await;
    let sender = connection.sender();
    sender.respond(&id(5), Ok(json!({})));
    drop(sender);

    tokio::time::timeout(PATIENCE, connection.close())
        .await
        .expect("closed in time");

    assert_eq!(client.receive().await["id"], 5);
    let end = tokio::time::timeout(PATIENCE, client.read.next_line())
        .await
        .expect("the end in time")
        .expect("the pipe reads");
    assert_eq!(end, None, "the output ended");
}

#[tokio::test(start_paused = true)]
async fn closing_gives_up_on_a_client_that_stopped_reading() {
    let (_client_write, endpoint_read) = duplex(1024);
    let (endpoint_write, _client_read) = duplex(1024);
    let connection = Connection::new(endpoint_read, endpoint_write);
    let sender = connection.sender();
    // More than the pipe holds, and nobody reads.
    for n in 0..100 {
        sender.respond(&id(n), Ok(json!("x".repeat(1000))));
    }
    drop(sender);

    tokio::time::timeout(Duration::from_secs(60), connection.close())
        .await
        .expect("closing ends without the client");
}
