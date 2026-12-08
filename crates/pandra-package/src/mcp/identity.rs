//! Server identities: the method and the inputs of its URL, which decide where a server's values
//! go, and the destination that allowed-server records and approvals compare.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::method::{Method, MethodBody, MethodId};
use super::support::{Execution, InputFields, RemoteExecution, support};
use super::template::{Template, bundle_fixed_arguments, expand_remote, fixed_arguments};
use crate::Digest;
use crate::uri::{Authority, UriHost};

/// The method and URL-expansion inputs used to decide a server's destination; versions excluded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerIdentity {
    /// The method's id, which carries no version.
    pub method: MethodId,
    /// A remote's URL template as written; `None` for a package.
    pub url: Option<String>,
    /// The default of each input, by name; the first occurrence wins.
    pub defaults: BTreeMap<String, String>,
    /// The value an author fixed for each input, by name; the first occurrence wins.
    pub fixed: BTreeMap<String, String>,
    /// A package method's arguments as [`fixed_arguments`] writes them with no input supplied:
    /// author-fixed values and defaults as written, and a bundled server's as
    /// [`bundle_fixed_arguments`] writes them; empty for a remote, a command, or a method Pandra
    /// cannot run.
    pub arguments: Vec<String>,
    /// The digest of a bundled server's code; `None` for any other method.
    pub bundle: Option<Digest>,
}

/// What a local server runs or which origin a remote server connects to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Destination {
    /// A local server, by its method's id and its arguments without the user's values.
    Runs {
        /// The method's id, which carries no version.
        method: MethodId,
        /// The arguments, as [`ServerIdentity::arguments`] holds them.
        arguments: Vec<String>,
    },
    /// A remote server, by the origin of its expanded URL.
    ConnectsTo(Origin),
    /// A bundled server, by the digest of its code, which covers its command line.
    Bundled {
        /// The digest of the server's directory.
        digest: Digest,
    },
}

/// The normalized URL origin, or the URL text when it cannot be expanded or parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Origin(String);

impl Origin {
    /// The origin of `url`: the scheme, the host, and the port unless it is the scheme's default,
    /// for an `http` or `https` URL that section 4.3 accepts; any other text stays as written.
    pub fn from_url(url: &str) -> Self {
        Self::parse(url).unwrap_or_else(|| Self(url.to_owned()))
    }

