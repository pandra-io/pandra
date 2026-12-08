//! Edits of the `[mcp-servers]` tables.

use std::collections::BTreeMap;

use pandra_mcp::{DEFAULT_REGISTRY_URL, NativeForm, NativeInput, RemoteKind};
use pandra_package::{EnvVarName, InputFormat, ServerName};
use toml_edit::{Array, InlineTable, Item, Table, TableLike, value};

use super::DefinitionEdit;
use crate::staleness::ComponentRef;

impl DefinitionEdit {
    /// Adds `[mcp-servers.<name>]` for `form` after the other servers, or as the first one where
    /// the sections' fixed order puts it, with no comment above it: an MCP Registry reference's
    /// `registry`, `version`, `registry-url` when it is not the default, and `method`; a
    /// package's `package`, `name`, `version`, and `args` and `env` when it has them; a remote's
    /// `url`, `transport` when it is not the default, and `headers` when it has them; a bundled
    /// server's `runtime`, `path`, and `entry`, `args` and `env` when it has them, and a table
    /// for each of its inputs.
    pub fn add_mcp_server(&mut self, name: &ServerName, form: &NativeForm) {
        let mut table = Table::new();
        match form {
            NativeForm::Registry {
                name: registry,
                version,
                registry_url,
                method,
                ..
            } => {
                table.insert("registry", value(registry.as_str()));
                if let Some(version) = version {
                    table.insert("version", value(version.as_str()));
                }
                if registry_url != DEFAULT_REGISTRY_URL {
                    table.insert("registry-url", value(registry_url.as_str()));
                }
                if let Some(method) = method {
                    table.insert("method", value(method.as_str()));
                }
            }
            NativeForm::Package {
                kind,
                name,
                version,
                args,
                env,
                ..
            } => {
                table.insert("package", value(kind.as_str()));
                table.insert("name", value(name.as_str()));
                table.insert("version", value(version.as_str()));
                for (key, item) in args_and_env(args, env) {
                    if let Some(item) = item {
                        table.insert(key, item);
                    }
                }
            }
            NativeForm::Remote {
                url,
                transport,
                headers,
                ..
            } => {
                table.insert("url", value(url.as_str()));
                if *transport != RemoteKind::StreamableHttp {
                    table.insert("transport", value(transport.as_str()));
                }
                if !headers.is_empty() {
                    let written = headers
                        .iter()
                        .map(|(header, text)| (header.as_str(), text.as_str()));
                    table.insert("headers", value(InlineTable::from_iter(written)));
                }
            }
            NativeForm::Bundled {
                runtime,
                path,
                entry,
                args,
                env,
                inputs,
            } => {
                table.insert("runtime", value(runtime.as_str()));
                table.insert("path", value(path.as_str()));
                for (key, item) in bundled_items(entry, args, env, inputs) {
                    if let Some(item) = item {
                        table.insert(key, item);
                    }
                }
            }
        }
        table.decor_mut().set_prefix("\n");
        self.place("mcp-servers", &mut table);
        self.insert_keyed("mcp-servers", name.as_str(), table);
    }

    /// Sets `version` and, when given, `method` of `[mcp-servers.<name>]` in place, keeping its
    /// other keys and the comments around the values.
    pub fn update_mcp_server(
        &mut self,
        name: &ServerName,
        version: Option<&str>,
        method: Option<&str>,
    ) {
        let Some(table) = self
            .document
            .get_mut("mcp-servers")
            .and_then(Item::as_table_like_mut)
            .and_then(|servers| servers.get_mut(name.as_str()))
            .and_then(Item::as_table_like_mut)
        else {
            return;
        };
        for (key, new) in [("version", version), ("method", method)] {
            let Some(new) = new else { continue };
            match table.get_mut(key).and_then(Item::as_value_mut) {
                Some(old) => {
                    let decor = old.decor().clone();
                    *old = new.into();
                    *old.decor_mut() = decor;
                }
                None => {
                    table.insert(key, value(new));
                }
            }
        }
    }

