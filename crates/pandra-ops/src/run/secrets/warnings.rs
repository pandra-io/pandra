//! The secret proxy's events as the run's warnings: each kind once per origin, and the misplaced
//! placeholders and rejected credentials of a VM run.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use pandra_package::Untrusted;
use pandra_protocol::{Event, Issue, IssueCode};
use pandra_proxy::{ConnectionFailure, Origin, Placeholder, ProxyEvents};
use serde_json::json;

use crate::EventSink;
use crate::run::vm::login::KeeperHandle;

/// Turns the proxy's connection failures into warnings, once per kind and origin, so a tool that
/// probes does not flood the output.
#[derive(Debug)]
pub(crate) struct ProxyWarnings {
    sink: Arc<dyn EventSink>,
    seen: Mutex<BTreeSet<(&'static str, Origin)>>,
    /// How a warning names the MCP server at each origin.
    servers: BTreeMap<Origin, String>,
    /// The hosts a misplaced placeholder was reported for; only decrypted origins report one, so
    /// the run's bindings bound it.
    misplaced: Mutex<BTreeSet<String>>,
    /// The keeper of a VM run's host login, which hears of each rejected credential.
    keeper: OnceLock<KeeperHandle>,
}

impl ProxyWarnings {
    /// Warnings into `sink` that name the MCP server of `servers` at each origin.
    pub(crate) fn new(sink: Arc<dyn EventSink>, servers: Vec<(Origin, String)>) -> Self {
        Self {
            sink,
            seen: Mutex::new(BTreeSet::new()),
            servers: servers.into_iter().collect(),
            misplaced: Mutex::new(BTreeSet::new()),
            keeper: OnceLock::new(),
        }
    }

    /// Hands each rejected credential to `keeper` from now on.
    pub(crate) fn keep(&self, keeper: KeeperHandle) {
        // A run sets one keeper; a second would be the same run's again.
        let _ = self.keeper.set(keeper);
    }
}

impl ProxyEvents for ProxyWarnings {
    fn connection_failed(&self, failure: ConnectionFailure) {
        let key = match &failure {
            ConnectionFailure::Failed { origin, .. } => ("failed", origin.clone()),
            ConnectionFailure::CrossOriginRedirect { origin, .. } => ("redirected", origin.clone()),
        };
        let first = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key);
        if first {
            let issue = match &failure {
                ConnectionFailure::CrossOriginRedirect { origin, location } => {
                    match self.servers.get(origin) {
                        Some(server) => redirected_server(server, origin, location),
                        None => issue_of(&failure),
                    }
                }
                ConnectionFailure::Failed { .. } => issue_of(&failure),
            };
            self.sink.emit(Event::Warning(issue));
        }
    }

    fn credential_rejected(&self, placeholder: &Placeholder) {
        if let Some(keeper) = self.keeper.get() {
            keeper.rejected(placeholder);
        }
    }

    fn placeholder_misplaced(&self, host: &str) {
        let first = self
            .misplaced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_owned());
        if first {
            self.sink.emit(Event::Warning(Issue {
                code: IssueCode::PlaceholderMisplaced,
                message: format!(
                    "a placeholder for another host was sent to {} and passed on unchanged",
                    Untrusted(host)
                ),
                details: Some(json!({ "host": host })),
            }));
        }
    }
}

/// The warning for one failure; the reason and the location are text a server or the network
/// chose, so they reach the message only escaped.
fn issue_of(failure: &ConnectionFailure) -> Issue {
    match failure {
        ConnectionFailure::Failed { origin, reason } => Issue {
            code: IssueCode::SecretProxyConnectionFailed,
            message: format!(
                "a connection to {} through Pandra's secret proxy failed: {}",
                Untrusted(origin),
                Untrusted(reason)
            ),
            details: Some(json!({ "origin": origin.to_string(), "reason": reason })),
        },
        ConnectionFailure::CrossOriginRedirect { origin, location } => Issue {
            code: IssueCode::SecretProxyRedirected,
            message: format!(
                "a request to {} was redirected to {}, another origin, which receives no secret",
                Untrusted(origin),
                Untrusted(location)
            ),
            details: Some(json!({ "origin": origin.to_string(), "location": location })),
        },
    }
}

