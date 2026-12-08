//! MCP servers, their execution methods, and method ids (specification sections 4, 4.1, and 4.4).

use std::collections::BTreeSet;
use std::fmt;

use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};

use super::bundle::{BundleExecution, BundleManifest, BundleRef};
use super::support::{self, ImageRef, RegistryType, RemoteTransport, Support, Unsupported};
use crate::digest::Digest;
use crate::display::Untrusted;

/// The id of a bundled server's one method (section 4.5).
pub const BUNDLE_METHOD: &str = "bundle";

/// An entry of `mcpServers`: its execution methods, the default method, and its registry origin,
/// or the code it bundles.
///
/// A bundled server is written `{"bundle": {"digest": ...}}`, with `required` when `true`, and
/// nothing else. Read from `agent.json` alone it has no method and the default
/// [`BUNDLE_METHOD`]; a reader of the package attaches its one method from the bundle's
/// `manifest.json` with [`McpServer::attach_bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    /// The execution methods, in the author's display order.
    pub methods: Vec<Method>,
    /// The id of the author's default method.
    pub default: MethodId,
    /// The MCP Registry entry the methods were copied from, or `None` when the producer wrote them.
    pub registry: Option<RegistryRef>,
    /// The code the package carries for the server, in `mcp/<name>/`, or `None` for a server
    /// that runs a package or connects to a remote.
    pub bundle: Option<BundleRef>,
    /// Whether the agent cannot do its job without this server; written only when `true`.
    pub required: bool,
}

impl McpServer {
    /// Checks the rules a server's methods must follow (sections 3 and 4.1).
    ///
    /// Every method must have the id its body derives, and `default` must name one of them. A
    /// method copied from a registry entry may be unsupported, even with fields the `server.json`
    /// schema does not allow, and may share its id with another method, since the registry lets an
    /// entry list the same method twice; such methods are unsupported (see [`Self::support_of`]).
    /// In a server without `registry`, whose producer wrote the bodies, ids must be unique and
    /// every method must be supported (see [`support`](crate::support)) and omit fields equal to
    /// their default and empty arrays and objects.
    ///
    /// # Errors
    ///
    /// Returns the first rule broken, checking the methods in order and `default` last; for a
    /// method of a server without `registry`, the first reason it cannot run comes before the
    /// fields it writes with their default.
    pub fn validate(&self) -> Result<(), McpError> {
        // A bundled server's one method comes from its manifest, which reading it checked.
        if self.bundle.is_some() {
            return Ok(());
        }
        let mut ids = BTreeSet::new();
        for method in &self.methods {
            let expected = MethodId::for_body(&method.body)?;
            if method.id != expected {
                return Err(McpError::IdMismatch {
                    id: method.id.clone(),
                    expected,
                });
            }
            if self.registry.is_some() {
                continue;
            }
            if !ids.insert(&method.id) {
                return Err(McpError::DuplicateId {
                    id: method.id.clone(),
                });
            }
            let reading = support::read(method);
            let reason = reading.support.unsupported().first().cloned();
            if let Some(problem) = reason
                .map(BodyProblem::Unsupported)
                .or_else(|| reading.problems.into_iter().next())
            {
                return Err(McpError::Invalid {
                    id: method.id.clone(),
                    problem,
                });
            }
        }
        self.select(None).map(|_| ())
    }

    /// Returns the method to run: the one the user chose, or the default without a choice
    /// (section 4.4).
    ///
    /// This does not check whether the method is supported; callers check
    /// [`support`](crate::support) before running it.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::UnknownChoice`] when `choice` names no method of this server, and
    /// [`McpError::UnknownDefault`] when there is no choice and `default` names no method.
    pub fn select(&self, choice: Option<&MethodId>) -> Result<&Method, McpError> {
        let find = |id: &MethodId| self.methods.iter().find(|method| method.id == *id);
        match choice {
            Some(choice) => find(choice).ok_or_else(|| McpError::UnknownChoice {
                choice: choice.clone(),
            }),
            None => find(&self.default).ok_or_else(|| McpError::UnknownDefault {
                default: self.default.clone(),
            }),
        }
    }

    /// Gives a bundled server its one method, which runs the code `manifest` describes; a server
    /// without `bundle` is left as it is.
    pub fn attach_bundle(&mut self, manifest: BundleManifest) {
        if let Some(bundle) = &self.bundle {
            let execution = BundleExecution::new(manifest, bundle.digest);
            self.methods = vec![Method {
                id: MethodId::from(BUNDLE_METHOD),
                body: MethodBody::Bundle(Box::new(execution)),
            }];
        }
    }

