//! The effort levels of a model: how `agy` is asked for them before a TUI launch, how its answer
//! is read, and which level a run asks `agy` for.

use std::path::Path;

use pandra_harness::{EffortLevels, EffortQuery, HomeEntry, nearest_level};
use pandra_protocol::{Effort, InteractionMode};
use serde::Deserialize;

use crate::adapter::TOKEN_FILE;
use crate::launch::NO_AUTO_UPDATE;
use crate::prepare::SETTINGS_JSON;

/// The level of `levels` a run asks for: `requested` when the model offers it, else the nearest.
pub(crate) fn level(requested: Effort, levels: &[String]) -> Option<String> {
    if levels.iter().any(|level| level == requested.as_str()) {
        Some(requested.as_str().to_owned())
    } else {
        nearest_level(requested, levels)
    }
}

/// `agy -p /effort --output-format json` in `query_home`, for a TUI run only: print mode answers
/// the command without a model turn. The query's home holds the settings the preparation
/// generated and a link to the user's login, which the query never reads.
pub(crate) fn query(
    query_home: &Path,
    home: &[HomeEntry],
    user_home: &Path,
    model: Option<&str>,
    interaction: InteractionMode,
) -> Option<EffortQuery> {
    if interaction != InteractionMode::Tui {
        return None;
    }
    let gemini = query_home.join(".gemini");
    let mut args = vec![
        format!("--gemini_dir={}", gemini.display()).into(),
        "-p".into(),
        "/effort".into(),
        "--output-format".into(),
        "json".into(),
    ];
    if let Some(model) = model {
        args.extend(["--model".into(), model.into()]);
    }
    let files = home
        .iter()
        .filter_map(|entry| match entry {
            HomeEntry::File { path, contents, .. } if path == SETTINGS_JSON => {
                Some((query_home.join(path), contents.clone()))
            }
            _ => None,
        })
        .collect();
    Some(EffortQuery {
        args,
        env: vec![(NO_AUTO_UPDATE.to_owned(), "true".to_owned())],
        files,
        links: vec![(
            gemini.join(TOKEN_FILE),
            user_home.join(".gemini").join(TOKEN_FILE),
        )],
        parse,
    })
}

/// The JSON answer of `/effort` in print mode, `agy` 1.5.24.
#[derive(Deserialize)]
struct Answer {
    command: Command,
}

#[derive(Deserialize)]
struct Command {
    name: String,
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    adjustable: bool,
    #[serde(default)]
    current: Option<String>,
    #[serde(default)]
    available: Vec<String>,
}

/// Reads the answer of `/effort`.
fn parse(output: &[u8]) -> Result<EffortLevels, String> {
    let answer: Answer = serde_json::from_slice(output).map_err(|error| error.to_string())?;
    if answer.command.name != "effort" {
        return Err("the answer is not the effort command's".to_owned());
    }
    let Data {
        adjustable,
        current,
        available,
    } = answer.command.data;
    Ok(EffortLevels {
        adjustable,
        current,
        available,
    })
}

#[cfg(test)]
mod tests {
    use pandra_protocol::Effort;

    use super::level;

    /// The levels as `agy` names them.
    fn levels(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_run_asks_for_its_level_or_the_nearest() {
        let three = levels(&["low", "medium", "high"]);
        let rows = [
            (
                "an offered level",
                Effort::High,
                three.clone(),
                Some("high"),
            ),
            ("max above them all", Effort::Max, three, Some("high")),
            (
                "low below them all",
                Effort::Low,
                levels(&["medium", "high"]),
                Some("medium"),
            ),
            ("no levels", Effort::Low, Vec::new(), None),
        ];
        for (row, requested, offered, expected) in rows {
            assert_eq!(level(requested, &offered).as_deref(), expected, "{row}");
        }
    }
}
