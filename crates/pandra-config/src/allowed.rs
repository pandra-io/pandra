//! `[allowed-servers."<identity>".<server>]`: what each agent's server was allowed to receive and
//! where it goes, written only by Pandra, read strictly, and compared with the server a run
//! would use (configuration.md, Allowing servers).

use std::collections::{BTreeMap, BTreeSet};

use pandra_package::{
    BUNDLE_METHOD, Destination, Digest, MAX_EXPANDED_BYTES, MethodId, Origin, ServerIdentity,
};
use pandra_protocol::{ChangeValue, SecretName};
use toml_edit::{Array, InlineTable, Item, TableLike, Value};

use crate::edit::{ConfigEditor, EditError, secret_ref};
use crate::key_path::KeyPath;
use crate::{HeaderTemplate, Located};

/// What a run compares a server with, as recorded when it was allowed: the source each input
/// takes, and where the values go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedServer {
    /// The user-supplied source of each input, by the input's name.
    pub inputs: BTreeMap<String, AllowedInput>,
    /// Where the values go.
    pub destination: AllowedDestination,
}

/// The source an input takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedInput {
    /// A logical secret, with the header template it is sent with.
    Secret {
        /// The logical secret.
        name: SecretName,
        /// The whole-header template.
        format: Option<HeaderTemplate>,
    },
    /// A literal value.
    Value(String),
}

/// Where a server's values go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedDestination {
    /// A remote's expanded URL.
    Url(String),
    /// A local server: its method id, `<registryType>:<identifier>` without version or
    /// `command:<program>`, and its fixed arguments.
    Method {
        /// The method id.
        id: MethodId,
        /// The arguments before any user value: placeholders filled with fixed values and
        /// defaults, the others kept as written. The file's key is `args`.
        arguments: Vec<String>,
    },
    /// A bundled server, written as the method `bundle`.
    Bundle {
        /// The digest of its code, which the record compares for every agent but a local
        /// project directory, whose code its user edits; `None` there.
        digest: Option<Digest>,
        /// Its fixed arguments, as for [`AllowedDestination::Method`].
        arguments: Vec<String>,
    },
}

/// One server as the run would use it: the user-supplied source of each input, and where its
/// values go with those sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAssignment {
    /// The user-supplied source of each input, by name; defaults and fixed values are not part
    /// of it.
    pub inputs: BTreeMap<String, AllowedInput>,
    /// The URL expanded with the run's values, for a remote whose URL expands.
    pub expanded_url: Option<String>,
    /// A local server's fixed arguments, each input the user supplies kept as its placeholder;
    /// empty for a remote.
    pub arguments: Vec<String>,
    /// A bundled server's code's digest, when the run compares it; `None` for every other
    /// server.
    pub digest: Option<Digest>,
}

/// One difference between a record and the server a run would use, with display texts that
/// never hold a secret value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// What changed.
    pub field: ChangedField,
    /// What was recorded, or `None` when the record has no such input.
    pub allowed: Option<ChangeValue>,
    /// What the run would use, or `None` when the server has no such input now.
    pub current: Option<ChangeValue>,
}

/// What a [`Change`] is about; documents write `destination`, `arguments`, and `inputs.<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangedField {
    /// Where the values go.
    Destination,
    /// A local server's fixed arguments.
    Arguments,
    /// The source of the input of this name.
    Input(String),
}

/// The records of the file: identity -> server -> record; a table that does not parse is absent.
pub type AllowedServers = BTreeMap<String, BTreeMap<String, Located<AllowedServer>>>;

impl AllowedServer {
    /// The record of `identity` with `assignment`: a remote's destination is the expanded URL,
    /// or, when it does not expand, the identity's destination text, which keeps the values of
    /// the URL's placeholders so that a moved default still differs; a bundled server's is its
    /// code's digest as the assignment compares it, with its fixed arguments; any other local
    /// server's is its method id with the assignment's fixed arguments.
    pub fn of(identity: &ServerIdentity, assignment: &ServerAssignment) -> AllowedServer {
        let destination = match &identity.url {
            None if identity.bundle.is_some() => AllowedDestination::Bundle {
                digest: assignment.digest,
                arguments: assignment.arguments.clone(),
            },
            Some(url) => {
                AllowedDestination::Url(assignment.expanded_url.clone().unwrap_or_else(|| {
                    match identity.destination() {
                        Destination::ConnectsTo(origin) => origin.to_string(),
                        Destination::Runs { .. } | Destination::Bundled { .. } => url.clone(),
                    }
                }))
            }
            None => AllowedDestination::Method {
                id: identity.method.clone(),
                arguments: assignment.arguments.clone(),
            },
        };
        AllowedServer {
            inputs: assignment.inputs.clone(),
            destination,
        }
    }

