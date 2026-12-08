//! Claude Code's `cost-state` lines in the record of a conversation, which hold the conversation's
//! cost so far. Claude Code writes one when a process ends, and when it resumes the conversation it
//! restores the cost of the last such line of the conversation that passes its checks, skipping the
//! lines that fail them, then reports `total_cost_usd` counting from that cost.

use std::collections::BTreeMap;

use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;
use serde::Deserialize;

/// The largest `totalCostUSD` Claude Code restores.
const MAX_COST: f64 = 1e9;

/// The largest duration, line count, or token count Claude Code restores, and the largest sum
/// over the models of each token count it checks.
const MAX_COUNT: f64 = 1e15;

/// The cost the line `line` of the record of the conversation `native` sets: its `totalCostUSD`
/// when it is a `cost-state` line of that conversation that passes Claude Code's checks, `None`
/// otherwise. As Claude Code does, NUL bytes before the line's JSON are ignored.
pub(crate) fn restored_cost(line: &[u8], native: &str) -> Option<f64> {
    let nuls = line.iter().take_while(|&&byte| byte == 0).count();
    let state: CostState = serde_json::from_slice(&line[nuls..]).ok()?;
    let sum = |count: fn(&ModelUsage) -> f64| state.model_usage.values().map(count).sum::<f64>();
    let sums_fit = [
        sum(|model| model.input_tokens.0),
        sum(|model| model.output_tokens.0),
        sum(|model| model.cache_read_input_tokens.0),
        sum(|model| model.cache_creation_input_tokens.0),
    ]
    .iter()
    .all(|&total| total <= MAX_COUNT);
    let names_fit = state.model_usage.keys().all(|name| model_name(name));
    let valid = state.kind == "cost-state"
        && state.session_id == native
        && state.total_cost_usd.0 <= MAX_COST
        && sums_fit
        && names_fit;
    valid.then_some(state.total_cost_usd.0)
}

/// Whether Claude Code takes `name` as a model's name: one character or more, none a control or
/// format character.
fn model_name(name: &str) -> bool {
    let categories = CodePointMapData::<GeneralCategory>::new();
    !name.is_empty()
        && name.chars().all(|c| {
            !matches!(
                categories.get(c),
                GeneralCategory::Control | GeneralCategory::Format
            )
        })
}

/// A `cost-state` line, with the fields Claude Code requires of one; it ignores the others.
#[derive(Debug, Deserialize)]
struct CostState {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "sessionId")]
    session_id: String,
    #[serde(rename = "totalCostUSD")]
    total_cost_usd: Count,
    #[serde(rename = "totalAPIDuration")]
    _api_duration: Count,
    #[serde(rename = "totalAPIDurationWithoutRetries")]
    _api_duration_without_retries: Count,
    #[serde(rename = "totalToolDuration")]
    _tool_duration: Count,
    #[serde(rename = "totalLinesAdded")]
    _lines_added: Count,
    #[serde(rename = "totalLinesRemoved")]
    _lines_removed: Count,
    #[serde(rename = "totalDuration")]
    _duration: Count,
    #[serde(rename = "startTime")]
    _start_time: Count,
    #[serde(rename = "modelUsage")]
    model_usage: BTreeMap<String, ModelUsage>,
    #[serde(rename = "hasUnknownModelCost")]
    _unknown_model_cost: Option<bool>,
}

/// One model's usage in a `cost-state` line.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelUsage {
    input_tokens: Count,
    output_tokens: Count,
    #[serde(rename = "thinkingTokens")]
    _thinking_tokens: Option<Count>,
    cache_read_input_tokens: Count,
    cache_creation_input_tokens: Count,
    #[serde(rename = "cacheCreationEphemeral5mInputTokens")]
    _cache_creation_5m: Option<Count>,
    #[serde(rename = "cacheCreationEphemeral1hInputTokens")]
    _cache_creation_1h: Option<Count>,
    #[serde(rename = "webSearchRequests")]
    _web_search_requests: Count,
    #[serde(rename = "costUSD")]
    _cost_usd: Count,
}

/// A number Claude Code restores: finite, not negative, and at most [`MAX_COUNT`].
#[derive(Debug, Deserialize)]
#[serde(try_from = "f64")]
struct Count(f64);

impl TryFrom<f64> for Count {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if (0.0..=MAX_COUNT).contains(&value) {
            Ok(Count(value))
        } else {
            Err("a negative number, or one larger than Claude Code restores")
        }
    }
}
