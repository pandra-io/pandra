//! Verified downloads over HTTPS: redirects, retries, `.netrc` credentials, size limits,
//! hashing while streaming, and cancellation; and single requests of any method that return every
//! status, for callers such as a registry client that read a 401's challenge.

use std::fmt;
use std::fs;
use std::io::{self, Seek as _, Write as _};
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::Duration;

use pandra_fs::{CancelToken, to_hex};
use reqwest::header::{ACCEPT_ENCODING, AUTHORIZATION, HeaderName, HeaderValue};
use reqwest::redirect;
use sha2::Digest as _;

use crate::{HttpError, NetPolicy, Netrc};

pub(crate) mod to_file;

/// The largest download Pandra accepts: 512 MiB.
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// The most redirects one download follows.
const MAX_REDIRECTS: usize = 10;

/// The statuses that redirect a GET request with `Location`.
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

/// How often a request is sent, and how long to wait between tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many attempts a download gets, the first included; redirects do not count.
    pub attempts: u32,
    /// The delay before the first retry; each later retry waits twice as long.
    pub base_delay: Duration,
    /// The longest `Retry-After` honored.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    /// Four attempts, one second before the first retry, and `Retry-After` up to a minute.
    fn default() -> Self {
        Self {
            attempts: 4,
            base_delay: Duration::from_secs(1),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

/// How long a connection may take to open, and how long a transfer may stall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutPolicy {
    /// The connect timeout.
    pub connect: Duration,
    /// The longest wait for the next bytes.
    pub idle: Duration,
}

impl Default for TimeoutPolicy {
    /// Thirty seconds each.
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(30),
            idle: Duration::from_secs(30),
        }
    }
}

/// The digest a downloaded body must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactDigest {
    /// A SHA-256.
    Sha256([u8; 32]),
    /// A SHA-512, boxed so the enum stays as small as a SHA-256.
    Sha512(Box<[u8; 64]>),
}

impl ArtifactDigest {
    /// The digest as lowercase hex.
    #[must_use]
    pub fn hex(&self) -> String {
        match self {
            Self::Sha256(digest) => to_hex(digest),
            Self::Sha512(digest) => to_hex(digest.as_slice()),
        }
    }
}

/// The digests of a body as it arrives: its SHA-256 always, its SHA-512 only when the request
/// checks one.
struct BodyHashes {
    sha256: sha2::Sha256,
    sha512: Option<sha2::Sha512>,
}

impl BodyHashes {
    fn new(expected: Option<&ArtifactDigest>) -> Self {
        Self {
            sha256: sha2::Sha256::new(),
            sha512: matches!(expected, Some(ArtifactDigest::Sha512(_))).then(sha2::Sha512::new),
        }
    }

    fn update(&mut self, chunk: &[u8]) {
        self.sha256.update(chunk);
        if let Some(sha512) = &mut self.sha512 {
            sha512.update(chunk);
        }
    }

    /// The body's SHA-256, once the body matches `expected`.
    fn finish(self, expected: Option<&ArtifactDigest>) -> Result<[u8; 32], HttpError> {
        let sha256: [u8; 32] = self.sha256.finalize().into();
        let actual = match self.sha512 {
            Some(sha512) => ArtifactDigest::Sha512(Box::new(sha512.finalize().into())),
            None => ArtifactDigest::Sha256(sha256),
        };
        match expected {
            Some(expected) if *expected != actual => Err(HttpError::DigestMismatch {
                expected: expected.hex(),
                actual: actual.hex(),
            }),
            _ => Ok(sha256),
        }
    }
}

/// A download to make.
#[derive(Debug, Clone)]
pub struct DownloadRequest<'a> {
    /// The URL, which must be HTTPS.
    pub url: &'a str,
    /// The most bytes the body may have.
    pub max_bytes: u64,
    /// The digest the body must have, when one is declared.
    pub expected: Option<ArtifactDigest>,
    /// Credentials for the URL's host, sent with the first request only.
    pub netrc: Option<&'a Netrc>,
}

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    /// The body as the server sent it.
    pub bytes: Vec<u8>,
    /// The body's SHA-256.
    pub sha256: [u8; 32],
    /// The URL the body came from, after redirects.
    pub final_url: String,
}

