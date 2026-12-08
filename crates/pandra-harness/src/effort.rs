//! The effort level a harness applies when the model lacks the one a run asked for, and how a
//! run asks a harness which levels a model offers.

use std::ffi::OsString;
use std::path::PathBuf;

use pandra_protocol::Effort;

/// The level of `levels` nearest to `requested`: the next higher one, else the next lower one.
/// Pandra's levels are ordered by [`Effort::ALL`]; a level of the harness's own sits just above
/// the level the list names before it.
///
/// # Panics
///
/// Never: every [`Effort`] is in [`Effort::ALL`].
pub fn nearest_level(requested: Effort, levels: &[String]) -> Option<String> {
    let rank = |effort: Effort| {
        let index = Effort::ALL
            .iter()
            .position(|e| *e == effort)
            .expect("every level is in Effort::ALL");
        2 * i64::try_from(index).expect("five levels")
    };
    let wanted = rank(requested);
    let mut last = None;
    let ranked: Vec<(i64, &String)> = levels
        .iter()
        .map(|level| {
            let known = Effort::ALL.iter().find(|effort| effort.as_str() == level);
            let position = match known {
                Some(effort) => rank(*effort),
                None => last.map_or(-1, |rank| rank + 1),
            };
            last = Some(position);
            (position, level)
        })
        .collect();
    let higher = ranked.iter().find(|(position, _)| *position > wanted);
    let lower = ranked.iter().rev().find(|(position, _)| *position < wanted);
    higher.or(lower).map(|(_, level)| (*level).clone())
}

/// How a run asks the harness, before a launch that cannot report its effort, which effort
/// levels the model offers: a short command of the harness, in a folder of its own, whose answer
/// `parse` reads.
#[derive(Debug, Clone)]
pub struct EffortQuery {
    /// The harness's arguments.
    pub args: Vec<OsString>,
    /// The variables set over the run's environment.
    pub env: Vec<(String, String)>,
    /// The files to write first, at their paths in the query's folder, with their contents.
    pub files: Vec<(PathBuf, Vec<u8>)>,
    /// The links to make first, from a path in the query's folder to their target, which the
    /// query never reads itself.
    pub links: Vec<(PathBuf, PathBuf)>,
    /// Reads the command's standard output.
    pub parse: fn(&[u8]) -> Result<EffortLevels, String>,
}

/// The effort levels the harness offers for a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffortLevels {
    /// Whether the model's effort can be chosen.
    pub adjustable: bool,
    /// The level the model runs at unless told otherwise.
    pub current: Option<String>,
    /// The levels it offers, lightest first.
    pub available: Vec<String>,
}
