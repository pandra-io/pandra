//! Verification of the `server.json` stored for a server that came from an MCP Registry
//! (specification section 4.2).

use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::{Map, Value};

use super::method::{McpServer, Method, MethodBody, MethodId};
use super::support::{Support, Unsupported, support};
use super::template::Template;
use crate::digest::Digest;
use crate::display::Untrusted;
use crate::jcs::{JcsError, MAX_JSON_BYTES, parse_canonical};

/// Why a stored registry entry does not match the server that names it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryEntryError {
    /// The server has no `registry`, so there is nothing to verify.
    #[error("the server has no registry entry")]
    NoRegistry,
    /// The stored bytes are longer than the limit, which is checked before parsing.
    #[error("the stored server.json is {len} bytes, more than the {max} allowed")]
    TooLarge {
        /// The size of the stored bytes.
        len: usize,
        /// The most bytes allowed.
        max: usize,
    },
    /// The stored bytes are not valid JSON.
    #[error("the stored server.json is not valid JSON: {}", Untrusted(.reason))]
    NotJson {
        /// What the parser reported.
        reason: String,
    },
    /// The stored bytes are valid JSON but differ from their canonical form.
    #[error("the stored server.json is not in canonical JSON form")]
    NotCanonical,
    /// The stored bytes do not have the digest in `registry`.
    #[error("the stored server.json has digest {actual}, not {expected}")]
    Digest {
        /// The digest in `registry`.
        expected: Digest,
        /// The digest of the stored bytes.
        actual: Digest,
    },
    /// A field of the stored entry that verification reads has a type the `server.json` schema
    /// does not allow: `name` or `version` that is not a string, or `packages` or `remotes` that is
    /// not an array of objects.
    #[error("the stored server.json has field `{}` of the wrong type", Untrusted(.field))]
    WrongType {
        /// The field, such as `remotes` or `packages[1]`.
        field: String,
    },
    /// The stored `name` differs from `registry.name`.
    #[error(
        "the stored server.json is named {}, not {}",
        Untrusted(.actual),
        Untrusted(.expected)
    )]
    Name {
        /// The name in `registry`.
        expected: String,
        /// The stored name, or empty when it is missing.
        actual: String,
    },
    /// The stored `version` differs from `registry.version`.
    #[error(
        "the stored server.json has version {}, not {}",
        Untrusted(.actual),
        Untrusted(.expected)
    )]
    Version {
        /// The version in `registry`.
        expected: String,
        /// The stored version, or empty when it is missing.
        actual: String,
    },
    /// A method equals no element of the stored entry apart from the changes an author may make.
    #[error(
        "method {} does not match any package or remote of the stored server.json",
        Untrusted(.id)
    )]
    Method {
        /// The id of the method.
        id: String,
    },
    /// An element of the stored entry has no method.
    #[error("element {index} of the stored packages and remotes has no method")]
    MissingMethod {
        /// The position of the element in `packages` followed by `remotes`.
        index: usize,
    },
}