    /// What differs from `current`: the destination first, when the origin of a URL, the method
    /// id, a bundled server's digest, or the kind differs, then the arguments when both are local
    /// servers, then each input whose source differs, by name.
    pub fn changes_to(&self, current: &AllowedServer) -> Vec<Change> {
        let mut changes = Vec::new();
        if destination(&self.destination) != destination(&current.destination) {
            changes.push(Change {
                field: ChangedField::Destination,
                allowed: Some(destination_value(&self.destination)),
                current: Some(destination_value(&current.destination)),
            });
        }
        if let (Some(allowed), Some(now)) = (
            local_arguments(&self.destination),
            local_arguments(&current.destination),
        ) && allowed != now
        {
            changes.push(Change {
                field: ChangedField::Arguments,
                allowed: Some(ChangeValue::Arguments(allowed.clone())),
                current: Some(ChangeValue::Arguments(now.clone())),
            });
        }
        let names: BTreeSet<&String> = self.inputs.keys().chain(current.inputs.keys()).collect();
        for name in names {
            let (allowed, now) = (self.inputs.get(name), current.inputs.get(name));
            if allowed != now {
                changes.push(Change {
                    field: ChangedField::Input(name.clone()),
                    allowed: allowed.map(input_value),
                    current: now.map(input_value),
                });
            }
        }
        changes
    }

    /// The record's keys in the order the file writes them: `inputs`, left out when empty, then
    /// `url`, or `method` and `args`, and for a bundled server `digest` when it has one.
    pub fn to_written(&self) -> Vec<(KeyPath, Value)> {
        let mut written = Vec::new();
        if !self.inputs.is_empty() {
            let mut inputs = InlineTable::new();
            for (name, input) in &self.inputs {
                let value = match input {
                    AllowedInput::Secret { name, format } => {
                        secret_ref(name.as_str(), format.as_ref())
                    }
                    AllowedInput::Value(text) => {
                        let mut table = InlineTable::new();
                        table.insert("value", Value::from(text.as_str()));
                        table.fmt();
                        Value::InlineTable(table)
                    }
                };
                inputs.insert(name, value);
            }
            inputs.fmt();
            written.push((KeyPath::new(["inputs"]), Value::InlineTable(inputs)));
        }
        match &self.destination {
            AllowedDestination::Url(url) => {
                written.push((KeyPath::new(["url"]), Value::from(url.as_str())));
            }
            AllowedDestination::Method { id, arguments } => {
                written.push((KeyPath::new(["method"]), Value::from(id.as_str())));
                written.push((KeyPath::new(["args"]), arguments_value(arguments)));
            }
            AllowedDestination::Bundle { digest, arguments } => {
                written.push((KeyPath::new(["method"]), Value::from(BUNDLE_METHOD)));
                written.push((KeyPath::new(["args"]), arguments_value(arguments)));
                if let Some(digest) = digest {
                    written.push((KeyPath::new(["digest"]), Value::from(digest.to_string())));
                }
            }
        }
        written
    }
}

/// `arguments` as the file writes them.
fn arguments_value(arguments: &[String]) -> Value {
    let args: Array = arguments.iter().map(String::as_str).collect();
    Value::Array(args)
}

/// The fixed arguments of a local server; `None` for a remote.
fn local_arguments(written: &AllowedDestination) -> Option<&Vec<String>> {
    match written {
        AllowedDestination::Url(_) => None,
        AllowedDestination::Method { arguments, .. }
        | AllowedDestination::Bundle { arguments, .. } => Some(arguments),
    }
}

/// The destination as compared: a URL by its origin, a method by its id, and a bundled server by
/// its digest, or as the method `bundle` when the record does not compare its code; the arguments
/// are compared as their own field, so a change is never reported twice.
fn destination(written: &AllowedDestination) -> Destination {
    match written {
        AllowedDestination::Url(url) => Destination::ConnectsTo(Origin::from_url(url)),
        AllowedDestination::Bundle {
            digest: Some(digest),
            ..
        } => Destination::Bundled { digest: *digest },
        AllowedDestination::Bundle { digest: None, .. } => Destination::Runs {
            method: MethodId::from(BUNDLE_METHOD),
            arguments: Vec::new(),
        },
        AllowedDestination::Method { id, .. } => Destination::Runs {
            method: id.clone(),
            arguments: Vec::new(),
        },
    }
}

/// The destination as a change shows it: the URL, the method id, or `bundled code` with the
/// first 12 hexadecimal digits of the code's digest.
fn destination_value(written: &AllowedDestination) -> ChangeValue {
    ChangeValue::Text(match written {
        AllowedDestination::Url(url) => url.clone(),
        AllowedDestination::Method { id, .. } => id.as_str().to_owned(),
        AllowedDestination::Bundle {
            digest: Some(digest),
            ..
        } => format!("bundled code {}", digest.short()),
        AllowedDestination::Bundle { digest: None, .. } => "bundled code".to_owned(),
    })
}