/// A download written to a file as it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedFile {
    /// The body's SHA-256.
    pub sha256: [u8; 32],
    /// The body's length in bytes.
    pub len: u64,
    /// The URL the body came from, after redirects.
    pub final_url: String,
}

/// Where the body loop writes a body. A retry after part of a body arrived starts it again.
trait Sink {
    /// Drops what was written, before a retry sends the body again.
    fn restart(&mut self) -> io::Result<()>;
    /// Appends one chunk.
    fn write(&mut self, chunk: &[u8]) -> io::Result<()>;
}

impl Sink for Vec<u8> {
    fn restart(&mut self) -> io::Result<()> {
        self.clear();
        Ok(())
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.extend_from_slice(chunk);
        Ok(())
    }
}

impl Sink for fs::File {
    fn restart(&mut self) -> io::Result<()> {
        self.set_len(0)?;
        self.rewind()
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.write_all(chunk)
    }
}

/// A request's first URL, its headers, and its `Authorization`, checked before anything is sent or
/// written.
struct Prepared {
    first: reqwest::Url,
    headers: Vec<(HeaderName, HeaderValue)>,
    authorization: Option<HeaderValue>,
}

/// The method of a [`Request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `GET`, retried while attempts remain.
    Get,
    /// `HEAD`, retried while attempts remain; its response has no body.
    Head,
    /// `POST`, sent once.
    Post,
    /// `PUT`, sent once.
    Put,
}

/// Whether [`HttpClient::send`] follows redirects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirects {
    /// A 3xx comes back as the response.
    None,
    /// For `GET` and `HEAD` (any other method gets the 3xx back): at most ten hops, each to
    /// HTTPS, or to plain HTTP on a loopback host when the first URL was; `Authorization` goes to
    /// no hop after the first that leaves the first URL's origin.
    Follow,
}

/// A header value that is a secret, such as a registry token: never printed.
pub struct HeaderSecret(String);

impl HeaderSecret {
    /// Wraps `value`, the whole header value, such as `Bearer <token>`.
    pub fn new(value: String) -> HeaderSecret {
        HeaderSecret(value)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for HeaderSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HeaderSecret([redacted])")
    }
}

/// One request.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    /// The URL: HTTPS, or HTTP to a loopback host.
    pub url: &'a str,
    /// Headers to send, in order, on every hop of a redirect: credentials belong in
    /// `authorization`, which leaves with the first origin.
    pub headers: &'a [(&'a str, &'a str)],
    /// The most bytes a success's body may have; an error's body is cut to it.
    pub max_body: u64,
    /// The method.
    pub method: Method,
    /// The whole `Authorization` value, such as `Basic <base64>`, sent marked sensitive.
    pub authorization: Option<&'a HeaderSecret>,
    /// The body of a `POST` or `PUT`.
    pub body: Option<&'a [u8]>,
    /// Whether redirects are followed.
    pub redirects: Redirects,
}

impl<'a> Request<'a> {
    /// A GET with no headers, no credentials, and no body, following no redirect.
    pub fn get(url: &'a str, max_body: u64) -> Request<'a> {
        Request {
            url,
            headers: &[],
            max_body,
            method: Method::Get,
            authorization: None,
            body: None,
            redirects: Redirects::None,
        }
    }
}

impl fmt::Debug for Request<'_> {
    // Headers and the body may hold secrets, such as a refresh token in a form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("redirects", &self.redirects)
            .field("body_len", &self.body.map(<[u8]>::len))
            .finish_non_exhaustive()
    }
}

/// The answer to a [`Request`], whatever its status.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    /// The HTTP status code.
    pub status: u16,
    /// The body as the server sent it, cut to `max_body` for a status that is not success.
    pub body: Vec<u8>,
    /// The headers whose values are visible ASCII, names in lower case, in order.
    pub headers: Vec<(String, String)>,
    /// The URL the response came from, after any redirects.
    pub final_url: String,
}