    /// Builds the typed view of `method`, one of this server's methods, and decides whether it
    /// can be run: [`support`](crate::support) plus the one reason that needs the other methods,
    /// an id that another method of this server also has (section 4.1), which no selection or
    /// grant could tell apart.
    pub fn support_of(&self, method: &Method) -> Support {
        let support = support::support(method);
        let repeated = self
            .methods
            .iter()
            .filter(|other| other.id == method.id)
            .count()
            > 1;
        if repeated {
            support.and_unsupported(Unsupported::DuplicateId(method.id.clone()))
        } else {
            support
        }
    }
}

/// One way to run a server: a local package or a remote endpoint, and its id.
///
/// It is serialized as an object with `id` and exactly one of `package` and `remote`, and no
/// other key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    /// The id, which must equal [`MethodId::for_body`] of `body`.
    pub id: MethodId,
    /// What runs.
    pub body: MethodBody,
}

/// The body of a method: a package or a remote kept as JSON, so that fields this implementation
/// does not know survive unchanged, or a bundled server's code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodBody {
    /// A `server.json` `Package`, run locally.
    Package(Map<String, Value>),
    /// A `server.json` `RemoteTransport`.
    Remote(Map<String, Value>),
    /// A bundled server's code, from its `manifest.json` (section 4.5).
    Bundle(Box<BundleExecution>),
}

/// The id of a method, derived from its body, such as `npm:@modelcontextprotocol/server-time`.
///
/// Any string converts into a `MethodId`, so that a user's choice can be compared with a server's
/// methods; [`McpServer::validate`] checks that each method's id is the one its body derives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MethodId(String);

impl MethodId {
    /// Derives the id of `body` (section 4.1).
    ///
    /// A package's id is `<registryType>:<identifier>`, where an `oci` identifier loses its tag and
    /// digest; a remote's id is `remote:<url>`, with the URL exactly as written. The id carries the
    /// transport when it is not the default of its kind (`stdio` for a package, `streamable-http`
    /// for a remote): `#` and the transport `type` follow, as in `npm:@acme/x#sse`. A transport
    /// `type` that is missing or not a string, which the `server.json` schema does not allow,
    /// leaves a bare `#`, an id no method with a type can have, so that the method is shown as
    /// unsupported rather than mistaken for the default transport.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::IdUnderivable`] when `registryType`, `identifier`, or `url` is missing
    /// or not a string.
    pub fn for_body(body: &MethodBody) -> Result<Self, McpError> {
        fn text<'v>(map: &'v Map<String, Value>, field: &'static str) -> Result<&'v str, McpError> {
            map.get(field)
                .and_then(Value::as_str)
                .ok_or(McpError::IdUnderivable { field })
        }
        /// The `#<transport>` suffix of an id whose transport `type` is `kind`, empty for `default`.
        fn suffix(kind: Option<&str>, default: &str) -> String {
            match kind {
                Some(kind) if kind == default => String::new(),
                Some(kind) => format!("#{kind}"),
                None => "#".to_owned(),
            }
        }
        let id = match body {
            MethodBody::Package(package) => {
                let registry_type = text(package, "registryType")?;
                let identifier = text(package, "identifier")?;
                let kind = package
                    .get("transport")
                    .and_then(Value::as_object)
                    .and_then(|transport| transport.get("type"))
                    .and_then(Value::as_str);
                let suffix = suffix(kind, "stdio");
                if registry_type == RegistryType::Oci.as_str() {
                    let name = &ImageRef::parse(identifier).name;
                    format!("{registry_type}:{name}{suffix}")
                } else {
                    format!("{registry_type}:{identifier}{suffix}")
                }
            }
            MethodBody::Remote(remote) => {
                let kind = remote.get("type").and_then(Value::as_str);
                let suffix = suffix(kind, RemoteTransport::StreamableHttp.as_str());
                format!("remote:{}{suffix}", text(remote, "url")?)
            }
            MethodBody::Bundle(_) => BUNDLE_METHOD.to_owned(),
        };
        Ok(Self(id))
    }