/// `secret <name>`, with ` (format <template>)`, or `"<value>"`.
fn input_value(input: &AllowedInput) -> ChangeValue {
    ChangeValue::Text(match input {
        AllowedInput::Secret { name, format: None } => format!("secret {}", name.as_str()),
        AllowedInput::Secret {
            name,
            format: Some(format),
        } => format!("secret {} (format {})", name.as_str(), format.as_str()),
        AllowedInput::Value(value) => format!("\"{value}\""),
    })
}

/// Reads a record, or `None` when it is anything but exactly what [`AllowedServer::to_written`]
/// writes: an unknown key, a wrong type, both or neither of `url` and `method`, `method` without
/// `args` or `args` without `method`, `args` longer in total than the fixed arguments can be, or
/// `digest` that is no digest or beside a method other than `bundle`.
/// A broken record grants nothing, and it is not an error: the server is then not yet allowed.
pub(crate) fn parse_allowed(table: &dyn TableLike) -> Option<AllowedServer> {
    let mut inputs = BTreeMap::new();
    let (mut url, mut method, mut args, mut digest) = (None, None, None, None);
    for (key, item) in table.iter() {
        match key {
            "inputs" => {
                for (name, input) in item.as_table_like()?.iter() {
                    inputs.insert(name.to_owned(), parse_input(input)?);
                }
            }
            "url" => url = Some(item.as_str()?.to_owned()),
            "method" => method = Some(MethodId::from(item.as_str()?)),
            "args" => args = Some(parse_arguments(item)?),
            "digest" => digest = Some(item.as_str()?.parse::<Digest>().ok()?),
            _ => return None,
        }
    }
    let destination = match (url, method, args, digest) {
        (Some(url), None, None, None) => AllowedDestination::Url(url),
        (None, Some(id), Some(arguments), digest) if id.as_str() == BUNDLE_METHOD => {
            AllowedDestination::Bundle { digest, arguments }
        }
        (None, Some(id), Some(arguments), None) => AllowedDestination::Method { id, arguments },
        _ => return None,
    };
    Some(AllowedServer {
        inputs,
        destination,
    })
}

/// An array of strings no longer in total than the fixed arguments can be, checked before any is
/// copied.
fn parse_arguments(item: &Item) -> Option<Vec<String>> {
    let texts: Vec<&str> = item
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let total = texts
        .iter()
        .map(|text| text.len())
        .fold(0, usize::saturating_add);
    (total <= MAX_EXPANDED_BYTES).then(|| texts.into_iter().map(str::to_owned).collect())
}

/// `{ secret = NAME }`, `{ secret = NAME, format = TEMPLATE }`, or `{ value = TEXT }`.
fn parse_input(item: &Item) -> Option<AllowedInput> {
    let table = item.as_table_like()?;
    let text = |key: &str| table.get(key).map(Item::as_str);
    match (text("secret"), text("format"), text("value"), table.len()) {
        (Some(Some(name)), None, None, 1) => Some(AllowedInput::Secret {
            name: SecretName::try_new(name).ok()?,
            format: None,
        }),
        (Some(Some(name)), Some(Some(format)), None, 2) => Some(AllowedInput::Secret {
            name: SecretName::try_new(name).ok()?,
            format: Some(HeaderTemplate::try_new(format).ok()?),
        }),
        (None, None, Some(Some(value)), 1) => Some(AllowedInput::Value(value.to_owned())),
        _ => None,
    }
}

impl ConfigEditor {
    /// Writes the record of `server` of `identity`: a new table is a header at the end of the
    /// file, and an existing one is rewritten where it stands, in the form it has.
    ///
    /// # Errors
    ///
    /// [`EditError`] when a parent of the record is a value or an array of tables.
    pub fn set_allowed_server(
        &mut self,
        identity: &str,
        server: &str,
        record: &AllowedServer,
    ) -> Result<(), EditError> {
        let path = KeyPath::new(["allowed-servers", identity, server]);
        if self.get(&path).is_some_and(|item| !item.is_table_like()) {
            self.remove(&path)?;
        }
        self.clear_table(&path);
        for (key, value) in record.to_written() {
            self.set(&path.join(&key), value)?;
        }
        Ok(())
    }

    /// Removes the record of `server` of `identity`, and the tables that leaves empty. Returns
    /// whether there was one.
    ///
    /// # Errors
    ///
    /// Never in practice; the result matches [`set_allowed_server`](Self::set_allowed_server).
    pub fn remove_allowed_server(
        &mut self,
        identity: &str,
        server: &str,
    ) -> Result<bool, EditError> {
        self.remove(&KeyPath::new(["allowed-servers", identity, server]))
    }
}