impl Response {
    /// The first header named `name`, compared ignoring ASCII case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for Response {
    // Headers and the body may hold secrets, such as a token in a realm's answer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("final_url", &self.final_url)
            .field("body_len", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// An HTTPS client following one [`NetPolicy`].
#[derive(Debug, Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    policy: NetPolicy,
    retry: RetryPolicy,
}

impl HttpClient {
    /// A client with the policy's trust and proxies, these timeouts and retries, and at most ten
    /// redirects, none of them to plain HTTP.
    ///
    /// # Errors
    ///
    /// [`HttpError::Proxy`] when a proxy cannot be used, and [`HttpError::Transport`] when the
    /// client cannot be built.
    pub fn new(
        policy: &NetPolicy,
        timeouts: TimeoutPolicy,
        retry: RetryPolicy,
    ) -> Result<Self, HttpError> {
        // Redirects are followed here rather than by reqwest, which copies the first request's
        // headers, credentials included, onto every hop it does not see change origin from the
        // hop before.
        let client = client_builder(policy, &timeouts)?
            .redirect(redirect::Policy::none())
            .build()
            .map_err(transport)?;
        Ok(Self {
            client,
            policy: policy.clone(),
            retry,
        })
    }

    /// Sends one request with the policy's TLS, proxies, timeouts, and retries. `GET` and `HEAD`
    /// are retried after a transport failure, 408, 429, or 5xx while attempts remain; `POST` and
    /// `PUT` are sent once. Every status comes back as a response.
    ///
    /// # Errors
    ///
    /// [`HttpError::Offline`] in offline mode and [`HttpError::InsecureUrl`] for a URL that is
    /// neither HTTPS nor HTTP to a loopback host, both before any request; [`HttpError::TooLarge`]
    /// for a success's body over `max_body`; [`HttpError::TooManyRedirects`] and
    /// [`HttpError::InsecureRedirect`] when following redirects; [`HttpError::Timeout`],
    /// [`HttpError::Transport`]; and [`HttpError::Cancelled`].
    pub async fn send(
        &self,
        request: &Request<'_>,
        cancel: &CancelToken,
    ) -> Result<Response, HttpError> {
        let mut unbounded = u64::MAX;
        self.send_charged(request, &mut unbounded, cancel).await
    }

    /// As [`HttpClient::send`], with every body byte any attempt reads, a success's or another
    /// status's, a transfer cut short and retried included, taken from `budget`, down to 0.
    ///
    /// # Errors
    ///
    /// As [`HttpClient::send`]; [`HttpError::TooLarge`] also when the bytes pass `budget`.
    pub async fn send_charged(
        &self,
        request: &Request<'_>,
        budget: &mut u64,
        cancel: &CancelToken,
    ) -> Result<Response, HttpError> {
        let prepared = self.prepare(request, cancel)?;
        let mut body = Vec::new();
        let mut response = self
            .send_into(
                request,
                prepared,
                &mut body,
                request.max_body,
                budget,
                cancel,
            )
            .await?;
        if is_success(response.status) {
            response.body = body;
        }
        Ok(response)
    }

    /// The request loop `send_charged` and `send_to_file` share: the URL checks, redirects, the
    /// credential's origin, and retries, with every body byte read taken from `budget`. A
    /// success's body goes to `success`, within `request.max_body`, and the response's `body`
    /// stays empty; any other status's is cut to `max_error_body` and comes back in the response.
    async fn send_into(
        &self,
        request: &Request<'_>,
        prepared: Prepared,
        success: &mut (dyn Sink + Send),
        max_error_body: u64,
        budget: &mut u64,
        cancel: &CancelToken,
    ) -> Result<Response, HttpError> {
        let Prepared {
            first,
            headers,
            mut authorization,
        } = prepared;
        let (method, attempts) = match request.method {
            Method::Get => (reqwest::Method::GET, self.retry.attempts),
            Method::Head => (reqwest::Method::HEAD, self.retry.attempts),
            Method::Post => (reqwest::Method::POST, 1),
            Method::Put => (reqwest::Method::PUT, 1),
        };
        let mut url = first.clone();
        let mut redirects = 0;
        let mut retries = 0;
        loop {
            let build = || {
                let mut builder = self
                    .client
                    .request(method.clone(), url.clone())
                    .header(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
                for (name, value) in &headers {
                    builder = builder.header(name, value.clone());
                }
                if let Some(value) = &authorization {
                    builder = builder.header(AUTHORIZATION, value.clone());
                }
                if let Some(body) = request.body {
                    builder = builder.body(body.to_vec());
                }
                builder
            };
            let mut response = self
                .send_with_retries(&build, attempts, cancel, &mut retries)
                .await?;
            // A POST or PUT body is never sent on to where a redirect points.
            if request.redirects == Redirects::Follow
                && matches!(request.method, Method::Get | Method::Head)
                && let Some(location) = redirect_target(&first, &url, &response)?
            {
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    return Err(HttpError::TooManyRedirects);
                }
                // Once a hop leaves the first origin, no later hop carries the credential, even
                // one back to the first origin or one within the new origin.
                if location.origin() != first.origin() {
                    authorization = None;
                }
                url = location;
                continue;
            }
            let status = response.status().as_u16();
            let headers = visible_headers(&response);
            let final_url = response.url().to_string();
            if request.method == Method::Head {
                return Ok(Response {
                    status,
                    body: Vec::new(),
                    headers,
                    final_url,
                });
            }
            if response.status().is_success()
                && response
                    .content_length()
                    .is_some_and(|total| total > request.max_body)
            {
                return Err(HttpError::TooLarge {
                    limit: request.max_body,
                });
            }
            match read_body(
                &mut response,
                success,
                request.max_body,
                max_error_body,
                budget,
                cancel,
            )
            .await?
            {
                Ok(body) => {
                    return Ok(Response {
                        status,
                        body,
                        headers,
                        final_url,
                    });
                }
                Err(_) if retries + 1 < attempts => {
                    retries += 1;
                    self.wait(retries, None, cancel).await?;
                }
                Err(error) => return Err(map_error(error)),
            }
        }
    }

