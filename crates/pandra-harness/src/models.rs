//! The models a harness offers for a new target, which a setup lists before it asks for one.

use std::ffi::OsString;

/// The most models a listing keeps.
pub const MAX_MODELS: usize = 100;

/// A model as a harness's `--model` takes it, with the harness's description of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessModel {
    /// The name `--model` takes.
    pub name: String,
    /// What the harness says of it.
    pub description: String,
}

/// Where a harness's models come from.
#[derive(Debug, Clone)]
pub enum ModelList {
    /// The harness lists none.
    None,
    /// A list the adapter knows: each model's name and description.
    Fixed(&'static [(&'static str, &'static str)]),
    /// A short run of the harness that answers with its models.
    Query(ModelQuery),
}

/// How a setup asks the harness for its models: a run of the harness in a folder of its own,
/// whose standard input stays open after `input`, until a line of its output is the answer.
#[derive(Debug, Clone)]
pub struct ModelQuery {
    /// The harness's arguments.
    pub args: Vec<OsString>,
    /// The variables set beside `PATH` and `HOME`.
    pub env: Vec<(String, OsString)>,
    /// What is written to its standard input.
    pub input: Vec<u8>,
    /// Whether a line of its output, without its line break, is the answer.
    pub answered: fn(&[u8]) -> bool,
    /// Reads the answer's line, without its line break: at most [`MAX_MODELS`] models, or the
    /// harness's own message when it refused, as it wrote it.
    pub parse: fn(&[u8]) -> Result<Vec<HarnessModel>, String>,
}
