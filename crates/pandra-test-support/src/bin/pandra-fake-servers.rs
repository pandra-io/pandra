//! Starts this crate's fake servers for a person driving the built `pandra` by hand, as the
//! verification does, where no test process is there to start them.
//!
//! `pandra-fake-servers DIR [--oci MODE] [--git] [--mcp-registry] [--releases VERSIONS]` serves,
//! on loopback ports of their own, the fake OCI registry (`MODE` is `anonymous`,
//! `basic:USER:PASSWORD`, or `bearer:USER:PASSWORD`, the last with a token realm beside it), the
//! Git repositories under `DIR/git` over smart HTTP on TLS, the fake MCP Registry with the GitHub
//! and Slack servers of the spec's examples, and Claude Code's release bucket on TLS with the
//! comma-separated `VERSIONS`, the first being `stable`. Only a `pandra` built with the
//! `failpoints` feature downloads harnesses from that bucket. `--mcp-server HEADER:FILE` serves a
//! remote MCP server's endpoint at `/mcp`, over TLS and over loopback HTTP, that records for each
//! request whether `HEADER` arrived with the value FILE holds: `match`, `no match`, or `missing`,
//! never the value, so a run through Pandra's secret proxy can show that the proxy put the real
//! value in place of the harness's placeholder.
//! Once every server listens it writes `DIR/pandra.env`, the variables `pandra` needs to reach
//! them, and then `DIR/servers.env`, where each server is, both as `NAME=VALUE` lines; the second
//! file appearing means the servers are ready. Every request is appended to
//! `DIR/requests.jsonl` with its credentials redacted, so a transcript can quote what Pandra sent
//! without leaking what it sent with it. It runs until it is signalled; each log line is written
//! whole, so a kill loses none.
//!
//! What a log line keeps of a request: the method, the path with the values of secret-named query
//! parameters redacted, the headers with credentials redacted, and the status it was answered
//! with. Of a body it keeps: a form with its secret-named fields redacted (the token realm's,
//! whose only secrets are those fields); JSON with secret-named keys redacted, which only the OCI
//! registry receives, as the manifest of a package being pushed, which the registry publishes and
//! so holds nothing secret; and for the MCP endpoint, which a harness may send any argument,
//! only the body's size and its JSON-RPC `method` and numeric `id`, which name the call and not
//! what it carries. Every other body is logged by its size.

use std::any::Any;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};

use pandra_test_support::{
    FakeOciRegistry, FakeRegistry, FakeRelease, FakeReleaseServer, HttpRequest, HttpResponse,
    PlainServer, RegistryAuth, RegistryScenario, ScenarioEntry, TEST_CA_PEM, TlsServer, UploadPack,
    github_server, slack_server,
};
use serde::Serialize;
use serde_json::Value;

/// Where the redacted value of a secret stands in the log.
const REDACTED: &str = "<redacted>";

/// The most of a JSON body the log keeps; a larger one is logged by its size.
const MAX_LOGGED_BODY: usize = 64 * 1024;

const USAGE: &str = "usage: pandra-fake-servers DIR [--oci anonymous|basic:USER:PASSWORD|bearer:USER:PASSWORD] [--git] [--mcp-registry] [--releases STABLE[,VERSION...]] [--mcp-server HEADER:FILE]";

fn main() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(io::stderr(), "pandra-fake-servers: {message}");
            ExitCode::from(2)
        }
    }
}

/// What the command line asks for.
struct Options {
    dir: PathBuf,
    oci: Option<RegistryAuthMode>,
    git: bool,
    mcp_registry: bool,
    releases: Vec<String>,
    mcp_server: Option<(String, PathBuf)>,
}