    /// What every check before the first request gives: refused when cancelled, in offline
    /// mode, for a URL that is neither HTTPS nor HTTP to a loopback host, and for a header or an
    /// `Authorization` that is not a valid header.
    fn prepare(&self, request: &Request<'_>, cancel: &CancelToken) -> Result<Prepared, HttpError> {
        cancel.check().map_err(|_| HttpError::Cancelled)?;
        self.policy.require_online(request.url)?;
        let first = reqwest::Url::parse(request.url).map_err(|_| HttpError::InsecureUrl)?;
        if !sendable(&first) {
            return Err(HttpError::InsecureUrl);
        }
        let headers = request
            .headers
            .iter()
            .map(|(name, value)| {
                Some((
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| HttpError::Transport {
                reason: "a header is not a valid header".to_owned(),
            })?;
        let authorization = request.authorization.map(sensitive).transpose()?;
        Ok(Prepared {
            first,
            headers,
            authorization,
        })
    }

    /// Waits before retry `retry`, or fails when cancelled first.
    async fn wait(
        &self,
        retry: u32,
        retry_after: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<(), HttpError> {
        let delay = retry_delay(retry, retry_after, &self.retry, jitter());
        tokio::select! {
            () = cancel.cancelled() => Err(HttpError::Cancelled),
            () = tokio::time::sleep(delay) => Ok(()),
        }
    }

    /// Downloads `request.url`.
    ///
    /// # Errors
    ///
    /// As [`HttpClient::download_with_progress`].
    pub async fn download(
        &self,
        request: &DownloadRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<Download, HttpError> {
        self.download_with_progress(request, cancel, &mut |_, _| {})
            .await
    }

    /// Downloads `request.url`, calling `progress` with the bytes received so far and the
    /// `Content-Length`, when the server sent one, as the body arrives.
    ///
    /// # Errors
    ///
    /// [`HttpError::InsecureUrl`] for a URL that is not HTTPS and [`HttpError::Offline`] in offline
    /// mode, both before any request; [`HttpError::Status`] for a status that is not success after
    /// the retries; [`HttpError::TooLarge`] for a body over `max_bytes`;
    /// [`HttpError::DigestMismatch`] for a body without the expected digest;
    /// [`HttpError::TooManyRedirects`], [`HttpError::InsecureRedirect`], [`HttpError::Timeout`],
    /// [`HttpError::Transport`]; and [`HttpError::Cancelled`].
    pub async fn download_with_progress(
        &self,
        request: &DownloadRequest<'_>,
        cancel: &CancelToken,
        progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
    ) -> Result<Download, HttpError> {
        let mut bytes = Vec::new();
        let streamed = self.stream(request, cancel, progress, &mut bytes).await?;
        Ok(Download {
            bytes,
            sha256: streamed.sha256,
            final_url: streamed.final_url,
        })
    }

    /// Like [`HttpClient::download_with_progress`], with the same checks, progress calls, and
    /// cancellation, but streams the body into `path`, created new with mode 0600.
    ///
    /// A file this call created is left in place when a later check fails: the caller writes into
    /// a private directory it removes on failure.
    ///
    /// # Errors
    ///
    /// As [`HttpClient::download_with_progress`], and [`HttpError::Io`] when the file cannot be
    /// created, written, or synced, also when `path` exists already.
    pub async fn download_to_file(
        &self,
        request: &DownloadRequest<'_>,
        path: &Path,
        cancel: &CancelToken,
        progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
    ) -> Result<DownloadedFile, HttpError> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(HttpError::Io)?;
        let downloaded = self.stream(request, cancel, progress, &mut file).await?;
        file.sync_all().map_err(HttpError::Io)?;
        Ok(downloaded)
    }

    /// The request and body loop that both downloads share: the URL checks, redirects, retries,
    /// limits, hashing, progress, and cancellation, writing the body into `sink` as it arrives.
    async fn stream(
        &self,
        request: &DownloadRequest<'_>,
        cancel: &CancelToken,
        progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
        sink: &mut (dyn Sink + Send),
    ) -> Result<DownloadedFile, HttpError> {
        let mut url = reqwest::Url::parse(request.url).map_err(|_| HttpError::InsecureUrl)?;
        if !https_without_userinfo(&url) {
            return Err(HttpError::InsecureUrl);
        }
        self.policy.require_online(request.url)?;
        // Credentials go only to the URL asked for, its retries included, and are dropped for good
        // at the first redirect, so no host a redirect leads to sees them.
        let mut credentials = request
            .netrc
            .zip(url.host_str())
            .and_then(|(netrc, host)| netrc.credentials_for(host));
        let mut redirects = 0;
        let mut retries = 0;
        'attempt: loop {
            let mut response = self
                .get_with_retries(&url, credentials, cancel, &mut retries)
                .await?;
            if REDIRECTS.contains(&response.status().as_u16()) {
                let location = download_redirect(&url, &response)?;
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    return Err(HttpError::TooManyRedirects);
                }
                url = location;
                credentials = None;
                continue;
            }
            if !response.status().is_success() {
                return Err(HttpError::Status {
                    status: response.status().as_u16(),
                });
            }
            let total = response.content_length();
            if total.is_some_and(|total| total > request.max_bytes) {
                return Err(HttpError::TooLarge {
                    limit: request.max_bytes,
                });
            }
            let final_url = response.url().to_string();
            let mut received: u64 = 0;
            let mut hashes = BodyHashes::new(request.expected.as_ref());
            if retries > 0 {
                sink.restart().map_err(HttpError::Io)?;
                progress(0, total);
            }
            loop {
                let chunk = tokio::select! {
                    () = cancel.cancelled() => return Err(HttpError::Cancelled),
                    chunk = response.chunk() => chunk,
                };
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        if retries + 1 >= self.retry.attempts {
                            return Err(map_error(error));
                        }
                        retries += 1;
                        self.wait(retries, None, cancel).await?;
                        continue 'attempt;
                    }
                };
                let Some(chunk) = chunk else { break };
                received = received.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                if received > request.max_bytes {
                    return Err(HttpError::TooLarge {
                        limit: request.max_bytes,
                    });
                }
                hashes.update(&chunk);
                sink.write(&chunk).map_err(HttpError::Io)?;
                progress(received, total);
                cancel.check().map_err(|_| HttpError::Cancelled)?;
            }
            let sha256 = hashes.finish(request.expected.as_ref())?;
            return Ok(DownloadedFile {
                sha256,
                len: received,
                final_url,
            });
        }
    }

