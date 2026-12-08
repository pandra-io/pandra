//! Git's smart HTTP protocol for tests, served by `git http-backend` behind [`TlsServer`].
//!
//! [`TlsServer`]: crate::TlsServer

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::git::git_command;
use crate::tls::{HttpRequest, HttpResponse};

/// Serves the Git repositories below a root over smart HTTP, running `git http-backend` as a CGI
/// program for each request.
///
/// A `GitFixture` at `<root>/acme/agents` is served at `/acme/agents`; `git http-backend` finds the
/// `.git` directory below it.
#[derive(Debug, Clone)]
pub struct UploadPack {
    root: PathBuf,
    reachable_wants: bool,
}

impl UploadPack {
    /// Serves the repositories below `root`, letting a client ask for any commit a ref reaches, as
    /// GitHub does (`uploadpack.allowReachableSHA1InWant`).
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            reachable_wants: true,
        }
    }

    /// Serves only commits a ref points to to a client that speaks protocol version 0, as
    /// `git http-backend` does by default.
    #[must_use]
    pub fn without_reachable_wants(mut self) -> Self {
        self.reachable_wants = false;
        self
    }

    /// The handler for [`TlsServer::start`](crate::TlsServer::start).
    pub fn smart_http(&self) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
        let this = self.clone();
        move |request| this.serve(request)
    }

    fn serve(&self, request: &HttpRequest) -> HttpResponse {
        let (path_info, query) = request.path_and_query();
        let mut command = git_command();
        command
            .arg("-c")
            .arg(format!(
                "uploadpack.allowReachableSHA1InWant={}",
                self.reachable_wants
            ))
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", &self.root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("REQUEST_METHOD", &request.method)
            .env("PATH_INFO", path_info)
            .env("QUERY_STRING", query)
            .env("CONTENT_LENGTH", request.body.len().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (header, variable) in [
            ("content-type", "CONTENT_TYPE"),
            ("content-encoding", "HTTP_CONTENT_ENCODING"),
            ("git-protocol", "GIT_PROTOCOL"),
        ] {
            if let Some(value) = request.header(header) {
                command.env(variable, value);
            }
        }
        let mut child = command.spawn().expect("cannot run git http-backend");
        let mut stdin = child.stdin.take().expect("standard input is piped");
        // Written on its own thread so a large response cannot block on a full input pipe.
        let output = std::thread::scope(|scope| {
            scope.spawn(move || {
                let _ = stdin.write_all(&request.body);
            });
            child
                .wait_with_output()
                .expect("cannot wait for git http-backend")
        });
        parse_cgi(&output.stdout)
    }
}

/// A CGI program's output: headers up to a blank line, then the body.
fn parse_cgi(output: &[u8]) -> HttpResponse {
    let (head, body) = output
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or((output, &[][..]), |at| (&output[..at], &output[at + 4..]));
    let head = String::from_utf8_lossy(head);
    let mut status = 200;
    let mut headers = Vec::new();
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            status = value
                .split(' ')
                .next()
                .and_then(|code| code.parse().ok())
                .unwrap_or(500);
        } else {
            headers.push((name.trim().to_owned(), value.to_owned()));
        }
    }
    headers
        .into_iter()
        .fold(HttpResponse::new(status), |response, (name, value)| {
            response.header(&name, &value)
        })
        .body(body)
}