/// How the OCI registry authenticates, as `--oci` names it.
enum RegistryAuthMode {
    Anonymous,
    Basic { username: String, password: String },
    Bearer { username: String, password: String },
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let dir = args
        .next()
        .filter(|dir| !dir.starts_with('-'))
        .ok_or(USAGE)?;
    let mut options = Options {
        dir: PathBuf::from(dir),
        oci: None,
        git: false,
        mcp_registry: false,
        releases: Vec::new(),
        mcp_server: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--oci" => {
                let mode = args.next().ok_or(USAGE)?;
                options.oci = Some(match mode.split_once(':') {
                    None if mode == "anonymous" => RegistryAuthMode::Anonymous,
                    Some((kind, credentials)) => {
                        let (username, password) = credentials
                            .split_once(':')
                            .ok_or(format!("--oci {kind} needs USER:PASSWORD"))?;
                        let (username, password) = (username.to_owned(), password.to_owned());
                        match kind {
                            "basic" => RegistryAuthMode::Basic { username, password },
                            "bearer" => RegistryAuthMode::Bearer { username, password },
                            _ => return Err(format!("unknown --oci mode {kind}\n{USAGE}")),
                        }
                    }
                    None => return Err(format!("unknown --oci mode {mode}\n{USAGE}")),
                });
            }
            "--git" => options.git = true,
            "--mcp-registry" => options.mcp_registry = true,
            "--mcp-server" => {
                let spec = args.next().ok_or(USAGE)?;
                let (header, file) = spec
                    .split_once(':')
                    .ok_or(format!("--mcp-server needs HEADER:FILE\n{USAGE}"))?;
                options.mcp_server = Some((header.to_owned(), PathBuf::from(file)));
            }
            "--releases" => {
                let versions = args.next().ok_or(USAGE)?;
                options.releases = versions.split(',').map(str::to_owned).collect();
            }
            _ => return Err(format!("unknown argument {arg}\n{USAGE}")),
        }
    }
    if options.oci.is_none()
        && !options.git
        && !options.mcp_registry
        && options.releases.is_empty()
        && options.mcp_server.is_none()
    {
        return Err(format!("name at least one server\n{USAGE}"));
    }
    Ok(options)
}

fn serve() -> Result<(), String> {
    let options = parse(std::env::args().skip(1))?;
    let dir = &options.dir;
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let log = Log::open(&dir.join("requests.jsonl"))?;
    let ca = dir.join("ca.pem");
    fs::write(&ca, TEST_CA_PEM).map_err(|e| format!("write {}: {e}", ca.display()))?;
    let ca = ca.display().to_string();

    // Each server stops when dropped, so they are kept here until the process ends.
    let mut running: Vec<Box<dyn Any>> = Vec::new();
    let request_log = dir.join("requests.jsonl").display().to_string();
    let mut servers = vec![("CA_FILE", ca.clone()), ("REQUEST_LOG", request_log)];
    let mut pandra = Vec::new();

    if let Some(mode) = options.oci {
        let registry = FakeOciRegistry::new();
        let server = PlainServer::start(log.wrap("oci", registry.handler()));
        let host = server
            .url("")
            .strip_prefix("http://")
            .expect("a plain server's URL is http")
            .to_owned();
        servers.push(("OCI_HOST", host));
        match mode {
            RegistryAuthMode::Anonymous => {}
            RegistryAuthMode::Basic { username, password } => {
                registry.set_auth(RegistryAuth::Basic { username, password });
            }
            RegistryAuthMode::Bearer { username, password } => {
                // Plain HTTP is enough: Pandra accepts an HTTP realm when the registry and the
                // realm are both on loopback.
                let realm = PlainServer::start(log.wrap("oci-realm", registry.token_handler()));
                let url = realm.url("/token");
                registry.set_auth(RegistryAuth::Bearer {
                    realm: url.clone(),
                    service: "pandra-fake-servers".to_owned(),
                    username,
                    password,
                    anonymous_pull: false,
                    identity_token: None,
                });
                servers.push(("OCI_REALM", url));
                running.push(Box::new(realm));
            }
        }
        running.push(Box::new(server));
    }

    if options.git {
        let root = dir.join("git");
        fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
        let server = TlsServer::start(log.wrap("git", UploadPack::new(&root).smart_http()));
        servers.push(("GIT_URL", server.url("")));
        servers.push(("GIT_ROOT", root.display().to_string()));
        pandra.push(("GIT_SSL_CAINFO", ca.clone()));
        // The machine's own Git configuration (LFS filters, credential helpers) stays out.
        pandra.push(("GIT_CONFIG_NOSYSTEM", "1".to_owned()));
        running.push(Box::new(server));
    }

    if options.mcp_registry {
        let server = PlainServer::start(log.wrap("mcp-registry", mcp_registry().handler()));
        servers.push(("MCP_REGISTRY_URL", server.url("")));
        // Read only by builds with failure points: their default registry is this one.
        pandra.push(("PANDRA_TEST_MCP_REGISTRY", server.url("")));
        running.push(Box::new(server));
    }

    if let Some((header, file)) = &options.mcp_server {
        let expected =
            fs::read_to_string(file).map_err(|e| format!("read {}: {e}", file.display()))?;
        // One line ending is the file's, not the value's.
        let expected = expected.strip_suffix('\n').unwrap_or(&expected).to_owned();
        let https = TlsServer::start(log.checked("mcp-https", header, &expected));
        let http = PlainServer::start(log.checked("mcp-http", header, &expected));
        servers.push(("MCP_SERVER_URL", https.url("/mcp")));
        servers.push(("MCP_SERVER_HTTP_URL", http.url("/mcp")));
        // Pandra's proxy reaches the TLS endpoint trusting the run's certificate authorities.
        pandra.push(("SSL_CERT_FILE", ca.clone()));
        running.push(Box::new(https));
        running.push(Box::new(http));
    }

    if let Some(stable) = options.releases.first() {
        let releases = options
            .releases
            .iter()
            .map(|version| {
                FakeRelease::everywhere(version, FakeReleaseServer::script_binary(version))
            })
            .collect();
        // The last server, so the log moves into its observer.
        let server =
            FakeReleaseServer::start_observed(stable, releases, move |request, response| {
                log.append(&entry("releases", request, response.status()));
            });
        servers.push(("RELEASES_URL", server.base_url()));
        // The bucket is HTTPS with the test certificate authority, which Pandra's client trusts
        // through SSL_CERT_FILE; the variable naming the bucket is read only by builds with
        // failure points.
        pandra.push(("SSL_CERT_FILE", ca));
        pandra.push(("PANDRA_TEST_HARNESS_RELEASES", server.base_url()));
        running.push(Box::new(server));
    }

    write_env(&dir.join("pandra.env"), &pandra)?;
    // Last, so its appearing means everything above is in place.
    write_env(&dir.join("servers.env"), &servers)?;
    for (name, value) in &servers {
        let _ = writeln!(io::stdout(), "{name}={value}");
    }
    let _keep = running;
    loop {
        std::thread::park();
    }
}