/// The warning for an MCP server that redirected to another origin (mcp.md, Remote servers);
/// `server` is already escaped, and the location is text the server chose.
fn redirected_server(server: &str, origin: &Origin, location: &str) -> Issue {
    Issue {
        code: IssueCode::SecretProxyRedirected,
        message: format!(
            "{server} redirected to {}, another origin, which receives no secret.",
            Untrusted(location)
        ),
        details: Some(json!({
            "origin": origin.to_string(),
            "location": location,
            "identity": ["If the server has moved, the agent needs its new URL; until then, a replacement can point at it (`pandra config mcp set --url`)."],
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keeps every event.
    #[derive(Debug, Default)]
    struct Recorded(Mutex<Vec<Event>>);

    impl EventSink for Recorded {
        fn emit(&self, event: Event) {
            self.0.lock().expect("not poisoned").push(event);
        }
    }

    impl Recorded {
        fn warnings(&self) -> Vec<Issue> {
            self.0
                .lock()
                .expect("not poisoned")
                .iter()
                .filter_map(|event| match event {
                    Event::Warning(issue) => Some(issue.clone()),
                    _ => None,
                })
                .collect()
        }
    }

    fn origin(url: &str) -> Origin {
        Origin::from_url(url).expect("origin")
    }

    #[test]
    fn proxy_warnings_emit_once_per_kind_and_origin() {
        let sink = Arc::new(Recorded::default());
        let warnings = ProxyWarnings::new(Arc::<Recorded>::clone(&sink), Vec::new());
        let failed = |url: &str, reason: &str| ConnectionFailure::Failed {
            origin: origin(url),
            reason: reason.to_owned(),
        };
        warnings.connection_failed(failed("https://a.example/", "x\u{1b}[0m"));
        warnings.connection_failed(failed("https://a.example/", "again"));
        warnings.connection_failed(failed("https://b.example/", "refused"));
        warnings.connection_failed(ConnectionFailure::CrossOriginRedirect {
            origin: origin("https://a.example/"),
            location: "https://c.example/x\u{1b}[0m".to_owned(),
        });
        let issues = sink.warnings();
        let codes: Vec<IssueCode> = issues.iter().map(|issue| issue.code).collect();
        assert_eq!(
            codes,
            [
                IssueCode::SecretProxyConnectionFailed,
                IssueCode::SecretProxyConnectionFailed,
                IssueCode::SecretProxyRedirected,
            ]
        );
        assert_eq!(
            issues[0].details,
            Some(json!({ "origin": "https://a.example", "reason": "x\u{1b}[0m" }))
        );
        assert!(
            !issues[0].message.contains('\u{1b}'),
            "the reason is escaped: {:?}",
            issues[0].message
        );
        assert_eq!(
            issues[1].details,
            Some(json!({ "origin": "https://b.example", "reason": "refused" }))
        );
        assert_eq!(
            issues[2].details,
            Some(
                json!({ "origin": "https://a.example", "location": "https://c.example/x\u{1b}[0m" })
            )
        );
        assert!(
            !issues[2].message.contains('\u{1b}'),
            "the location is escaped: {:?}",
            issues[2].message
        );
    }

    #[test]
    fn a_redirected_mcp_server_is_named() {
        let sink = Arc::new(Recorded::default());
        let warnings = ProxyWarnings::new(
            Arc::<Recorded>::clone(&sink),
            vec![(
                origin("https://mcp.example/"),
                "MCP server \"github\" of x".to_owned(),
            )],
        );
        warnings.connection_failed(ConnectionFailure::CrossOriginRedirect {
            origin: origin("https://mcp.example/"),
            location: "https://moved.example/mcp".to_owned(),
        });
        let issues = sink.warnings();
        let [issue] = issues.as_slice() else {
            panic!("one warning: {issues:?}");
        };
        assert_eq!(issue.code, IssueCode::SecretProxyRedirected);
        assert_eq!(
            issue.message,
            "MCP server \"github\" of x redirected to https://moved.example/mcp, another origin, which receives no secret."
        );
        assert_eq!(
            issue
                .details
                .as_ref()
                .and_then(|details| details["identity"][0].as_str()),
            Some(
                "If the server has moved, the agent needs its new URL; until then, a replacement can point at it (`pandra config mcp set --url`)."
            )
        );
    }
}