    /// Sends a GET until it gets an answer that is not worth retrying, fails for good, or the
    /// attempts run out; the answer comes back whatever its status.
    async fn get_with_retries(
        &self,
        url: &reqwest::Url,
        credentials: Option<(&str, &str)>,
        cancel: &CancelToken,
        retries: &mut u32,
    ) -> Result<reqwest::Response, HttpError> {
        let build = || {
            let builder = self
                .client
                .get(url.clone())
                .header(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
            match credentials {
                Some((login, password)) => builder.basic_auth(login, Some(password)),
                None => builder,
            }
        };
        self.send_with_retries(&build, self.retry.attempts, cancel, retries)
            .await
    }

    /// Sends the request `build` makes until it gets an answer that is not worth retrying, fails
    /// for good, or `attempts` run out; the answer comes back whatever its status.
    async fn send_with_retries(
        &self,
        build: &dyn Fn() -> reqwest::RequestBuilder,
        attempts: u32,
        cancel: &CancelToken,
        retries: &mut u32,
    ) -> Result<reqwest::Response, HttpError> {
        loop {
            let result = tokio::select! {
                () = cancel.cancelled() => return Err(HttpError::Cancelled),
                result = build().send() => result,
            };
            let retry_after = match result {
                Ok(response)
                    if !retryable_status(response.status().as_u16())
                        || *retries + 1 >= attempts =>
                {
                    return Ok(response);
                }
                Ok(response) => retry_after(&response),
                Err(error) => {
                    if !(error.is_timeout() || error.is_connect()) || *retries + 1 >= attempts {
                        return Err(map_error(error));
                    }
                    None
                }
            };
            *retries += 1;
            self.wait(*retries, retry_after.as_deref(), cancel).await?;
        }
    }
}

/// Where a download's redirect leads: an HTTPS URL without credentials, or an error.
fn download_redirect(
    url: &reqwest::Url,
    response: &reqwest::Response,
) -> Result<reqwest::Url, HttpError> {
    let location = location(url, response).ok_or(HttpError::Status {
        status: response.status().as_u16(),
    })?;
    if !https_without_userinfo(&location) {
        return Err(HttpError::InsecureRedirect);
    }
    Ok(location)
}

/// The URL that `response`'s `Location` names, read against `current`; `None` without one.
fn location(current: &reqwest::Url, response: &reqwest::Response) -> Option<reqwest::Url> {
    response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| current.join(location).ok())
}

/// Whether `url` is HTTPS without user information.
fn https_without_userinfo(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}

/// Where a redirect from `current` leads, when `response` is one with a `Location`: refused
/// when it is not HTTPS, unless the first URL was plain HTTP to a loopback host and so is the
/// hop.
fn redirect_target(
    first: &reqwest::Url,
    current: &reqwest::Url,
    response: &reqwest::Response,
) -> Result<Option<reqwest::Url>, HttpError> {
    if !REDIRECTS.contains(&response.status().as_u16()) {
        return Ok(None);
    }
    let Some(location) = location(current, response) else {
        return Ok(None);
    };
    if !sendable(&location) || (location.scheme() == "http" && first.scheme() != "http") {
        return Err(HttpError::InsecureRedirect);
    }
    Ok(Some(location))
}

/// Whether a request may go to `url`: HTTPS, or HTTP to a loopback host, without user information.
fn sendable(url: &reqwest::Url) -> bool {
    let secure = match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        }),
        _ => false,
    };
    secure && url.username().is_empty() && url.password().is_none()
}

