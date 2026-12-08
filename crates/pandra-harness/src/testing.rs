//! Test helpers for harness adapters: reduced transcript loading and default launch/preparation
//! inputs.
//!
//! Built only under the `test-util` feature, which only adapter test targets enable.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use pandra_fs::EnvVars;
use pandra_package::Package;
use pandra_protocol::{InteractionMode, PermissionMode, SessionId};
use serde_json::Value;

use crate::{ConversationStart, LaunchInput, PrepareInput, PreparedSkills};

static EMPTY_ENV: LazyLock<EnvVars> = LazyLock::new(EnvVars::default);
static EMPTY_HOST_FILES: BTreeMap<&'static str, Vec<u8>> = BTreeMap::new();
static EMPTY_SETTINGS: BTreeMap<String, Value> = BTreeMap::new();

/// Which way a recorded transcript line went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Written to the harness by the recorder.
    In,
    /// Read from the harness's standard output.
    Out,
}

/// One line of a reduced harness transcript.
#[derive(Debug, Clone)]
pub struct Recorded {
    /// Whether the line was written to or read from the harness.
    pub dir: Dir,
    /// The raw line text.
    pub text: String,
}

impl Recorded {
    /// Parses the line as JSON, returning `None` when it is not JSON.
    #[must_use]
    pub fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.text).ok()
    }

    /// Parses the line as JSON, panicking if it is not valid JSON.
    ///
    /// # Panics
    ///
    /// When the recorded line is not valid JSON.
    #[must_use]
    pub fn expect_json(&self) -> Value {
        serde_json::from_str(&self.text).expect("a transcript line is JSON")
    }

    /// Whether the harness wrote the line and its JSON `"type"` field equals `kind`.
    #[must_use]
    pub fn is_out(&self, kind: &str) -> bool {
        self.dir == Dir::Out && self.json().is_some_and(|message| message["type"] == kind)
    }
}

/// Loader for reduced JSONL harness transcripts under `tests/transcripts/<version>/<name>.jsonl`.
#[derive(Debug)]
pub struct Transcript;

impl Transcript {
    /// Reads `tests/transcripts/<version>/<name>.jsonl` relative to `manifest_dir`.
    ///
    /// # Panics
    ///
    /// When the file cannot be read or any line is not a valid `{ "dir", "line" }` record.
    #[must_use]
    pub fn load(manifest_dir: &str, version: &str, name: &str) -> Vec<Recorded> {
        let path = Path::new(manifest_dir)
            .join("tests/transcripts")
            .join(version)
            .join(format!("{name}.jsonl"));
        let contents =
            fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        contents
            .lines()
            .map(|line| {
                let record: Value =
                    serde_json::from_str(line).expect("a transcript record is JSON");
                let dir = match record["dir"].as_str() {
                    Some("in") => Dir::In,
                    Some("out") => Dir::Out,
                    other => panic!("{name}: a record goes {other:?}"),
                };
                let text = record["line"].as_str().expect("a record holds its line");
                Recorded {
                    dir,
                    text: text.to_owned(),
                }
            })
            .collect()
    }
}

/// Parses one JSON line written by a codec.
///
/// # Panics
///
/// When `line` is not valid JSON.
#[must_use]
pub fn parse_json_line(line: &[u8]) -> Value {
    serde_json::from_slice(line).expect("the codec writes JSON")
}

impl LaunchInput<'static> {
    /// A headless launch of a new session in auto permission mode with an empty environment and no
    /// host files. Tests override only the fields they exercise using struct-update syntax.
    #[must_use]
    pub fn test() -> LaunchInput<'static> {
        LaunchInput::new(
            ConversationStart::New {
                session: SessionId::from_random_bytes([0x11; 16]),
            },
            InteractionMode::Headless,
            PermissionMode::Auto,
            &EMPTY_ENV,
            &EMPTY_HOST_FILES,
        )
    }
}

impl<'a> PrepareInput<'a> {
    /// A preparation input for `package` and `skills` with no harness settings, features,
    /// instructions, or hooks. Tests override only the fields they exercise.
    #[must_use]
    pub fn test(package: &'a Package, skills: &'a PreparedSkills) -> PrepareInput<'a> {
        PrepareInput {
            package,
            skills,
            harness_settings: &EMPTY_SETTINGS,
            features: &[],
            instructions: None,
            hooks: &[],
        }
    }
}

/// Builders for expected [`RecordEntry`](crate::RecordEntry) values in adapter record tests.
pub mod record {
    use std::fs;
    use std::path::Path;

    use pandra_protocol::{ToolKind, parse_rfc3339};
    use serde_json::Value;

    use crate::{Adapter, EntryBody, RecordEntry, SkillDirs, Unreadable};

    /// Reads `tests/records/<relative>.jsonl` under `manifest_dir` line by line through
    /// `adapter.record_entries`.
    ///
    /// # Panics
    ///
    /// When the record file cannot be read.
    #[must_use]
    pub fn read_file(
        manifest_dir: &str,
        relative: &str,
        adapter: &dyn Adapter,
        skill_dirs: &SkillDirs,
    ) -> Vec<Result<RecordEntry, Unreadable>> {
        let path = Path::new(manifest_dir)
            .join("tests/records")
            .join(format!("{relative}.jsonl"));
        let contents =
            fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        contents
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .flat_map(|line| match adapter.record_entries(line, skill_dirs) {
                Ok(entries) => entries.into_iter().map(Ok).collect(),
                Err(error) => vec![Err(error)],
            })
            .collect()
    }

    /// A record entry stamped at the RFC 3339 timestamp `time`.
    ///
    /// # Panics
    ///
    /// When `time` is not a valid RFC 3339 timestamp.
    #[must_use]
    pub fn entry(time: &str, body: EntryBody) -> RecordEntry {
        RecordEntry {
            recorded_at: Some(parse_rfc3339(time).expect("a valid time")),
            body,
        }
    }

    /// Wraps `entries` as `Ok` results when every line is readable.
    #[must_use]
    pub fn readable(entries: Vec<RecordEntry>) -> Vec<Result<RecordEntry, Unreadable>> {
        entries.into_iter().map(Ok).collect()
    }

    /// A user message entry body.
    #[must_use]
    pub fn user(text: &str) -> EntryBody {
        EntryBody::UserMessage {
            text: text.to_owned(),
        }
    }

    /// An agent message entry body.
    #[must_use]
    pub fn agent(text: &str) -> EntryBody {
        EntryBody::AgentMessage {
            text: text.to_owned(),
        }
    }

    /// A thought entry body.
    #[must_use]
    pub fn thought(text: &str) -> EntryBody {
        EntryBody::Thought {
            text: text.to_owned(),
        }
    }

    /// A tool call entry body with no skill reads.
    #[must_use]
    pub fn call(id: &str, title: &str, kind: ToolKind, input: Value) -> EntryBody {
        EntryBody::ToolCall {
            id: id.to_owned(),
            title: title.to_owned(),
            kind,
            input: Some(input),
            skills: Vec::new(),
        }
    }

    /// A succeeded tool result entry body.
    #[must_use]
    pub fn done(id: &str, output: &str) -> EntryBody {
        EntryBody::ToolResult {
            id: id.to_owned(),
            failed: false,
            output: output.to_owned(),
        }
    }

    /// A failed tool result entry body.
    #[must_use]
    pub fn failed(id: &str, output: &str) -> EntryBody {
        EntryBody::ToolResult {
            id: id.to_owned(),
            failed: true,
            output: output.to_owned(),
        }
    }
}
