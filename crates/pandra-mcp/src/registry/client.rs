//! Requests to an MCP Registry: URLs built from typed names and versions, answers accepted only
//! after their status, size, name, and version are checked.

use std::collections::HashSet;

use pandra_fs::CancelToken;
use pandra_http::{HttpClient, HttpError, Request};
use pandra_package::{
    Digest, MAX_JSON_BYTES, is_https_or_loopback_http, percent_encode, to_canonical_vec,
};
use serde_json::Value;

use crate::RegistryError;

/// The MCP Registry a definition uses when it names none.
pub const DEFAULT_REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io";

/// The key of the registry's own metadata in an entry's `_meta`.
const OFFICIAL_META: &str = "io.modelcontextprotocol.registry/official";

/// A version's status in the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionStatus {
    /// Served and current.
    Active,
    /// Served, but its publisher advises against it.
    Deprecated,
    /// No longer served.
    Deleted,
}

/// One server version as the registry serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    /// The server's name, equal to the one requested.
    pub name: String,
    /// The version, equal to the one requested.
    pub version: String,
    /// The registry's status of the version.
    pub status: VersionStatus,
    /// The `server` object as served.
    pub server: Value,
    /// The JCS bytes of `server`.
    pub canonical: Vec<u8>,
    /// The SHA-256 of `canonical`.
    pub digest: Digest,
}

/// One version in a server's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSummary {
    /// The version text.
    pub version: String,
    /// The registry's status of the version.
    pub status: VersionStatus,
    /// Whether the registry marks it as the latest.
    pub is_latest: bool,
}

/// One server the registry lists at its latest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedServer {
    /// The server's name, matching the registry name rule.
    pub name: String,
    /// The latest version, one path segment.
    pub version: String,
    /// The registry's status of the version, never `deleted`.
    pub status: VersionStatus,
    /// The `server` object as listed.
    pub server: Value,
}

/// One page of the registry's latest servers whose name contains a query.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchPage {
    /// The listed servers that pass the registry's own rules, in the registry's order.
    pub servers: Vec<ListedServer>,
    /// Each dropped item's name, or its JSON text when it has no name, so that an item two
    /// queries return is counted once.
    pub dropped: Vec<String>,
    /// Whether the registry has more servers after this page.
    pub more: bool,
}

/// How many servers a search asks for, the registry's largest page.
const SEARCH_PAGE_SIZE: usize = 100;

/// The pages a server's version listing may take. The MCP Registry answers it in one page.
const MAX_VERSION_PAGES: usize = 100;

/// Reports whether `name` matches the registry name rule `^[a-zA-Z0-9.-]+/[a-zA-Z0-9._-]+$`.
pub fn is_registry_name(name: &str) -> bool {
    let Some((namespace, server)) = name.split_once('/') else {
        return false;
    };
    let namespace_ok = !namespace.is_empty()
        && namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    let server_ok = !server.is_empty()
        && server
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    namespace_ok && server_ok
}

/// Normalizes a registry base URL: an absolute `https` URL, or `http` on a loopback host, with no
/// user information, query, or fragment, and trailing slashes removed.
///
/// # Errors
///
/// [`RegistryError::InvalidBase`] for any other URL.
pub fn normalize_registry_url(url: &str) -> Result<String, RegistryError> {
    let invalid = |reason| RegistryError::InvalidBase {
        url: url.to_owned(),
        reason,
    };
    if !is_https_or_loopback_http(url) {
        return Err(invalid(
            "not an absolute https URL, or http on a loopback host",
        ));
    }
    if url.contains('?') {
        return Err(invalid("a registry URL has no query"));
    }
    Ok(url.trim_end_matches('/').to_owned())
}

/// A client of MCP Registries over the shared HTTP client.
#[derive(Debug)]
pub struct RegistryClient<'a> {
    http: &'a HttpClient,
    cancel: &'a CancelToken,
}

impl<'a> RegistryClient<'a> {
    /// A client sending through `http`, stopped by `cancel`.
    pub fn new(http: &'a HttpClient, cancel: &'a CancelToken) -> Self {
        Self { http, cancel }
    }