    /// Sets the keys of the bundled server `[mcp-servers.<name>]` to those of `form`, a bundled
    /// form, in place: `runtime`, `entry`, `args`, `env`, and `inputs`, each removed when `form`
    /// has none. Its `path`, `required`, the comments around the table, and those around each
    /// key it sets stay.
    pub fn replace_bundled_server(&mut self, name: &ServerName, form: &NativeForm) {
        let NativeForm::Bundled {
            runtime,
            entry,
            args,
            env,
            inputs,
            ..
        } = form
        else {
            return;
        };
        let Some(table) = self
            .document
            .get_mut("mcp-servers")
            .and_then(Item::as_table_like_mut)
            .and_then(|servers| servers.get_mut(name.as_str()))
            .and_then(Item::as_table_like_mut)
        else {
            return;
        };
        set_in_place(table, "runtime", value(runtime.as_str()));
        for (key, item) in bundled_items(entry, args, env, inputs) {
            match item {
                // An inline table converts the inputs' tables to inline tables.
                Some(item) => set_in_place(table, key, item),
                None => {
                    table.remove(key);
                }
            }
        }
    }

    /// Removes `[mcp-servers.<name>]` as [`Self::remove`] removes a table; reports whether the
    /// server was there.
    pub fn remove_mcp_server(&mut self, name: &ServerName) -> bool {
        let component = ComponentRef::McpServer { name: name.clone() };
        let found = self.locate(&component).is_some();
        self.remove(&component);
        found
    }
}

/// Sets `key` of `table` to `item`. An existing key keeps its own comments, and a value that
/// replaces a value keeps the comment after it, which `insert` would drop.
fn set_in_place(table: &mut dyn TableLike, key: &str, item: Item) {
    let Some(existing) = table.get_mut(key) else {
        table.insert(key, item);
        return;
    };
    // A value stays a value, so an inline table under a header keeps its form and comment.
    *existing = match existing.as_value() {
        None => item,
        Some(old) => match item.into_value() {
            Ok(mut new) => {
                *new.decor_mut() = old.decor().clone();
                Item::Value(new)
            }
            Err(item) => item,
        },
    };
}

/// The keys of a bundled server after `runtime` and `path`: `entry`, then `args`, `env`, and
/// `inputs`, each `None` when the server has none.
fn bundled_items(
    entry: &str,
    args: &[String],
    env: &[(EnvVarName, String)],
    inputs: &BTreeMap<String, NativeInput>,
) -> [(&'static str, Option<Item>); 4] {
    let [args, env] = args_and_env(args, env);
    let inputs = (!inputs.is_empty()).then(|| Item::Table(input_tables(inputs)));
    [("entry", Some(value(entry))), args, env, ("inputs", inputs)]
}

/// A server's `args` and `env`, each `None` when the server has none.
fn args_and_env(
    args: &[String],
    env: &[(EnvVarName, String)],
) -> [(&'static str, Option<Item>); 2] {
    let args = (!args.is_empty()).then(|| value(Array::from_iter(args.iter().map(String::as_str))));
    let env = (!env.is_empty()).then(|| {
        let variables = env
            .iter()
            .map(|(variable, text)| (variable.as_str(), text.as_str()));
        value(InlineTable::from_iter(variables))
    });
    [("args", args), ("env", env)]
}

/// The `inputs` of a bundled server: an implicit table with one `[<server>.inputs.<input>]` table
/// per input, holding its `description`, `default`, and `format` when it has them, and `required`
/// and `secret` when they are `true`.
fn input_tables(inputs: &BTreeMap<String, NativeInput>) -> Table {
    let mut tables = Table::new();
    tables.set_implicit(true);
    for (name, input) in inputs {
        let mut table = Table::new();
        if let Some(description) = &input.description {
            table.insert("description", value(description.as_str()));
        }
        if input.required {
            table.insert("required", value(true));
        }
        if input.secret {
            table.insert("secret", value(true));
        }
        if let Some(default) = &input.default {
            table.insert("default", value(default.as_str()));
        }
        if input.format != InputFormat::String {
            table.insert("format", value(input.format.as_str()));
        }
        table.decor_mut().set_prefix("\n");
        tables.insert(name, Item::Table(table));
    }
    tables
}
