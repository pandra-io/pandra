//! What the 1Password and Bitwarden CLIs print, for the fake tool installed as `op` or `bw`
//! under a real fnox.

use crate::ToolScenario;

/// The scenarios in `data/store-tools/`, by file name without `.json`.
const SCENARIOS: [(&str, &str); 7] = [
    ("op-read", include_str!("../data/store-tools/op-read.json")),
    (
        "op-not-signed-in",
        include_str!("../data/store-tools/op-not-signed-in.json"),
    ),
    (
        "op-item-missing",
        include_str!("../data/store-tools/op-item-missing.json"),
    ),
    ("bw-get", include_str!("../data/store-tools/bw-get.json")),
    (
        "bw-locked",
        include_str!("../data/store-tools/bw-locked.json"),
    ),
    (
        "bw-not-found",
        include_str!("../data/store-tools/bw-not-found.json"),
    ),
    (
        "bw-not-logged-in",
        include_str!("../data/store-tools/bw-not-logged-in.json"),
    ),
];

/// The value `op-read` prints.
pub const OP_VALUE: &str = "dummy-op-value-11";

/// The value `bw-get` prints.
pub const BW_VALUE: &str = "dummy-bw-value-12";

/// The scenario `name` of `data/store-tools/` (such as `op-read` or `bw-locked`).
///
/// # Panics
///
/// When no scenario has that name, or its file is not a scenario.
pub fn store_tool_scenario(name: &str) -> ToolScenario {
    let (_, text) = SCENARIOS
        .iter()
        .find(|(known, _)| *known == name)
        .unwrap_or_else(|| panic!("no store tool scenario {name}"));
    serde_json::from_str(text).expect("a store tool scenario is a fake tool scenario")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scenario_loads_and_the_values_match() {
        for (name, _) in SCENARIOS {
            assert!(!store_tool_scenario(name).answers.is_empty(), "{name}");
        }
        let op = store_tool_scenario("op-read");
        assert_eq!(op.answers[0].args, ["read", "--no-newline"]);
        assert_eq!(op.answers[0].stdout, OP_VALUE);
        assert_eq!(op.answers[1].stdout, format!("{OP_VALUE}\n"));
        assert_eq!(store_tool_scenario("bw-get").answers[0].stdout, BW_VALUE);
    }
}