    /// One entry by name and version; a version whose status is `deleted` is not found.
    ///
    /// # Errors
    ///
    /// Every [`RegistryError`] but `Cancelled` only when cancelled.
    pub async fn server_entry(
        &self,
        base: &str,
        name: &str,
        version: &str,
    ) -> Result<RegistryEntry, RegistryError> {
        let base = normalize_registry_url(base)?;
        check_name_text(name)?;
        check_version_text(version)?;
        let url = format!(
            "{base}/v0.1/servers/{}/versions/{}",
            percent_encode(name),
            percent_encode(version)
        );
        let mut budget = answer_budget();
        let body = self.get(&url, name, Some(version), &mut budget).await?;
        let server = body
            .get("server")
            .filter(|server| server.is_object())
            .ok_or_else(|| body_error("the answer has no server object"))?;
        let identity = (
            server.get("name").and_then(Value::as_str),
            server.get("version").and_then(Value::as_str),
        );
        if identity != (Some(name), Some(version)) {
            return Err(body_error("the entry names another server or version"));
        }
        let (status, _) = official(&body)?;
        if status == VersionStatus::Deleted {
            return Err(RegistryError::NotFound {
                name: name.to_owned(),
                version: Some(version.to_owned()),
            });
        }
        let canonical = to_canonical_vec(server).map_err(|error| RegistryError::Body {
            reason: error.to_string(),
        })?;
        Ok(RegistryEntry {
            name: name.to_owned(),
            version: version.to_owned(),
            status,
            server: server.clone(),
            digest: Digest::sha256(&canonical),
            canonical,
        })
    }

    /// Every version of a server, following the listing's cursors to its last page.
    ///
    /// # Errors
    ///
    /// As [`RegistryClient::server_entry`]; [`RegistryError::Body`] when the listing takes more
    /// than 100 pages, or its pages more than [`MAX_JSON_BYTES`] together.
    pub async fn versions(
        &self,
        base: &str,
        name: &str,
    ) -> Result<Vec<VersionSummary>, RegistryError> {
        let base = normalize_registry_url(base)?;
        check_name_text(name)?;
        let first = format!("{base}/v0.1/servers/{}/versions", percent_encode(name));
        let mut url = first.clone();
        let mut versions = Vec::new();
        let mut seen = HashSet::new();
        let mut budget = answer_budget();
        for _ in 0..MAX_VERSION_PAGES {
            let page = self.get(&url, name, None, &mut budget).await?;
            for item in listed_servers(&page)? {
                let version = item
                    .get("server")
                    .and_then(|server| server.get("version"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| body_error("a listed server has no version"))?;
                let (status, is_latest) = official(item)?;
                versions.push(VersionSummary {
                    version: version.to_owned(),
                    status,
                    is_latest,
                });
            }
            match next_cursor(&page) {
                // A registry that hands back a cursor it gave before would never end the listing.
                Some(cursor) if !cursor.is_empty() && seen.insert(cursor.to_owned()) => {
                    url = format!("{first}?cursor={}", percent_encode(cursor));
                }
                _ => return Ok(versions),
            }
        }
        Err(body_error(&format!(
            "the version listing has more than {MAX_VERSION_PAGES} pages"
        )))
    }

    /// The newest version of a server, as [`pick_newest`](crate::pick_newest) chooses it, with
    /// its entry.
    ///
    /// # Errors
    ///
    /// As [`RegistryClient::server_entry`]; [`RegistryError::NotFound`] without a version when
    /// no version can be chosen.
    pub async fn newest(&self, base: &str, name: &str) -> Result<RegistryEntry, RegistryError> {
        let versions = self.versions(base, name).await?;
        let Some(pick) = crate::pick_newest(&versions) else {
            return Err(RegistryError::NotFound {
                name: name.to_owned(),
                version: None,
            });
        };
        self.server_entry(base, name, &pick.version).await
    }

    /// One page of the latest servers whose name contains `query`, as the registry matches it.
    /// Items that break the registry's own rules are dropped and named in
    /// [`SearchPage::dropped`]; deleted ones are left out.
    ///
    /// # Errors
    ///
    /// As [`RegistryClient::server_entry`], except that a 404 is
    /// [`RegistryError::Status`]: a search finds no server rather than missing one.
    pub async fn search(&self, base: &str, query: &str) -> Result<SearchPage, RegistryError> {
        let base = normalize_registry_url(base)?;
        let url = format!(
            "{base}/v0.1/servers?search={}&version=latest&limit={SEARCH_PAGE_SIZE}",
            percent_encode(query)
        );
        let mut budget = answer_budget();
        let page = self
            .get(&url, query, None, &mut budget)
            .await
            .map_err(|error| match error {
                RegistryError::NotFound { .. } => RegistryError::Status { status: 404 },
                other => other,
            })?;
        let mut found = SearchPage::default();
        for item in listed_servers(&page)? {
            match listed(item) {
                Some(server) if server.status == VersionStatus::Deleted => {}
                Some(server) => found.servers.push(server),
                None => found.dropped.push(
                    item.get("server")
                        .and_then(|server| server.get("name"))
                        .and_then(Value::as_str)
                        .map_or_else(|| item.to_string(), str::to_owned),
                ),
            }
        }
        found.more = next_cursor(&page).is_some_and(|cursor| !cursor.is_empty());
        Ok(found)
    }

    /// A GET of a JSON object with the registry's status rules, whose body is charged to
    /// `budget`: the bytes left of the [`MAX_JSON_BYTES`] that the operation's answers share.
    async fn get(
        &self,
        url: &str,
        name: &str,
        version: Option<&str>,
        budget: &mut u64,
    ) -> Result<Value, RegistryError> {
        let request = Request {
            headers: &[("Accept", "application/json")],
            ..Request::get(url, *budget)
        };
        let response = self
            .http
            .send_charged(&request, budget, self.cancel)
            .await
            .map_err(|error| match error {
                HttpError::Offline { .. } => RegistryError::Offline,
                HttpError::Cancelled => RegistryError::Cancelled,
                HttpError::TooLarge { .. } => {
                    body_error(&format!("larger than {MAX_JSON_BYTES} bytes"))
                }
                other => RegistryError::Connection(other),
            })?;
        match response.status {
            200 => {}
            401 | 403 => {
                return Err(RegistryError::Authentication {
                    status: response.status,
                });
            }
            404 => {
                return Err(RegistryError::NotFound {
                    name: name.to_owned(),
                    version: version.map(str::to_owned),
                });
            }
            status => return Err(RegistryError::Status { status }),
        }
        let value: Value = serde_json::from_slice(&response.body)
            .map_err(|error| body_error(&format!("not JSON: {error}")))?;
        if !value.is_object() {
            return Err(body_error("the answer is not an object"));
        }
        Ok(value)
    }
}

/// The `servers` array of a listing's page.
fn listed_servers(page: &Value) -> Result<&Vec<Value>, RegistryError> {
    page.get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| body_error("the listing has no servers array"))
}