/// Verifies `stored`, the bytes of `mcp/<name>/server.json`, against `server`.
///
/// The bytes must be canonical JSON of at most [`MAX_JSON_BYTES`], have the digest of
/// `server.registry`, a string `name` and `version` equal to those of `server.registry`, `packages`
/// and `remotes`, when present, that are arrays of objects, and match the methods: each element of
/// `packages` and `remotes` has exactly one method equal to it, in any order, and each method
/// equals one element.
/// Equal means the same apart from every input's `description` and the `default` of every input
/// that is not secret, which an author may change (section 4.2); in a method that breaks the
/// `server.json` schema, whose secrecy cannot be read, only descriptions may differ. The methods
/// need not be supported.
///
/// A method is compared with the elements that derive its id, both stripped of these fields by
/// the secrecy of the method's own reading ([`support`](crate::support)). Secrecy depends only on
/// `isSecret`, names, values, and variable names, which stay in the comparison, so a method equals
/// a stripped element only when the element has the same secret inputs.
///
/// # Errors
///
/// Returns the first rule broken, checking in the order of [`RegistryEntryError`]'s variants.
pub fn verify_registry_entry(server: &McpServer, stored: &[u8]) -> Result<(), RegistryEntryError> {
    let registry = server
        .registry
        .as_ref()
        .ok_or(RegistryEntryError::NoRegistry)?;
    // A document over the limit is refused before parsing, so that untrusted input cannot cost
    // more than the limit.
    if stored.len() > MAX_JSON_BYTES {
        return Err(RegistryEntryError::TooLarge {
            len: stored.len(),
            max: MAX_JSON_BYTES,
        });
    }
    let entry = parse_canonical(stored).map_err(|error| match error {
        JcsError::NotCanonical => RegistryEntryError::NotCanonical,
        other => RegistryEntryError::NotJson {
            reason: other.to_string(),
        },
    })?;
    let actual = Digest::sha256(stored);
    if actual != registry.digest {
        return Err(RegistryEntryError::Digest {
            expected: registry.digest,
            actual,
        });
    }
    let wrong_type = |field: String| RegistryEntryError::WrongType { field };
    for key in ["name", "version"] {
        if entry.get(key).is_some_and(|value| !value.is_string()) {
            return Err(wrong_type(key.into()));
        }
    }
    let kinds: [(&str, BodyOf); 2] = [
        ("packages", MethodBody::Package),
        ("remotes", MethodBody::Remote),
    ];
    let mut elements = Vec::new();
    for (key, body) in kinds {
        let Some(value) = entry.get(key) else {
            continue;
        };
        let items = value.as_array().ok_or_else(|| wrong_type(key.into()))?;
        for (index, item) in items.iter().enumerate() {
            let map = item
                .as_object()
                .ok_or_else(|| wrong_type(format!("{key}[{index}]")))?;
            elements.push(body(map.clone()));
        }
    }
    // A missing field is not equal to any registry value, even an empty one.
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    if text("name") != Some(registry.name.as_str()) {
        return Err(RegistryEntryError::Name {
            expected: registry.name.clone(),
            actual: text("name").unwrap_or_default().to_owned(),
        });
    }
    if text("version") != Some(registry.version.as_str()) {
        return Err(RegistryEntryError::Version {
            expected: registry.version.clone(),
            actual: text("version").unwrap_or_default().to_owned(),
        });
    }
    // The positions of the unmatched elements by their kind and the id they derive, each queue in
    // increasing order, so that a method takes the first element equal to it, and every lookup
    // costs the size of the method and of the elements that share its id. An element without an
    // id has no method, which the last check reports.
    let mut matched = vec![false; elements.len()];
    let mut unmatched: HashMap<Slot, VecDeque<usize>> = HashMap::new();
    for (index, element) in elements.iter().enumerate() {
        if let Some(slot) = Slot::of(element) {
            unmatched.entry(slot).or_default().push_back(index);
        }
    }
    for method in &server.methods {
        let index = matching_element(method, &elements, &mut unmatched).ok_or_else(|| {
            RegistryEntryError::Method {
                id: method.id.to_string(),
            }
        })?;
        matched[index] = true;
    }
    match matched.iter().position(|matched| !matched) {
        Some(index) => Err(RegistryEntryError::MissingMethod { index }),
        None => Ok(()),
    }
}

/// Where an element of `packages` or `remotes` can match a method: its kind and its id.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Slot {
    /// Whether the body is a remote, so that a package is never copied as a remote or the reverse.
    remote: bool,
    /// The id the body derives.
    id: MethodId,
}

impl Slot {
    /// Returns the slot of `body`, or `None` when it derives no id.
    fn of(body: &MethodBody) -> Option<Self> {
        Some(Self {
            remote: matches!(body, MethodBody::Remote(_)),
            id: MethodId::for_body(body).ok()?,
        })
    }
}

/// Takes from `unmatched` the first element that equals `method`, and returns its position.
fn matching_element(
    method: &Method,
    elements: &[MethodBody],
    unmatched: &mut HashMap<Slot, VecDeque<usize>>,
) -> Option<usize> {
    let candidates = unmatched.get_mut(&Slot::of(&method.body)?)?;
    let support = support(method);
    let secret = secret_inputs(&support);
    let wanted = without_author_fields(&method.body, secret.as_ref());
    let position = candidates
        .iter()
        .position(|&index| without_author_fields(&elements[index], secret.as_ref()) == wanted)?;
    candidates.remove(position)
}

/// Returns the names of the secret inputs that the reading `support` found, or `None` for a body
/// that breaks the `server.json` schema, whose inputs are not read.
fn secret_inputs(support: &Support) -> Option<BTreeSet<&str>> {
    let unreadable = support
        .unsupported()
        .iter()
        .any(|reason| matches!(reason, Unsupported::Malformed(_)));
    (!unreadable).then(|| {
        support
            .inputs()
            .iter()
            .filter(|(_, input)| input.is_secret)
            .map(|(name, _)| name.as_str())
            .collect()
    })
}

