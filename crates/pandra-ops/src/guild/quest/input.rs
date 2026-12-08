//! The input file of a quest's script: the request and the steps' outputs, under the names
//! templates give them, written from the values the quest holds without copying them.

use std::collections::BTreeMap;

use pandra_package::AgentName;
use serde::ser::{Serialize, SerializeMap as _, Serializer};
use serde_json::Value;

/// What a script's input file holds, borrowed from the quest:
/// `{"quest":{"prompt":R},"steps":{"previous":{"output":P},"<name>":{"output":O},...}}`.
#[derive(Clone, Copy)]
pub(super) struct ScriptInput<'a> {
    /// The request, `quest.prompt`.
    pub(super) request: &'a Value,
    /// `steps.previous.output`: the output of the step that ran before, or the request.
    pub(super) previous: &'a Value,
    /// The output of each step that ran, by its name.
    pub(super) outputs: &'a BTreeMap<AgentName, Value>,
}

impl Serialize for ScriptInput<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry(
            "quest",
            &Prompt {
                prompt: self.request,
            },
        )?;
        map.serialize_entry("steps", &Steps(*self))?;
        map.end()
    }
}

/// `{"prompt":R}`.
#[derive(serde::Serialize)]
struct Prompt<'a> {
    prompt: &'a Value,
}

/// `{"output":O}`.
#[derive(serde::Serialize)]
struct Output<'a> {
    output: &'a Value,
}

/// The `steps` object: `previous`, then each step that ran.
struct Steps<'a>(ScriptInput<'a>);

impl Serialize for Steps<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let ScriptInput {
            previous, outputs, ..
        } = self.0;
        let mut map = serializer.serialize_map(Some(outputs.len() + 1))?;
        map.serialize_entry("previous", &Output { output: previous })?;
        for (name, output) in outputs {
            map.serialize_entry(name, &Output { output })?;
        }
        map.end()
    }
}