/// `secret` as an `Authorization` value marked sensitive, so reqwest's `Debug` and HPACK leave it
/// out.
fn sensitive(secret: &HeaderSecret) -> Result<HeaderValue, HttpError> {
    let mut value = HeaderValue::from_str(secret.as_str()).map_err(|_| HttpError::Transport {
        reason: "the authorization is not a valid header value".to_owned(),
    })?;
    value.set_sensitive(true);
    Ok(value)
}

/// Reads the body, taken from `budget`: a success's goes to `success`, started again first, and
/// past `max_body` bytes or the budget is [`HttpError::TooLarge`]; any other status's comes back
/// cut to `max_error_body`, since it only adds to the status's message, or past the budget is
/// [`HttpError::TooLarge`]. The inner error is a broken transfer, which the caller may retry.
async fn read_body(
    response: &mut reqwest::Response,
    success: &mut (dyn Sink + Send),
    max_body: u64,
    max_error_body: u64,
    budget: &mut u64,
    cancel: &CancelToken,
) -> Result<Result<Vec<u8>, reqwest::Error>, HttpError> {
    let succeeded = response.status().is_success();
    if succeeded {
        success.restart().map_err(HttpError::Io)?;
    }
    let mut received: u64 = 0;
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            () = cancel.cancelled() => return Err(HttpError::Cancelled),
            chunk = response.chunk() => chunk,
        };
        let chunk = match chunk {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Ok(Ok(body)),
            Err(error) => return Ok(Err(error)),
        };
        let length = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let left = budget.checked_sub(length);
        *budget = left.unwrap_or(0);
        left.ok_or(HttpError::TooLarge { limit: max_body })?;
        if succeeded {
            received = received.saturating_add(length);
            if received > max_body {
                return Err(HttpError::TooLarge { limit: max_body });
            }
            success.write(&chunk).map_err(HttpError::Io)?;
            continue;
        }
        let room = usize::try_from(max_error_body)
            .unwrap_or(usize::MAX)
            .saturating_sub(body.len());
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok(Ok(body));
        }
        body.extend_from_slice(&chunk);
    }
}

