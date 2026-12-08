//! `pandra search --mcp`: the MCP Registry's latest servers whose name contains a term, ranked so
//! the server the term most likely means comes first.

use std::collections::{BTreeMap, BTreeSet};

use pandra_mcp::{ListedServer, RegistryClient, RegistryError, SearchPage, VersionStatus};
use pandra_package::Untrusted;
use pandra_protocol::{
    CommandLine, ErrorCode, Event, Issue, IssueCode, McpSearchDocument, Phase, SCHEMA_VERSION,
    SearchedMethod, SearchedServer, SearchedStatus,
};
use serde_json::{Value, json};

use crate::edit::{McpInput, derive_name};
use crate::mcp_registry::{methods_of, registry_failure};
use crate::net::Net;
use crate::{Context, OpError, Remediation};

/// The fewest characters a trimmed term has.
pub(crate) const MIN_TERM_CHARS: usize = 3;

/// What `pandra search --mcp` searches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSearchRequest {
    /// The term, as given.
    pub term: String,
    /// The most servers listed.
    pub limit: usize,
}

/// Searches the MCP Registry for `request.term`.
///
/// # Errors
///
/// `usage_error` for a term under three characters; `offline_unavailable` in offline mode; the
/// registry's errors otherwise.
pub async fn search_mcp(
    cx: &Context,
    request: McpSearchRequest,
) -> Result<McpSearchDocument, OpError> {
    search(cx, &Net::new(cx), &request.term, request.limit).await
}

/// The servers whose name contains the trimmed `term`, ranked, at most `limit` of them.
pub(crate) async fn search(
    cx: &Context,
    net: &Net<'_>,
    term: &str,
    limit: usize,
) -> Result<McpSearchDocument, OpError> {
    let term = term.trim();
    if term.chars().count() < MIN_TERM_CHARS {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "the search term \"{}\" needs at least {MIN_TERM_CHARS} characters",
                Untrusted(term)
            ),
        ));
    }
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(format!("MCP Registry servers matching {term}")),
    });
    let registry_url = cx.default_registry_url().to_owned();
    let client = RegistryClient::new(net.http()?, cx.cancel());
    let queries = queries(term);
    let pages = if let [query] = queries.as_slice() {
        vec![client.search(&registry_url, query).await]
    } else {
        let (a, b, c, d) = tokio::join!(
            client.search(&registry_url, &queries[0]),
            client.search(&registry_url, &queries[1]),
            client.search(&registry_url, &queries[2]),
            client.search(&registry_url, &queries[3]),
        );
        vec![a, b, c, d]
    };
    let pages = pages
        .into_iter()
        .collect::<Result<Vec<SearchPage>, _>>()
        .map_err(|error| search_error(term, &error))?;
    let more = pages.iter().any(|page| page.more);
    let dropped: BTreeSet<&str> = pages
        .iter()
        .flat_map(|page| page.dropped.iter().map(String::as_str))
        .collect();
    let mut warnings = Vec::new();
    if !dropped.is_empty() {
        warnings.push(Issue {
            code: IssueCode::McpRegistryEntriesSkipped,
            message: format!(
                "the MCP Registry listed {} servers whose name or version is invalid; they are not shown",
                dropped.len()
            ),
            details: Some(json!({"count": dropped.len()})),
        });
    }
    let ranked = rank(
        term,
        pages.into_iter().flat_map(|page| page.servers).collect(),
    );
    let truncated = more || ranked.len() > limit;
    Ok(McpSearchDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        registry_url,
        term: term.to_owned(),
        servers: ranked.into_iter().take(limit).map(searched).collect(),
        truncated,
        warnings,
    })
}

/// The error of a failed search query.
fn search_error(term: &str, error: &RegistryError) -> OpError {
    if matches!(error, RegistryError::Offline) {
        return OpError::new(
            ErrorCode::OfflineUnavailable,
            "the search needs the MCP Registry, and --offline forbids it",
        );
    }
    let subject = format!("MCP Registry search for \"{}\"", Untrusted(term));
    registry_failure(&subject, term, None, error)
}