/// Returns `body` without the fields an author may change in a method copied from a registry
/// entry: every input's `description`, and the `default` of every input that is not in `secret`,
/// or of none when `secret` is `None`. They are removed without reading their types.
///
/// Inputs are where the reading of a body finds them: the arguments, environment variables, and
/// variables of a package, and the headers of its transport when that is not `stdio`; the
/// headers and variables of a remote.
fn without_author_fields(body: &MethodBody, secret: Option<&BTreeSet<&str>>) -> Value {
    // A registry entry lists no bundle, so no slot of its elements ever holds one.
    let (MethodBody::Package(map) | MethodBody::Remote(map)) = body else {
        return Value::Null;
    };
    let mut map = map.clone();
    match body {
        MethodBody::Package(_) => {
            strip_items(&mut map, "packageArguments", Holder::Argument, secret);
            strip_items(&mut map, "runtimeArguments", Holder::Argument, secret);
            strip_items(&mut map, "environmentVariables", Holder::KeyValue, secret);
            if let Some(Value::Object(transport)) = map.get_mut("transport")
                && transport.get("type").and_then(Value::as_str) != Some("stdio")
            {
                strip_items(transport, "headers", Holder::KeyValue, secret);
            }
        }
        MethodBody::Remote(_) => {
            strip_items(&mut map, "headers", Holder::KeyValue, secret);
            strip_variables(&mut map, secret);
        }
        MethodBody::Bundle(_) => {}
    }
    Value::Object(map)
}

/// What an item of an array that holds inputs is.
#[derive(Debug, Clone, Copy)]
enum Holder {
    /// An argument, named by its `valueHint` when positional and by its `name` otherwise.
    Argument,
    /// An environment variable or header, named by its `name`.
    KeyValue,
}

/// Strips each object of the array at `key` in `map`, and its variables.
fn strip_items(
    map: &mut Map<String, Value>,
    key: &str,
    holder: Holder,
    secret: Option<&BTreeSet<&str>>,
) {
    let Some(Value::Array(items)) = map.get_mut(key) else {
        return;
    };
    for item in items.iter_mut().filter_map(Value::as_object_mut) {
        if secret.is_some_and(|secret| !holds_secret(item, holder, secret)) {
            item.remove("default");
        }
        item.remove("description");
        strip_variables(item, secret);
    }
}

/// Strips the `variables` of `map`.
fn strip_variables(map: &mut Map<String, Value>, secret: Option<&BTreeSet<&str>>) {
    let Some(Value::Object(variables)) = map.get_mut("variables") else {
        return;
    };
    for (name, variable) in variables.iter_mut() {
        if let Value::Object(variable) = variable {
            if secret.is_some_and(|secret| !secret.contains(name.as_str())) {
                variable.remove("default");
            }
            variable.remove("description");
        }
    }
}

/// Reports whether the argument, environment variable, or header `item` holds a secret (section
/// 4.3): it is marked secret, it is itself an input in `secret`, or one of its variables is.
///
/// The item is itself an input unless its `value` is a template, one that has a placeholder or is
/// malformed, as the reading of a body decides.
fn holds_secret(item: &Map<String, Value>, holder: Holder, secret: &BTreeSet<&str>) -> bool {
    let fixed = |value: &Value| {
        value.as_str().is_some_and(|text| {
            Template::parse(text).is_ok_and(|template| template.placeholders().next().is_none())
        })
    };
    let name_key = match holder {
        Holder::Argument if item.get("type").and_then(Value::as_str) == Some("positional") => {
            "valueHint"
        }
        Holder::Argument | Holder::KeyValue => "name",
    };
    let is_input = item.get("value").is_none_or(fixed);
    let named_secret = item
        .get(name_key)
        .and_then(Value::as_str)
        .is_some_and(|name| is_input && secret.contains(name));
    let variable_secret = item
        .get("variables")
        .and_then(Value::as_object)
        .is_some_and(|variables| variables.keys().any(|name| secret.contains(name.as_str())));
    item.get("isSecret") == Some(&Value::Bool(true)) || named_secret || variable_secret
}

/// Builds the body of a method from a stored element.
type BodyOf = fn(Map<String, Value>) -> MethodBody;

#[cfg(test)]
mod tests;