    /// Returns the id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for MethodId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl From<&str> for MethodId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl fmt::Display for MethodId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The MCP Registry entry a server came from: `{ "name", "version", "url", "digest" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryRef {
    /// The digest of the stored `server.json` bytes.
    pub digest: Digest,
    /// The server's name in the registry, such as `io.github.github/github-mcp-server`.
    pub name: String,
    /// The registry's base URL.
    pub url: String,
    /// The server's version in the registry.
    pub version: String,
}

/// Why a method of a server without `registry`, whose producer wrote it, makes the package
/// invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BodyProblem {
    /// A reason the method cannot be run, which a producer never builds (section 4.1).
    #[error("{0}")]
    Unsupported(Unsupported),
    /// A field written with its default value, such as `isRequired: false` or `format: "string"`.
    #[error("field `{}` is written with its default value", Untrusted(.0))]
    DefaultValue(String),
    /// An array or object written empty, such as `packageArguments: []`.
    #[error("field `{}` is written empty", Untrusted(.0))]
    Empty(String),
}

/// Why a server or one of its methods is invalid, or why no method could be selected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpError {
    /// A body lacks the string field its id is derived from.
    #[error("cannot derive a method id: field `{field}` is missing or not a string")]
    IdUnderivable {
        /// `registryType`, `identifier`, or `url`.
        field: &'static str,
    },
    /// A method's id is not the one its body derives.
    #[error(
        "method {} must have the id {}, which its body derives",
        Untrusted(.id),
        Untrusted(.expected)
    )]
    IdMismatch {
        /// The id as written.
        id: MethodId,
        /// The id the body derives.
        expected: MethodId,
    },
    /// Two methods of a server have the same id.
    #[error("method id {} appears more than once", Untrusted(.id))]
    DuplicateId {
        /// The repeated id.
        id: MethodId,
    },
    /// `default` names no method of the server.
    #[error("default method {} is not a method of the server", Untrusted(.default))]
    UnknownDefault {
        /// The `default` as written.
        default: MethodId,
    },
    /// The user chose a method that the server does not have.
    #[error("{} is not a method of the server", Untrusted(.choice))]
    UnknownChoice {
        /// The chosen id.
        choice: MethodId,
    },
    /// A method of a server without `registry` cannot be run or has a part its producer would not
    /// have written.
    #[error("method {}: {problem}", Untrusted(.id))]
    Invalid {
        /// The id of the method.
        id: MethodId,
        /// What is wrong.
        problem: BodyProblem,
    },
}

impl Serialize for Method {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("id", &self.id)?;
        match &self.body {
            MethodBody::Package(body) => map.serialize_entry("package", body)?,
            MethodBody::Remote(body) => map.serialize_entry("remote", body)?,
            MethodBody::Bundle(execution) => map.serialize_entry(
                "bundle",
                &BundleRef {
                    digest: *execution.digest(),
                },
            )?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Method {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let MethodFields {
            id,
            package,
            remote,
        } = MethodFields::deserialize(deserializer)?;
        let body = match (package, remote) {
            (Some(body), None) => MethodBody::Package(body),
            (None, Some(body)) => MethodBody::Remote(body),
            (Some(_), Some(_)) => {
                return Err(de::Error::custom(format_args!(
                    "method {id} has both `package` and `remote`"
                )));
            }
            (None, None) => {
                return Err(de::Error::custom(format_args!(
                    "method {id} has neither `package` nor `remote`"
                )));
            }
        };
        Ok(Self { id, body })
    }
}

impl Serialize for McpServer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(bundle) = &self.bundle {
            map.serialize_entry("bundle", bundle)?;
        } else {
            map.serialize_entry("methods", &self.methods)?;
            map.serialize_entry("default", &self.default)?;
            if let Some(registry) = &self.registry {
                map.serialize_entry("registry", registry)?;
            }
        }
        if self.required {
            map.serialize_entry("required", &true)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for McpServer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let ServerFields {
            methods,
            default,
            registry,
            bundle,
            required,
        } = ServerFields::deserialize(deserializer)?;
        match (bundle, methods, default) {
            (Some(bundle), None, None) if registry.is_none() => Ok(Self {
                methods: Vec::new(),
                default: MethodId::from(BUNDLE_METHOD),
                registry,
                bundle: Some(bundle),
                required,
            }),
            (Some(_), _, _) => Err(de::Error::custom(
                "a server with `bundle` has no `methods`, `default`, or `registry`",
            )),
            (None, Some(methods), Some(default)) => Ok(Self {
                methods,
                default,
                registry,
                bundle: None,
                required,
            }),
            (None, None, _) => Err(de::Error::missing_field("methods")),
            (None, Some(_), None) => Err(de::Error::missing_field("default")),
        }
    }
}

