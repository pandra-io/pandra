//! `pandra-fake-servers` keeps credentials out of its request log, so a verification transcript that
//! quotes the log leaks nothing a client sent.

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use pandra_test_support::{TempDir, assert_secret_absent, workspace_bin};

const PASSWORD: &str = "canary-password-41d7";

/// The binary, killed when the test ends however it ends.
struct Servers(Child);

impl Drop for Servers {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the servers in `dir` and waits, bounded, for the file that says they listen.
fn start(dir: &Path, args: &[&str]) -> (Servers, String) {
    let child = Command::new(workspace_bin("pandra-fake-servers"))
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("start pandra-fake-servers");
    let servers = Servers(child);
    let ready = dir.join("servers.env");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.is_file() {
        assert!(Instant::now() < deadline, "the servers never became ready");
        thread::sleep(Duration::from_millis(10));
    }
    let env = fs::read_to_string(ready).expect("read servers.env");
    (servers, env)
}

fn var<'a>(env: &'a str, name: &str) -> &'a str {
    env.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("{name} in {env}"))
}

/// Sends one HTTP/1.1 request to `host` and returns the status and the body.
fn send(host: &str, head: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(host).expect("connect");
    write!(
        stream,
        "{head}\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("send the request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");
    let status = response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    let body = response
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body)
        .to_owned();
    (status, body)
}

#[test]
fn the_request_log_holds_no_credential() {
    let dir = TempDir::new();
    let (_servers, env) = start(dir.path(), &["--oci", &format!("bearer:me:{PASSWORD}")]);
    let realm = var(&env, "OCI_REALM")
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/token"))
        .expect("the realm on loopback");
    let registry = var(&env, "OCI_HOST");
    let basic = STANDARD.encode(format!("me:{PASSWORD}"));

    // The password in a Basic header, the token the realm issues in a Bearer header, the
    // password and a refresh token in a token request's form, and a token in a query.
    let (status, issued) = send(
        realm,
        &format!(
            "GET /token?service=s&scope=repository:acme/x:pull HTTP/1.1\r\nAuthorization: Basic {basic}"
        ),
        "",
    );
    assert_eq!(status, 200, "{issued}");
    let token: serde_json::Value = serde_json::from_str(&issued).expect("a token document");
    let token = token["token"].as_str().expect("a token");
    let (status, _) = send(
        registry,
        &format!("GET /v2/ HTTP/1.1\r\nAuthorization: Bearer {token}"),
        "",
    );
    assert_eq!(status, 200);
    send(
        realm,
        "POST /token HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded",
        &format!("grant_type=password&username=me&password={PASSWORD}&refresh_token={PASSWORD}"),
    );
    send(
        registry,
        &format!("GET /v2/?access_token={PASSWORD} HTTP/1.1\r\nCookie: session={PASSWORD}"),
        "",
    );
    send(
        registry,
        "PUT /v2/acme/x/manifests/1 HTTP/1.1\r\nContent-Type: application/json",
        &format!(r#"{{"layers":[{{"annotations":{{"secret":"{PASSWORD}"}}}}]}}"#),
    );

    // Every request is in the log, so its absence below is not that of the whole entry.
    let log = fs::read_to_string(dir.path().join("requests.jsonl")).expect("read the log");
    assert_eq!(log.lines().count(), 5, "{log}");
    assert!(
        log.contains(r#"["authorization","Basic <redacted>"]"#),
        "{log}"
    );
    assert!(
        log.contains(r#"["authorization","Bearer <redacted>"]"#),
        "{log}"
    );
    for secret in [PASSWORD, basic.as_str(), token] {
        assert_secret_absent(dir.path(), secret);
    }
}

#[test]
fn the_mcp_endpoint_says_whether_the_header_matched_and_never_logs_it() {
    let dir = TempDir::new();
    // The expected value lives outside the servers' directory, as a run's secret file does.
    let secrets = TempDir::new();
    let file = secrets.path().join("expected");
    fs::write(&file, format!("{PASSWORD}\n")).expect("write the expected value");
    // A name the general redaction does not know, so only the endpoint's own rule hides it.
    let spec = format!("X-Workspace:{}", file.display());
    let (_servers, env) = start(dir.path(), &["--mcp-server", &spec]);
    let host = var(&env, "MCP_SERVER_HTTP_URL")
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .expect("the endpoint on loopback");

    for header in [
        format!("\r\nX-Workspace: {PASSWORD}"),
        "\r\nX-Workspace: something-else".to_owned(),
        String::new(),
    ] {
        let (status, _) = send(host, &format!("POST /mcp HTTP/1.1{header}"), "{}");
        assert_eq!(status, 200);
    }
    // A credential in a call's arguments, under an ordinary name.
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"search","arguments":{{"query":"{PASSWORD}"}}}}}}"#
    );
    let (status, _) = send(
        host,
        "POST /mcp HTTP/1.1\r\nContent-Type: application/json",
        &call,
    );
    assert_eq!(status, 200);

    let log = fs::read_to_string(dir.path().join("requests.jsonl")).expect("read the log");
    let checks: Vec<String> = log
        .lines()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).expect("a log line");
            entry["expected_header"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(checks, ["match", "no match", "missing", "missing"], "{log}");
    assert!(
        log.contains(r#""method":"tools/call""#) && log.contains(r#""id":7"#),
        "the call is named: {log}"
    );
    assert_secret_absent(dir.path(), PASSWORD);
}