/// A listed server as the document shows it.
fn searched(listed: ListedServer) -> SearchedServer {
    let text = |pointer: &str| {
        listed
            .server
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let methods = methods_of(&listed.server)
        .iter()
        .map(|method| {
            let support = pandra_package::support(method);
            SearchedMethod {
                id: method.id.as_str().to_owned(),
                supported: support.is_supported(),
                reasons: support
                    .unsupported()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            }
        })
        .collect();
    SearchedServer {
        title: text("/title"),
        description: text("/description"),
        repository_url: text("/repository/url"),
        methods,
        status: match listed.status {
            VersionStatus::Deprecated => SearchedStatus::Deprecated,
            _ => SearchedStatus::Active,
        },
        name: listed.name,
        version: listed.version,
    }
}

/// A server's `NAME VERSION METHODS DESCRIPTION` cells, unescaped: the version ends with
/// ` (deprecated)` for a deprecated one.
#[must_use]
pub fn search_cells(server: &SearchedServer) -> [String; 4] {
    let mut version = server.version.clone();
    if server.status == SearchedStatus::Deprecated {
        version.push_str(" (deprecated)");
    }
    [
        server.name.clone(),
        version,
        short_methods(server),
        server.description.clone().unwrap_or_default(),
    ]
}

/// The METHODS cell: the distinct kinds of the supported methods, or `none supported`.
#[must_use]
pub(crate) fn short_methods(server: &SearchedServer) -> String {
    let mut kinds: Vec<&str> = Vec::new();
    for method in server.methods.iter().filter(|method| method.supported) {
        let kind = method.id.split(':').next().unwrap_or(&method.id);
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if kinds.is_empty() {
        "none supported".to_owned()
    } else {
        kinds.join(", ")
    }
}

/// The step `pandra search --mcp TERM`, which `description` explains.
pub(crate) fn search_step(term: &str, description: &str) -> Remediation {
    Remediation {
        command: CommandLine::new(["pandra", "search", "--mcp", term]),
        needs_user: false,
        description: description.to_owned(),
    }
}

/// The registry queries for `term`: the term alone when it holds `/` or `.`, otherwise also the
/// forms that match it as a name's segment, so a server named after it is never cut by the
/// registry's page size.
fn queries(term: &str) -> Vec<String> {
    if term.contains(['/', '.']) {
        vec![term.to_owned()]
    } else {
        vec![
            term.to_owned(),
            format!("/{term}"),
            format!(".{term}/"),
            format!(".{term}."),
        ]
    }
}

/// The owner of a name's namespace: the third label of `io.github.<owner>`, otherwise the second.
fn owner(name: &str) -> Option<&str> {
    let namespace = name
        .split_once('/')
        .map_or(name, |(namespace, _)| namespace);
    let mut labels = namespace.split('.');
    let first = labels.next()?;
    let second = labels.next()?;
    if first == "io" && second == "github" {
        labels.next()
    } else {
        Some(second)
    }
}

/// `servers` without repeats, in rank order: the exact name, the namespace owner, the derived
/// table name, a name part starting with the term, then the rest, each group in name order.
fn rank(term: &str, servers: Vec<ListedServer>) -> Vec<ListedServer> {
    let lowered = term.to_lowercase();
    let group = |name: &str| -> u8 {
        let part = name.split_once('/').map_or(name, |(_, part)| part);
        let derived = derive_name(&McpInput::Registry {
            name: name.to_owned(),
            version: None,
        });
        if term.contains('/') && name == term {
            0
        } else if owner(name).is_some_and(|owner| owner.eq_ignore_ascii_case(term)) {
            1
        } else if derived.is_some_and(|derived| derived.as_str() == lowered) {
            2
        } else if part.to_lowercase().starts_with(&lowered) {
            3
        } else {
            4
        }
    };
    let mut unique = BTreeMap::new();
    for server in servers {
        unique.entry(server.name.clone()).or_insert(server);
    }
    let mut ranked: Vec<(u8, ListedServer)> = unique
        .into_values()
        .map(|server| (group(&server.name), server))
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    ranked.into_iter().map(|(_, server)| server).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(name: &str) -> ListedServer {
        ListedServer {
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            status: VersionStatus::Active,
            server: json!({"name": name}),
        }
    }

    fn ranked(term: &str, names: &[&str]) -> Vec<String> {
        rank(term, names.iter().map(|name| listed(name)).collect())
            .into_iter()
            .map(|server| server.name)
            .collect()
    }

    #[test]
    fn queries_rows() {
        assert_eq!(
            queries("stripe"),
            ["stripe", "/stripe", ".stripe/", ".stripe."]
        );
        assert_eq!(queries("upstash/context7"), ["upstash/context7"]);
        assert_eq!(queries("io.github"), ["io.github"]);
    }

    #[test]
    fn rank_rows() {
        assert_eq!(
            ranked(
                "github",
                &[
                    "io.github.acme/github-tools",
                    "io.github.github/github-mcp-server",
                    "com.example/github",
                    "io.github.x/my-github",
                ]
            ),
            [
                "io.github.github/github-mcp-server",
                "com.example/github",
                "io.github.acme/github-tools",
                "io.github.x/my-github",
            ]
        );
        assert_eq!(
            ranked(
                "stripe",
                &[
                    "eu.nordicmcp/stripe",
                    "com.stripe/mcp",
                    "app.vercel.stripecheckup/stripecheckup",
                ]
            ),
            [
                "com.stripe/mcp",
                "eu.nordicmcp/stripe",
                "app.vercel.stripecheckup/stripecheckup",
            ]
        );
        assert_eq!(
            ranked("figma", &["ai.figmatic/figma-tools", "com.figma.mcp/mcp"])[0],
            "com.figma.mcp/mcp"
        );
        assert_eq!(
            ranked("foo", &["com.bar/foo-x", "io.github.Foo/x"])[0],
            "io.github.Foo/x"
        );
        assert_eq!(
            ranked(
                "acme/notes",
                &["aacme/notes", "io.github.acme/notes", "acme/notes"]
            )[0],
            "acme/notes"
        );
        assert_eq!(ranked("dup", &["a.b/dup", "a.b/dup"]), ["a.b/dup"]);
        assert_eq!(
            ranked("notes", &["b.x/notes-two", "a.x/notes-one"]),
            ["a.x/notes-one", "b.x/notes-two"]
        );
    }
}
