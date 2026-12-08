//! A server whose `pandra` is a program the test installs, and a client speaking to it.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pandra_mcp_server::{ServeOptions, serve};
use pandra_ops::Context;
use pandra_ops::testing::ContextBuilder;
use pandra_test_support::{AcpClient, TempDir, hermetic_env};
use serde_json::{Value, json};
use tokio::io::{duplex, split};
use tokio::task::JoinHandle;

/// A server in its own directory, whose commands run `DIR/pandra`, and its client after
/// `initialize`.
pub(crate) struct Served {
    pub(crate) temp: TempDir,
    pub(crate) client: AcpClient,
    pub(crate) task: JoinHandle<()>,
    /// The messages read while waiting for another response, which may answer a later wait.
    read: Vec<Value>,
}

impl Served {
    /// A server in `temp` with `options`, its `pandra` at `temp/pandra`, after an `initialize` of
    /// 2025-11-25.
    pub(crate) async fn start(temp: TempDir, options: ServeOptions) -> Self {
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .pandra_bin(temp.path().join("pandra"))
            .build()
            .expect("HOME is set");
        Self::serve(temp, &cx, options, Some(json!({}))).await
    }

    /// A server of `cx`, whose `pandra` is in `temp`, after an `initialize` of 2025-11-25 whose
    /// client declares `capabilities`, or none.
    pub(crate) async fn serve(
        temp: TempDir,
        cx: &Context,
        options: ServeOptions,
        initialize: Option<Value>,
    ) -> Self {
        let (client, server) = duplex(64 * 1024);
        let (input, output) = split(server);
        let cx = cx.clone();
        let task = tokio::spawn(async move { serve(&cx, options, input, output).await });
        let (read, write) = split(client);
        let mut client = AcpClient::over_unchecked(read, write);
        if let Some(capabilities) = initialize {
            let id = client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": "2025-11-25",
                        "capabilities": capabilities,
                        "clientInfo": {"name": "test", "version": "1"},
                    }),
                )
                .await;
            client.until_response(&id).await;
            client.notify("notifications/initialized", json!({})).await;
        }
        Self {
            temp,
            client,
            task,
            read: Vec::new(),
        }
    }

    /// The directory of the server and of its `pandra`.
    pub(crate) fn dir(&self) -> &Path {
        self.temp.path()
    }

    /// Sends a call of `tool` with `arguments` and returns its ID.
    pub(crate) async fn send(&mut self, tool: &str, arguments: Value) -> Value {
        self.client
            .request("tools/call", json!({"name": tool, "arguments": arguments}))
            .await
    }

    /// The answer to `method` with `params`, whole: its `result` or its `error`.
    pub(crate) async fn answer(&mut self, method: &str, params: Value) -> Value {
        let id = self.client.request(method, params).await;
        let (before, answer) = self.client.until_response(&id).await;
        self.read.extend(before);
        answer
    }

    /// The result of the call `id`, which may have come while another response was waited for.
    pub(crate) async fn result(&mut self, id: &Value) -> Value {
        let stashed = self
            .read
            .iter()
            .position(|message| message.get("id") == Some(id));
        let answer = if let Some(index) = stashed {
            self.read.remove(index)
        } else {
            let (before, answer) = self.client.until_response(id).await;
            self.read.extend(before);
            answer
        };
        answer
            .get("result")
            .unwrap_or_else(|| panic!("a result: {answer}"))
            .clone()
    }

    /// The result of a call of `tool` with `arguments`.
    pub(crate) async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.send(tool, arguments).await;
        self.result(&id).await
    }
}

/// Writes `body` as the shell script `dir/pandra`.
pub(crate) fn script(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("pandra");
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write the script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    path
}

/// The text of a tool's result.
pub(crate) fn text(result: &Value) -> &str {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a text block: {result}"))
}

/// Whether a tool's result is an error.
pub(crate) fn is_error(result: &Value) -> bool {
    result["isError"].as_bool() == Some(true)
}

/// The error code of the error document a result's text holds.
pub(crate) fn error_code(result: &Value) -> String {
    let document: Value = serde_json::from_str(text(result))
        .unwrap_or_else(|error| panic!("an error document ({error}): {result}"));
    document["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("an error code: {document}"))
        .to_owned()
}

/// Waits until `done` holds, polling for at most 20 seconds.
pub(crate) async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether the process `pid` runs: it exists and is not a zombie.
pub(crate) fn alive(pid: u32) -> bool {
    let listing = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("look up the process");
    let state = String::from_utf8_lossy(&listing.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// How many files in `dir` have names that start with `prefix`.
pub(crate) fn count(dir: &Path, prefix: &str) -> usize {
    fs::read_dir(dir)
        .expect("list the directory")
        .filter(|entry| {
            entry
                .as_ref()
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .count()
}