/// The keys of a server object, which is closed (specification section 3).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerFields {
    #[serde(default, deserialize_with = "present")]
    methods: Option<Vec<Method>>,
    #[serde(default, deserialize_with = "present")]
    default: Option<MethodId>,
    #[serde(default)]
    registry: Option<RegistryRef>,
    #[serde(default, deserialize_with = "present")]
    bundle: Option<BundleRef>,
    #[serde(default)]
    required: bool,
}

/// Deserializes a field that is present, so that `null` is rejected rather than read as absent.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// The keys of a method object, which is closed (specification section 3).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MethodFields {
    id: MethodId,
    #[serde(default, deserialize_with = "body")]
    package: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "body")]
    remote: Option<Map<String, Value>>,
}

/// Deserializes a body that is present, so that `null` is rejected rather than read as absent.
fn body<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Map<String, Value>>, D::Error> {
    Map::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::mcp::input::InputProblem;
    use crate::mcp::support::support;

    const NPM_ID: &str = "npm:@modelcontextprotocol/server-time";
    const REMOTE_ID: &str = "remote:https://api.githubcopilot.com/mcp/";

    fn npm_method() -> Value {
        json!({
            "id": NPM_ID,
            "package": {
                "identifier": "@modelcontextprotocol/server-time",
                "registryType": "npm",
                "transport": {"type": "stdio"},
                "version": "1.0.0"
            }
        })
    }

    fn remote_method() -> Value {
        json!({
            "id": REMOTE_ID,
            "remote": {"type": "streamable-http", "url": "https://api.githubcopilot.com/mcp/"}
        })
    }

    fn registry() -> Value {
        json!({
            "digest": Digest::sha256(b"").to_string(),
            "name": "io.github.github/github-mcp-server",
            "url": "https://registry.modelcontextprotocol.io",
            "version": "1.4.0"
        })
    }

    fn server(value: Value) -> McpServer {
        serde_json::from_value(value).expect("test server deserializes")
    }

    /// `npm_method()` with `field` set to `value` in its package body.
    fn npm_method_with(field: &str, value: Value) -> Value {
        let mut method = npm_method();
        method["package"][field] = value;
        method
    }

    #[test]
    fn authored_bodies_omit_defaults_and_empty_collections() {
        let env_var = |variable| npm_method_with("environmentVariables", json!([variable]));
        // The rows are written as a producer never writes them, and each makes a server without
        // `registry` invalid; copied, they stay valid and the method supported.
        for (method, problem) in [
            (
                env_var(json!({"name": "TZ", "isRequired": false})),
                BodyProblem::DefaultValue("environmentVariables[0].isRequired".into()),
            ),
            (
                env_var(json!({"name": "TZ", "format": "string"})),
                BodyProblem::DefaultValue("environmentVariables[0].format".into()),
            ),
            (
                npm_method_with("packageArguments", json!([])),
                BodyProblem::Empty("packageArguments".into()),
            ),
            (
                env_var(json!({"name": "TZ", "value": "UTC", "variables": {}})),
                BodyProblem::Empty("environmentVariables[0].variables".into()),
            ),
        ] {
            let authored = server(json!({"default": NPM_ID, "methods": [method]}));
            assert_eq!(
                authored.validate(),
                Err(McpError::Invalid {
                    id: NPM_ID.into(),
                    problem
                }),
                "{method}"
            );
            let copied =
                server(json!({"default": NPM_ID, "methods": [method], "registry": registry()}));
            assert_eq!(copied.validate(), Ok(()), "{method}");
            assert!(support(&copied.methods[0]).is_supported(), "{method}");
        }
    }

    #[test]
    fn authored_methods_must_be_supported_and_copied_ones_need_not_be() {
        for (method, reason) in [
            (
                npm_method_with("foo", json!(1)),
                Unsupported::UnknownField("foo".into()),
            ),
            (
                npm_method_with(
                    "environmentVariables",
                    json!([
                        {"name": "A", "value": "{t}", "variables": {"t": {}}},
                        {"name": "B", "value": "{t}", "variables": {"t": {"isRequired": true}}}
                    ]),
                ),
                Unsupported::Input(InputProblem::Conflict { name: "t".into() }),
            ),
            // A field the schema does not allow is read no further, and only makes the method
            // unsupported.
            (
                npm_method_with("packageArguments", json!(42)),
                Unsupported::Malformed("packageArguments".into()),
            ),
        ] {
            let authored = server(json!({"default": NPM_ID, "methods": [method]}));
            assert_eq!(
                authored.validate(),
                Err(McpError::Invalid {
                    id: NPM_ID.into(),
                    problem: BodyProblem::Unsupported(reason),
                }),
                "{method}"
            );
            let copied =
                server(json!({"default": NPM_ID, "methods": [method], "registry": registry()}));
            assert_eq!(copied.validate(), Ok(()), "{method}");
        }
        let err = server(json!({"default": NPM_ID, "methods": [npm_method_with("foo", json!(1))]}))
            .validate()
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "method npm:@modelcontextprotocol/server-time: field `foo` is not defined"
        );
    }

    #[test]
    fn select_uses_the_default_unless_the_user_chooses() {
        let s = server(json!({"default": NPM_ID, "methods": [npm_method(), remote_method()]}));
        assert_eq!(s.select(None).unwrap().id.as_str(), NPM_ID);
        assert_eq!(
            s.select(Some(&REMOTE_ID.into())).unwrap().id.as_str(),
            REMOTE_ID
        );
        assert_eq!(
            s.select(Some(&"npm:other".into())),
            Err(McpError::UnknownChoice {
                choice: "npm:other".into()
            })
        );
    }

    #[test]
    fn repeated_methods_are_unsupported_when_copied_and_an_error_when_authored() {
        // The registry lets an entry list the same method twice, so a copied server keeps both,
        // unsupported, since no selection could tell them apart; a producer never writes two.
        let methods = json!([npm_method(), remote_method(), npm_method()]);
        let copied = server(json!({"default": NPM_ID, "methods": methods, "registry": registry()}));
        assert_eq!(copied.validate(), Ok(()));
        let reason = Unsupported::DuplicateId(NPM_ID.into());
        for method in [&copied.methods[0], &copied.methods[2]] {
            let support = copied.support_of(method);
            assert_eq!(support.unsupported(), std::slice::from_ref(&reason));
            assert!(support.execution().is_none());
        }
        assert!(copied.support_of(&copied.methods[1]).is_supported());
        assert_eq!(
            reason.to_string(),
            "method npm:@modelcontextprotocol/server-time is listed more than once"
        );
        let authored = server(json!({"default": NPM_ID, "methods": methods}));
        assert_eq!(
            authored.validate(),
            Err(McpError::DuplicateId { id: NPM_ID.into() })
        );
    }

    #[test]
    fn serializes_as_read() {
        // A copied body keeps fields this implementation does not know, however deep.
        let mut copied = remote_method();
        copied["remote"]["headers"] = json!([{"name": "X-Trace", "x-note": {"kept": [1, "a"]}}]);
        for value in [
            json!({"default": NPM_ID, "methods": [npm_method(), remote_method()]}),
            json!({"default": REMOTE_ID, "methods": [copied], "registry": registry()}),
        ] {
            assert_eq!(serde_json::to_value(server(value.clone())).unwrap(), value);
        }
    }

    #[test]
    fn method_server_and_registry_objects_are_closed() {
        let remote = json!({"type": "sse", "url": "https://h/sse"});
        let mut bad_registry = registry();
        bad_registry["extra"] = json!(1);
        for (value, why) in [
            (
                json!({"id": REMOTE_ID, "remote": remote, "package": {}}),
                "both bodies",
            ),
            (json!({"id": REMOTE_ID}), "no body"),
            (
                json!({"id": REMOTE_ID, "remote": remote, "package": null}),
                "null body",
            ),
        ] {
            assert!(
                serde_json::from_value::<Method>(value).is_err(),
                "method: {why}"
            );
        }
        for (value, why) in [
            (
                json!({"default": REMOTE_ID, "methods": [remote_method()], "x": 1}),
                "unknown key",
            ),
            (
                json!({"default": REMOTE_ID, "methods": [remote_method()], "registry": bad_registry}),
                "unknown registry key",
            ),
        ] {
            assert!(
                serde_json::from_value::<McpServer>(value).is_err(),
                "server: {why}"
            );
        }
    }
}
