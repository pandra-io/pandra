//! `pandra config show`: the values the configuration file writes, with their lines, then the
//! defaults of the keys it leaves out. No store is read.

use pandra_config::Configuration;
use pandra_protocol::{
    ConfigShowDocument, SCHEMA_VERSION, ShownValue, ValueOrigin, ValueOriginKind,
};
use serde_json::json;

use super::load::{load, refuse_literal_credentials};
use crate::{Context, OpError};

/// Lists the values of the configuration file in file order, then the defaults of the keys it
/// leaves out.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that breaks a rule.
pub async fn config_show(cx: &Context) -> Result<ConfigShowDocument, OpError> {
    let read = load(cx)?;
    let config = read.configuration();
    if let Some(config) = config {
        refuse_literal_credentials(cx, config)?;
    }
    let file = cx
        .config_path()
        .map(|path| path.path().to_string_lossy().into_owned());
    let mut values: Vec<ShownValue> = config
        .into_iter()
        .flat_map(|config| {
            let path = config.path().to_string_lossy().into_owned();
            config.values.iter().map(move |written| ShownValue {
                key: written.key.clone(),
                value: written.value.clone(),
                text: written.text.clone(),
                origin: ValueOrigin {
                    kind: ValueOriginKind::File,
                    key: None,
                    file: Some(path.clone()),
                    line: Some(written.line),
                },
            })
        })
        .collect();
    for (key, value) in defaults(config) {
        values.push(ShownValue {
            // A default's TOML spelling is its JSON text: the defaults are strings, integers,
            // booleans, and empty lists.
            text: value.to_string(),
            key,
            value,
            origin: ValueOrigin {
                kind: ValueOriginKind::Default,
                key: None,
                file: None,
                line: None,
            },
        });
    }
    Ok(ConfigShowDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file,
        values,
        warnings: Vec::new(),
    })
}

/// The default of each key `config` leaves out, with its value.
fn defaults(config: Option<&Configuration>) -> Vec<(String, serde_json::Value)> {
    let mut defaults = Vec::new();
    // A key counts as written when the typed configuration holds it, also when the file writes
    // it inside an inline table, which is shown as the one value the file writes.
    let unset = |set: bool, key: &str, value| (!set).then(|| (key.to_owned(), value));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.permission.is_some()),
        "defaults.permission-mode",
        json!("auto"),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.hooks.is_some()),
        "defaults.hooks",
        json!(true),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.backend.is_some()),
        "defaults.backend",
        json!("host"),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.instruction_sources.is_some()),
        "defaults.instruction-sources",
        json!([]),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.skill_sources.is_some()),
        "defaults.skill-sources",
        json!([]),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.defaults.preload_skills.is_some()),
        "defaults.preload-skills",
        json!([]),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.nested.max_depth.is_some()),
        "nested.max-depth",
        json!(1),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.harnesses.downloads.is_some()),
        "harnesses.downloads",
        json!("automatic"),
    ));
    defaults.extend(unset(
        config.is_some_and(|config| config.console.mouse.is_some()),
        "console.mouse",
        json!(true),
    ));
    if let Some(config) = config {
        defaults.extend(
            config
                .harnesses
                .by_kind
                .iter()
                .filter_map(|(kind, settings)| {
                    unset(
                        settings.secret_proxy.is_some(),
                        &format!("harnesses.{kind}.secret-proxy"),
                        json!(true),
                    )
                }),
        );
    }
    defaults
}