/// The MCP Registry of the spec's examples: the GitHub server at 1.3.0 and at 1.4.0, the latest,
/// whose only supported method is a remote that takes the whole `Authorization` header, and the
/// Slack server at 2.0.0, a remote with a secret token and a workspace ID in its headers.
fn mcp_registry() -> FakeRegistry {
    let entry = |name: &str, version: &str, is_latest, server| ScenarioEntry {
        name: name.to_owned(),
        version: version.to_owned(),
        status: "active",
        is_latest,
        server,
    };
    let github = "io.github.github/github-mcp-server";
    FakeRegistry::new(RegistryScenario {
        entries: vec![
            entry(github, "1.3.0", false, github_server("1.3.0")),
            entry(github, "1.4.0", true, github_server("1.4.0")),
            entry("com.slack/slack-mcp", "2.0.0", true, slack_server("2.0.0")),
        ],
        page_size: 0,
    })
}

/// Writes `NAME=VALUE` lines to `path` through a temporary file, so a reader sees all or none.
fn write_env(path: &Path, vars: &[(&str, String)]) -> Result<(), String> {
    let mut text = String::new();
    for (name, value) in vars {
        writeln!(text, "{name}={value}").expect("writing to a String cannot fail");
    }
    let partial = path.with_extension("partial");
    fs::write(&partial, text).map_err(|e| format!("write {}: {e}", partial.display()))?;
    fs::rename(&partial, path).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The request log, shared by every server's threads.
#[derive(Clone)]
struct Log(Arc<Mutex<File>>);

type Handler = Box<dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync>;

impl Log {
    fn open(path: &Path) -> Result<Log, String> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        Ok(Log(Arc::new(Mutex::new(file))))
    }

    /// `handler`, with each request and the status it got appended to the log.
    fn wrap(
        &self,
        server: &'static str,
        handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> Handler {
        let log = self.clone();
        Box::new(move |request| {
            let response = handler(request);
            log.append(&entry(server, request, response.status()));
            response
        })
    }

    /// A remote MCP server's endpoint, logged with whether `header` arrived as `expected`; the
    /// header's value is redacted whatever its name, since it is the secret under test.
    fn checked(&self, server: &'static str, header: &str, expected: &str) -> Handler {
        let log = self.clone();
        let (header, expected) = (header.to_owned(), expected.to_owned());
        Box::new(move |request| {
            let check = match request.header(&header) {
                None => "missing",
                Some(value) if value == expected => "match",
                Some(_) => "no match",
            };
            // Written by hand: `HttpResponse::json` would sort the keys.
            let response = HttpResponse::new(200)
                .header("Content-Type", "application/json")
                .body(r#"{"jsonrpc":"2.0","id":null,"result":{}}"#);
            let mut entry = entry(server, request, response.status());
            for (name, value) in &mut entry.headers {
                if name.eq_ignore_ascii_case(&header) {
                    REDACTED.clone_into(value);
                }
            }
            // A call's arguments can be anything, a credential under any name included, so only
            // what names the call is kept.
            entry.body = (!request.body.is_empty()).then(|| rpc_summary(&request.body));
            entry.expected_header = Some(check);
            log.append(&entry);
            response
        })
    }

    fn append(&self, entry: &Entry<'_>) {
        let mut line = serde_json::to_string(entry).expect("a log entry serializes");
        line.push('\n');
        // One write per line, so concurrent requests never interleave within a line.
        let _ = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_all(line.as_bytes());
    }
}

/// One line of the request log, in the order a reader scans it.
#[derive(Serialize)]
struct Entry<'a> {
    server: &'a str,
    method: &'a str,
    /// The path and query, with the query's secrets redacted.
    path: String,
    status: u16,
    /// The headers in order, names in lower case, with credentials redacted.
    headers: Vec<(&'a str, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<Value>,
    /// For a remote MCP server's endpoint: whether the header it checks arrived with the value it
    /// expects.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_header: Option<&'static str>,
}

/// The log entry of `request`, with every credential it carries replaced by [`REDACTED`].
fn entry<'a>(server: &'a str, request: &'a HttpRequest, status: u16) -> Entry<'a> {
    Entry {
        server,
        method: &request.method,
        path: redact_query(&request.path),
        status,
        headers: request
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), redact_header(name, value)))
            .collect(),
        body: (!request.body.is_empty()).then(|| body(request)),
        expected_header: None,
    }
}