    /// The origin of `url`, or `None` when `url` is not an `http` or `https` URL section 4.3
    /// accepts.
    pub fn parse(url: &str) -> Option<Origin> {
        origin_of(url).map(Self)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `scheme://host[:port]` of an expanded URL, the default port left out.
fn origin_of(url: &str) -> Option<String> {
    // The checked URL has its host in the one spelling origins compare.
    let url = super::template::check_url(url.to_owned()).ok()?;
    let (scheme, rest, default_port) = if let Some(rest) = url.strip_prefix("https://") {
        ("https", rest, 443)
    } else {
        ("http", url.strip_prefix("http://")?, 80)
    };
    let (authority, _) = Authority::split(rest)?;
    let host = match authority.host {
        UriHost::Ipv6(text) => format!("[{text}]"),
        UriHost::Name(name) => name.to_owned(),
    };
    let port = authority
        .port
        // The URL check accepted the port, so its digits are a number below 65536.
        .and_then(|digits| digits.parse::<u16>().ok())
        .filter(|port| *port != default_port);
    Some(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

impl ServerIdentity {
    /// Represents every method, supported or not, so approvals never omit a server: the body is
    /// read leniently, and `support` is asked only for a package's arguments, so nothing in the
    /// body can make this fail.
    pub fn of(method: &Method) -> ServerIdentity {
        // Arguments that cannot be written within the expansion bound are a method Pandra
        // cannot run, which no run starts.
        let (arguments, bundle) = match support(method).execution() {
            Some(Execution::Package(package)) => (
                fixed_arguments(package, &BTreeSet::new()).unwrap_or_default(),
                None,
            ),
            Some(Execution::Bundle(bundle)) => (
                bundle_fixed_arguments(bundle, &BTreeSet::new()).unwrap_or_default(),
                Some(*bundle.digest()),
            ),
            _ => (Vec::new(), None),
        };
        let mut identity = ServerIdentity {
            method: method.id.clone(),
            url: None,
            defaults: BTreeMap::new(),
            fixed: BTreeMap::new(),
            arguments,
            bundle,
        };
        let body = match &method.body {
            MethodBody::Package(body) => body,
            MethodBody::Remote(body) => {
                identity.url = body.get("url").and_then(Value::as_str).map(str::to_owned);
                body
            }
            MethodBody::Bundle(_) => return identity,
        };
        for key in ["packageArguments", "environmentVariables", "headers"] {
            let elements = body.get(key).and_then(Value::as_array);
            for element in elements.into_iter().flatten() {
                let Some(element) = element.as_object() else {
                    continue;
                };
                // A positional argument is named by its hint, as `InputProblem` names it; every
                // other element by its name.
                let positional = element.get("type").and_then(Value::as_str) == Some("positional");
                let field = if positional { "valueHint" } else { "name" };
                let name = element.get(field).and_then(Value::as_str);
                // An element is itself an input only when its value is absent or holds no
                // placeholder, as the run reads it; a template's own default is never used, so
                // it must not stand in for a URL variable of the same name.
                let value = element.get("value").and_then(Value::as_str);
                let is_input = value.is_none_or(|value| {
                    Template::parse(value).is_ok_and(|t| t.placeholders().next().is_none())
                });
                // A positional argument without a hint is no input; its text is in `arguments`.
                if let Some(name) = name.filter(|_| is_input) {
                    if let Some(default) = element.get("default").and_then(Value::as_str) {
                        insert_first(&mut identity.defaults, name, default);
                    }
                    // An element's own value without a placeholder is fixed by the author.
                    if let Some(value) = value {
                        insert_first(&mut identity.fixed, name, value);
                    }
                }
                identity.variables(element);
            }
        }
        if matches!(method.body, MethodBody::Remote(_)) {
            identity.variables(body);
        }
        identity
    }

    /// Adds the defaults and fixed values of the `variables` map of `holder`.
    fn variables(&mut self, holder: &Map<String, Value>) {
        let Some(variables) = holder.get("variables").and_then(Value::as_object) else {
            return;
        };
        for (name, entry) in variables {
            if let Some(default) = entry.get("default").and_then(Value::as_str) {
                insert_first(&mut self.defaults, name, default);
            }
            if let Some(value) = entry.get("value").and_then(Value::as_str) {
                insert_first(&mut self.fixed, name, value);
            }
        }
    }

    /// Where the server's values go: the digest of a bundled server's code, the method and its
    /// arguments for another local server, and the origin of [`Self::shown_url`] for a remote
    /// one, so that a changed default or fixed value of a URL that cannot be expanded still
    /// changes the destination. Only the URL's inputs count.
    pub fn destination(&self) -> Destination {
        if let Some(digest) = self.bundle {
            return Destination::Bundled { digest };
        }
        match self.shown_url() {
            Some(url) => Destination::ConnectsTo(Origin::from_url(&url)),
            None => Destination::Runs {
                method: self.method.clone(),
                arguments: self.arguments.clone(),
            },
        }
    }

    /// The URL a remote server connects to, its placeholders filled with the fixed values over
    /// the defaults; a URL those cannot expand is its template followed by the values its
    /// placeholders have (`https://{host}.example/mcp{suffix} (host=acme)`). `None` for a local
    /// server.
    pub fn shown_url(&self) -> Option<String> {
        let url = self.url.as_ref()?;
        Some(self.expanded_url(url).unwrap_or_else(|| {
            let values: BTreeMap<String, &String> =
                Template::parse(url).map_or_default(|template| {
                    template
                        .placeholders()
                        .filter_map(|name| Some((name.to_owned(), self.value_of(name)?)))
                        .collect()
                });
            if values.is_empty() {
                return url.clone();
            }
            let pairs: Vec<String> = values
                .into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            format!("{url} ({})", pairs.join(", "))
        }))
    }

    /// The fixed value of the input `name`, else its default.
    fn value_of(&self, name: &str) -> Option<&String> {
        self.fixed.get(name).or_else(|| self.defaults.get(name))
    }

    /// `url` expanded through the bounded URL expansion, each placeholder required and given its
    /// fixed value, else its default.
    fn expanded_url(&self, url: &str) -> Option<String> {
        let template = Template::parse(url).ok()?;
        let variables = template
            .placeholders()
            .map(|name| {
                let value = self.value_of(name);
                let fields = InputFields {
                    is_required: true,
                    default: value.cloned(),
                    ..InputFields::default()
                };
                (name.to_owned(), fields)
            })
            .collect();
        let execution = RemoteExecution::url_only(url, variables);
        expand_remote(&execution, &BTreeMap::new(), "")
            .ok()
            .map(|expanded| expanded.url)
    }
}

/// Inserts `name -> value` unless `name` is there already.
fn insert_first(map: &mut BTreeMap<String, String>, name: &str, value: &str) {
    map.entry(name.to_owned())
        .or_insert_with(|| value.to_owned());
}