/// The bytes of answers one operation reads, retried transfers included.
fn answer_budget() -> u64 {
    u64::try_from(MAX_JSON_BYTES).unwrap_or(u64::MAX)
}

/// The cursor a listing's page gives for the next page, if any.
fn next_cursor(page: &Value) -> Option<&str> {
    page.get("metadata")
        .and_then(|metadata| metadata.get("nextCursor"))
        .and_then(Value::as_str)
}

fn body_error(reason: &str) -> RegistryError {
    RegistryError::Body {
        reason: reason.to_owned(),
    }
}

/// A listed item as a server, or `None` when it breaks the registry's rules: no `server` object,
/// a name outside the name rule, a version that is not one path segment, or an unknown status.
fn listed(item: &Value) -> Option<ListedServer> {
    let server = item.get("server").filter(|server| server.is_object())?;
    let name = server
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| is_registry_name(name))?;
    let version = server
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| is_segment(version))?;
    let (status, _) = official(item).ok()?;
    Some(ListedServer {
        name: name.to_owned(),
        version: version.to_owned(),
        status,
        server: server.clone(),
    })
}

/// The status and `isLatest` of the registry's own metadata, `active` and false when absent.
fn official(item: &Value) -> Result<(VersionStatus, bool), RegistryError> {
    let meta = item.get("_meta").and_then(|meta| meta.get(OFFICIAL_META));
    let status = match meta.and_then(|meta| meta.get("status")) {
        None => VersionStatus::Active,
        Some(status) => match status.as_str() {
            Some("active") => VersionStatus::Active,
            Some("deprecated") => VersionStatus::Deprecated,
            Some("deleted") => VersionStatus::Deleted,
            _ => return Err(body_error("an unknown version status")),
        },
    };
    let is_latest = meta
        .and_then(|meta| meta.get("isLatest"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((status, is_latest))
}

/// Reports whether `text` stays one path segment when encoded: not empty, `.`, or `..`, which a
/// URL parser removes even encoded, and without a control byte.
fn is_segment(text: &str) -> bool {
    !matches!(text, "" | "." | "..") && !text.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Refuses a name that is not one path segment.
fn check_name_text(name: &str) -> Result<(), RegistryError> {
    if is_segment(name) {
        return Ok(());
    }
    Err(RegistryError::InvalidName {
        name: name.to_owned(),
    })
}

/// Refuses a version that is not one path segment.
fn check_version_text(version: &str) -> Result<(), RegistryError> {
    if is_segment(version) {
        return Ok(());
    }
    Err(RegistryError::InvalidVersion {
        version: version.to_owned(),
    })
}