/// Whether a header, query parameter, form field, or JSON key of this name carries a secret.
fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "authorization",
        "cookie",
        "token",
        "password",
        "secret",
        "apikey",
        "api-key",
        "api_key",
    ]
    .iter()
    .any(|word| name.contains(word))
}

/// The header's value, with the credentials after an `Authorization` scheme redacted and kept
/// otherwise, so the log still shows which scheme Pandra answered with.
fn redact_header(name: &str, value: &str) -> String {
    if !secret_name(name) {
        return value.to_owned();
    }
    match value.split_once(' ') {
        Some((scheme, _)) if name.eq_ignore_ascii_case("authorization") => {
            format!("{scheme} {REDACTED}")
        }
        _ => REDACTED.to_owned(),
    }
}

/// `path` with the value of every query parameter that carries a secret redacted.
fn redact_query(path: &str) -> String {
    match path.split_once('?') {
        Some((path, query)) => format!("{path}?{}", redact_form(query)),
        None => path.to_owned(),
    }
}

/// A form or query string with the value of every field that carries a secret redacted.
fn redact_form(form: &str) -> String {
    form.split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) if secret_name(name) => format!("{name}={REDACTED}"),
            _ => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// The request body as the log shows it: a form with its secrets redacted, JSON with the values
/// of secret keys redacted, and anything else, such as blobs and Git's packets, by its size.
fn body(request: &HttpRequest) -> Value {
    let content_type = request.header("content-type").unwrap_or_default();
    let size = || Value::String(format!("<{} bytes>", request.body.len()));
    if content_type.contains("x-www-form-urlencoded") {
        return Value::String(redact_form(&String::from_utf8_lossy(&request.body)));
    }
    if content_type.contains("json") && request.body.len() <= MAX_LOGGED_BODY {
        return serde_json::from_slice(&request.body).map_or_else(|_| size(), redact_json);
    }
    size()
}

/// A JSON-RPC message as the MCP endpoint's log shows it: its size, and its `method` when that is
/// a plain method name and its `id` when that is a number, which name the call; nothing else.
fn rpc_summary(body: &[u8]) -> Value {
    let mut summary = serde_json::Map::new();
    summary.insert("bytes".to_owned(), body.len().into());
    if let Ok(message) = serde_json::from_slice::<Value>(body) {
        let plain = |name: &str| {
            name.len() <= 64
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
        };
        if let Some(method) = message["method"].as_str().filter(|method| plain(method)) {
            summary.insert("method".to_owned(), method.into());
        }
        if let Some(id) = message["id"].as_number() {
            summary.insert("id".to_owned(), id.clone().into());
        }
    }
    Value::Object(summary)
}

fn redact_json(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let value = if secret_name(&key) {
                        Value::String(REDACTED.to_owned())
                    } else {
                        redact_json(value)
                    };
                    (key, value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json).collect()),
        other => other,
    }
}