/// The headers whose values are visible ASCII, names in lower case, in order.
fn visible_headers(response: &reqwest::Response) -> Vec<(String, String)> {
    response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

/// Whether `status` is a success, 2xx, as reqwest decides it.
fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// The builder every client of Pandra starts from: the policy's TLS configuration and proxies and
/// nothing from the process environment, the timeouts, no `Referer`, and Pandra's user agent.
fn client_builder(
    policy: &NetPolicy,
    timeouts: &TimeoutPolicy,
) -> Result<reqwest::ClientBuilder, HttpError> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured((*policy.tls_config()).clone())
        .no_proxy();
    for proxy in policy.proxies().to_reqwest_for_pandra()? {
        builder = builder.proxy(proxy);
    }
    Ok(builder
        .connect_timeout(timeouts.connect)
        .read_timeout(timeouts.idle)
        // reqwest would send the previous URL, a signed URL's query included, to the next host.
        .referer(false)
        .user_agent(concat!("pandra/", env!("CARGO_PKG_VERSION"))))
}

/// The response's `Retry-After` header, when it is text.
fn retry_after(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Whether a status is worth another try: 408, 429, and 5xx.
fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// The delay before retry `retry` (from 1): `Retry-After` in seconds when the server sent one, up
/// to the policy's maximum, else `base_delay * 2^(retry - 1)` times `jitter`.
fn retry_delay(
    retry: u32,
    retry_after: Option<&str>,
    policy: &RetryPolicy,
    jitter: f64,
) -> Duration {
    if let Some(seconds) = retry_after.and_then(|value| value.trim().parse::<u64>().ok()) {
        return Duration::from_secs(seconds).min(policy.max_retry_after);
    }
    let factor = 2u32.saturating_pow(retry.saturating_sub(1));
    policy.base_delay.saturating_mul(factor).mul_f64(jitter)
}

/// A random factor between 0.5 and 1, so clients that failed together do not retry together.
fn jitter() -> f64 {
    // Without random bytes the delay is merely not spread.
    let bytes = pandra_fs::random_bytes::<4>().unwrap_or([u8::MAX; 4]);
    0.5 + f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX) / 2.0
}

fn map_error(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        return HttpError::Timeout;
    }
    transport(error)
}

/// The error without its URL, which after a redirect is one the server chose, such as a signed
/// one, with the causes reqwest's own message leaves out.
fn transport(error: reqwest::Error) -> HttpError {
    HttpError::Transport {
        reason: pandra_fs::error_chain(&error.without_url()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_rows() {
        let policy = RetryPolicy {
            attempts: 4,
            base_delay: Duration::from_millis(100),
            max_retry_after: Duration::from_secs(60),
        };
        let ms = Duration::from_millis;
        let rows: [(u32, Option<&str>, f64, Duration); 7] = [
            (1, None, 1.0, ms(100)),
            (2, None, 1.0, ms(200)),
            (3, None, 1.0, ms(400)),
            (1, Some("5"), 1.0, Duration::from_secs(5)),
            (1, Some("120"), 1.0, Duration::from_secs(60)),
            (2, Some("soon"), 1.0, ms(200)),
            (2, None, 0.5, ms(100)),
        ];
        for (retry, after, jitter, expected) in rows {
            assert_eq!(
                retry_delay(retry, after, &policy, jitter),
                expected,
                "retry {retry}, Retry-After {after:?}, jitter {jitter}"
            );
        }
    }
}
