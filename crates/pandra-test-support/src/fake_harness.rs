//! The scenario language of the fake harness, a program that speaks Claude Code's stream JSON
//! protocol from a script so tests of runs need no real harness.
//!
//! A scenario is a list of steps. `Expect` reads one line from standard input and checks it
//! against a pattern; the other steps act. Text in steps can name values to fill in when the step
//! runs: `${name}` is a value bound by an earlier `Expect`, `${arg:--session-id}` is the argument
//! after that flag on the command line (`${arg:--session-id|--resume}` takes the first of the
//! flags that is there), `${env:NAME}` is an environment variable, and `${mcp:SERVER.HEADER}` is a
//! header of a server in the file after `--mcp-config`, with a whole `${VAR}` value read from the
//! environment, as Claude Code sends what that file holds, `${canonical:NAME}` is the value of
//! `${NAME}` as a path with its links resolved, as Codex resolves its home, `${now}` is the
//! current time as RFC 3339 in UTC with milliseconds, as Claude Code records it, and
//! `${head8:NAME}` is the first 8 characters of what `${NAME}` gives, as a run's answer tool is
//! named from `${env:PANDRA_RUN_ID}`. There is no way to write a literal `${`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use pandra_protocol::Timestamp;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What follows the program's name in the file holding its scenario, next to the program.
pub const SCENARIO_SUFFIX: &str = ".scenario.json";

/// What follows the program's name in the file the program appends its records to.
pub const RECORD_SUFFIX: &str = ".record.jsonl";

/// What the fake harness does when started with `-p`, and what `--version` prints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    /// The text `--version` prints, such as `2.1.285 (Claude Code)`.
    pub version: String,
    /// What a run does, in order; the program exits 0 when they are done.
    pub steps: Vec<Step>,
}

/// One step of a [`Scenario`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Step {
    /// Reads one line of standard input, which must be JSON that contains `pattern` (objects
    /// need the pattern's keys, arrays the same length, everything else equality). Otherwise the
    /// program exits 97 with the mismatch on standard error.
    Expect {
        /// The subset the line must contain.
        pattern: Value,
        /// Names to bind, each to a JSON pointer into the matched line.
        #[serde(default)]
        bind: BTreeMap<String, String>,
        /// A file, relative to the program's directory, created once the line is read and
        /// recorded, which tests wait for.
        #[serde(default)]
        ack: Option<String>,
    },
    /// Writes one JSON line to standard output.
    Emit(Value),
    /// Writes a line of text to standard output as it is.
    EmitRaw(String),
    /// Writes the text of a file, relative to the program's directory, as `EmitRaw` writes its
    /// own: a message too long to encode and parse with the scenario quickly, such as one of
    /// 16 MiB in a debug build, goes in a file of its own.
    EmitFile(String),
    /// Writes a line of text to standard error.
    Stderr(String),
    /// Writes a file, relative to the working directory, creating its parent directories.
    WriteFile {
        /// Where.
        path: String,
        /// What.
        contents: String,
    },
    /// Creates a directory and its parents, relative to the working directory.
    CreateDir(String),
    /// Appends `text` and a newline to a file, relative to the working directory, creating the
    /// file and its parent directories, as a harness appends to its record of the conversation.
    AppendFile {
        /// Where.
        path: String,
        /// The line, without its newline.
        text: String,
    },
    /// Starts a program that stays in the harness's process group and outlives the harness's
    /// interest in it; its standard streams are closed.
    SpawnInGroup {
        /// The program and its arguments.
        command: Vec<String>,
    },
    /// Stops SIGTERM from ending the program, from here on.
    IgnoreTerm,
    /// Reads standard input to its end.
    WaitEof,
    /// Closes standard output and goes on, as a server whose writer ended while it still reads
    /// its input.
    CloseStdout,
    /// Closes standard input and goes on, as a harness that stops reading: a write to it fails.
    CloseStdin,
    /// Waits for SIGTERM or SIGINT, which the program catches from its start; like every wait
    /// that no input ends, it fails once nobody reads standard output.
    WaitSignal,
    /// Does nothing for `millis` milliseconds, so a person watching a run sees what it shows
    /// meanwhile.
    Pause {
        /// How long.
        millis: u64,
    },
    /// Waits until a file, relative to the program's directory, exists, which a test creates to
    /// let the scenario go on; it fails once nobody reads standard output.
    WaitFile(String),
    /// Waits, without reading, until at least `bytes` of standard input wait unread, as when a
    /// write longer than the pipe holds stalls, then creates the `ack` file, relative to the
    /// program's directory, which tests wait for; it fails once nobody reads standard output.
    WaitUnread {
        /// How many bytes.
        bytes: u64,
        /// The file created then.
        ack: String,
    },
    /// Reads one line, or one message of an attached client, without parsing or recording it,
    /// and writes its length in bytes, without the newline, to the `ack` file, relative to the
    /// program's directory, which appears with the whole count: a test of a message too long to
    /// record and match quickly, such as one of 16 MiB in a debug build, reads its length there.
    CountLine {
        /// The file written then.
        ack: String,
    },
    /// Sends a GET request as a harness would, through the proxy that `HTTPS_PROXY` and
    /// `HTTP_PROXY` name unless `NO_PROXY` exempts the host, trusting only the certificates in the
    /// file `SSL_CERT_FILE` names, and writes `{"status", "body", "error"}` to `record`.
    Fetch {
        /// The URL, with substitutions.
        url: String,
        /// Request headers, their values with substitutions.
        #[serde(default)]
        headers: BTreeMap<String, String>,
        /// A file, relative to the program's directory, that receives the outcome.
        record: String,
    },
    /// Copies the file that the command line's value after the flag `arg` names to `to`, relative
    /// to the program's directory, so a test can read a file the run removes afterwards. The copy
    /// is whole once it exists.
    RecordFile {
        /// The flag, such as `--mcp-config`, or a template naming the file, such as
        /// `${env:PI_CODING_AGENT_DIR}/mcp.json`.
        arg: String,
        /// Where the copy goes.
        to: String,
    },
    /// Starts the stdio MCP server `server` of the `--mcp-config` file as Claude Code starts one:
    /// its `command` with its `args`, `${NAME}` in the arguments and the `env` values expanded from
    /// the harness's own environment. The program gets only those `env` variables, with the
    /// harness's `PATH` and `HOME`, and closed standard streams; the step waits for it to exit and
    /// fails when it does not exit 0 or names a variable the harness lacks. Claude Code's own
    /// baseline for such a server is not reproduced.
    StartMcpServer {
        /// The server's name in `mcpServers`.
        server: String,
    },
    /// The steps of an attached client: in an invocation with `--remote unix://PATH`, as Codex's
    /// TUI attaches to its app server, the program connects to `PATH`, completes a WebSocket
    /// handshake as Codex's client does, and plays only the steps of the scenario's first
    /// `Attached` step, with `Expect` reading one text message and `Emit` sending one. Every other
    /// invocation skips it.
    Attached(Vec<Step>),
    /// The steps of a print-mode invocation, one whose arguments hold `-p`, as Antigravity CLI's
    /// effort query is: such an invocation plays only the steps of the scenario's first
    /// `Printed` step, and every other invocation skips it. A scenario without one plays its
    /// whole steps in every invocation, as Claude Code's `-p` runs do.
    Printed(Vec<Step>),
    /// Reads one line of standard input, as `Expect` does, and plays the steps of the first
    /// branch whose `contains` is part of a string in the line, such as the prompt's text, and
    /// whose `env` entries are each part of that variable's value in the program's environment,
    /// such as the `PANDRA_AGENT` that tells a quest's members apart. A line no branch matches
    /// exits 97. Unlike `Expect`, it writes no acknowledgement file, so a
    /// test cannot wait for the prompt's arrival on [`PROMPT_ACK`](crate::PROMPT_ACK).
    Choose {
        /// The branches, tried in order.
        branches: Vec<Branch>,
    },
    /// Exits with this status.
    Exit(i32),
    /// Sends itself this signal, which should end it.
    KillSelf(i32),
}

impl Step {
    /// An [`Step::Expect`] of `pattern` that binds nothing and writes no acknowledgement.
    pub fn expect(pattern: Value) -> Step {
        Step::Expect {
            pattern,
            bind: BTreeMap::new(),
            ack: None,
        }
    }

    /// This `Expect` also binding `name` to the JSON pointer `pointer` into the matched line.
    ///
    /// # Panics
    ///
    /// When the step is not an `Expect`.
    #[must_use]
    pub fn bind(mut self, name: &str, pointer: &str) -> Step {
        let Step::Expect { bind, .. } = &mut self else {
            panic!("only an Expect binds names, not {self:?}");
        };
        bind.insert(name.to_owned(), pointer.to_owned());
        self
    }

    /// This `Expect` creating the file `ack` once its line is read and recorded.
    ///
    /// # Panics
    ///
    /// When the step is not an `Expect`.
    #[must_use]
    pub fn ack(mut self, ack: &str) -> Step {
        let Step::Expect { ack: file, .. } = &mut self else {
            panic!("only an Expect acknowledges a line, not {self:?}");
        };
        *file = Some(ack.to_owned());
        self
    }
}

/// One branch of [`Step::Choose`], which matches when its `contains` and every `env` entry hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    /// The text a string in the line must contain; `None` requires nothing of the line.
    #[serde(default)]
    pub contains: Option<String>,
    /// Variables of the program's environment, each with text its value must contain, such as
    /// `{"PANDRA_AGENT": "agents/developer"}`; a variable that is not set fails its entry.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// What the program does then, in place of the `Choose` step.
    pub steps: Vec<Step>,
}

/// A value in a step that cannot be filled in.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SubstitutionError {
    /// `${name}` names nothing bound.
    #[error("nothing is bound to `{0}`")]
    Unbound(String),
    /// `${arg:FLAG}` names flags that are all absent or last.
    #[error("the command line has no value after `{0}`")]
    NoArgument(String),
    /// `${env:NAME}` names a variable that is not set.
    #[error("the environment has no `{0}`")]
    NoVariable(String),
    /// A `${` without its `}`.
    #[error("`${{` is not closed in `{0}`")]
    Unclosed(String),
    /// A pointer of a `bind` that matches nothing in the line.
    #[error("the line has nothing at `{0}`")]
    NoPointer(String),
    /// `${mcp:SERVER.HEADER}` names no header of the `--mcp-config` file.
    #[error("the --mcp-config file has no header `{0}`")]
    NoHeader(String),
    /// `${canonical:NAME}` names a path that cannot be resolved.
    #[error("`{0}` cannot be resolved")]
    Unresolved(String),
}

/// Its message, for the fake programs, which report their trouble as text.
impl From<SubstitutionError> for String {
    fn from(error: SubstitutionError) -> String {
        error.to_string()
    }
}

/// The values steps can name.
#[derive(Debug, Clone)]
pub struct Substitutions {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    bound: BTreeMap<String, String>,
}

impl Substitutions {
    /// Starts with the program's arguments and environment and nothing bound.
    pub fn new(argv: Vec<String>, env: BTreeMap<String, String>) -> Self {
        Self {
            argv,
            env,
            bound: BTreeMap::new(),
        }
    }

    /// Binds each name of `bind` to the string (or, for any other JSON, the text) found by its
    /// pointer in `line`.
    ///
    /// # Errors
    ///
    /// When a pointer matches nothing; the names bound before it stay bound.
    pub fn bind_line(
        &mut self,
        bind: &BTreeMap<String, String>,
        line: &Value,
    ) -> Result<(), SubstitutionError> {
        for (name, pointer) in bind {
            let found = line
                .pointer(pointer)
                .ok_or_else(|| SubstitutionError::NoPointer(pointer.clone()))?;
            let text = match found {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            self.bound.insert(name.clone(), text);
        }
        Ok(())
    }

    /// Fills in every `${...}` of `text`.
    ///
    /// # Errors
    ///
    /// When a name has no value.
    pub fn expand(&self, text: &str) -> Result<String, SubstitutionError> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after
                .find('}')
                .ok_or_else(|| SubstitutionError::Unclosed(text.to_owned()))?;
            out.push_str(&self.lookup(&after[..end])?);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Fills in every string of `value`, object keys excepted.
    ///
    /// # Errors
    ///
    /// When a name has no value.
    pub fn expand_value(&self, value: &Value) -> Result<Value, SubstitutionError> {
        Ok(match value {
            Value::String(text) => Value::String(self.expand(text)?),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.expand_value(item))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, item)| Ok((key.clone(), self.expand_value(item)?)))
                    .collect::<Result<_, SubstitutionError>>()?,
            ),
            other => other.clone(),
        })
    }

    fn lookup(&self, name: &str) -> Result<String, SubstitutionError> {
        if let Some(name) = name.strip_prefix("head8:") {
            Ok(self.lookup(name)?.chars().take(8).collect())
        } else if let Some(flags) = name.strip_prefix("arg:") {
            // A run passes one of the flags, as `--session-id` or `--resume` names the
            // conversation, so the first that is present wins.
            flags
                .split('|')
                .find_map(|flag| {
                    self.argv.iter().enumerate().find_map(|(at, arg)| {
                        arg.strip_prefix(flag)
                            .and_then(|rest| rest.strip_prefix('='))
                            .or_else(|| {
                                (arg == flag)
                                    .then(|| self.argv.get(at + 1).map(String::as_str))
                                    .flatten()
                            })
                    })
                })
                .map(str::to_owned)
                .ok_or_else(|| SubstitutionError::NoArgument(flags.to_owned()))
        } else if let Some(variable) = name.strip_prefix("env:") {
            self.env
                .get(variable)
                .cloned()
                .ok_or_else(|| SubstitutionError::NoVariable(variable.to_owned()))
        } else if let Some(header) = name.strip_prefix("mcp:") {
            let missing = || SubstitutionError::NoHeader(header.to_owned());
            let (server, field) = header.split_once('.').ok_or_else(missing)?;
            let file = self.lookup("arg:--mcp-config")?;
            let document: Value = std::fs::read(&file)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .ok_or_else(missing)?;
            let value = document
                .pointer(&format!("/mcpServers/{server}/headers/{field}"))
                .and_then(Value::as_str)
                .ok_or_else(missing)?;
            match value
                .strip_prefix("${")
                .and_then(|rest| rest.strip_suffix('}'))
            {
                Some(variable) => self.lookup(&format!("env:{variable}")),
                None => Ok(value.to_owned()),
            }
        } else if let Some(inner) = name.strip_prefix("canonical:") {
            let path = self.lookup(inner)?;
            std::fs::canonicalize(&path)
                .map(|resolved| resolved.to_string_lossy().into_owned())
                .map_err(|_| SubstitutionError::Unresolved(path))
        } else if name == "now" {
            Ok(now())
        } else {
            self.bound
                .get(name)
                .cloned()
                .ok_or_else(|| SubstitutionError::Unbound(name.to_owned()))
        }
    }
}

/// The current time as RFC 3339 in UTC with milliseconds, such as `2026-11-17T09:30:00.250Z`.
fn now() -> String {
    let time = SystemTime::now();
    let millis = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.subsec_millis());
    let seconds = Timestamp::from_system_time(time).to_string();
    let whole = seconds.strip_suffix('Z').unwrap_or(&seconds);
    format!("{whole}.{millis:03}Z")
}

/// Whether `actual` contains `pattern`: an object has every key of the pattern's with a matching
/// value, an array has the same length and matching elements, anything else is equal.
pub fn matches(pattern: &Value, actual: &Value) -> bool {
    match (pattern, actual) {
        (Value::Object(wanted), Value::Object(found)) => wanted
            .iter()
            .all(|(key, wanted)| found.get(key).is_some_and(|found| matches(wanted, found))),
        (Value::Array(wanted), Value::Array(found)) => {
            wanted.len() == found.len()
                && wanted
                    .iter()
                    .zip(found)
                    .all(|(wanted, found)| matches(wanted, found))
        }
        _ => pattern == actual,
    }
}

/// What one start of the fake harness received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invocation {
    /// The command line, program name included.
    pub argv: Vec<String>,
    /// The working directory.
    pub cwd: PathBuf,
    /// The environment, with non-UTF-8 text replaced.
    pub env: BTreeMap<String, String>,
    /// The lines read from standard input, in order.
    pub stdin: Vec<String>,
    /// The process group.
    pub pgid: i32,
    /// The session.
    pub sid: i32,
    /// Whether `/dev/tty` could be opened, that is, whether there is a controlling terminal.
    pub has_tty: bool,
    /// The process.
    pub pid: i32,
}

/// One line of the record file: the program appends the start at once and each input line as it
/// reads it, so the file tells what arrived even when the program dies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum Record {
    /// A start, with no input lines yet.
    Start(Invocation),
    /// A line read from standard input by the process `pid`.
    Stdin {
        /// The process that read it.
        pid: i32,
        /// The line, without its newline.
        line: String,
    },
}

/// Joins the records of a file into one [`Invocation`] per start; a line of a process that never
/// started is dropped.
pub(crate) fn fold_records(records: impl IntoIterator<Item = Record>) -> Vec<Invocation> {
    let mut invocations: Vec<Invocation> = Vec::new();
    for record in records {
        match record {
            Record::Start(invocation) => invocations.push(invocation),
            Record::Stdin { pid, line } => {
                if let Some(invocation) = invocations.iter_mut().rfind(|i| i.pid == pid) {
                    invocation.stdin.push(line);
                }
            }
        }
    }
    invocations
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn scenario_reads_and_fills_in_bound_and_argument_values() {
        let scenario: Scenario = serde_json::from_value(json!({
            "version": "2.1.285 (Claude Code)",
            "steps": [
                {"Expect": {"pattern": {"type": "user"}, "bind": {"uuid": "/uuid"}}},
                {"Emit": {"id": "${uuid}", "session": ["${arg:--session-id}", "${env:HOME}"]}},
                "WaitEof",
                {"Exit": 3}
            ]
        }))
        .expect("the scenario reads");
        let [
            Step::Expect { bind, .. },
            Step::Emit(emitted),
            Step::WaitEof,
            Step::Exit(3),
        ] = scenario.steps.as_slice()
        else {
            panic!("unexpected steps: {:?}", scenario.steps);
        };

        let argv = ["claude", "--session-id", "s-1"].map(String::from).to_vec();
        let env = BTreeMap::from([("HOME".to_owned(), "/home/x".to_owned())]);
        let mut substitutions = Substitutions::new(argv, env);
        substitutions
            .bind_line(bind, &json!({"type": "user", "uuid": "u-1"}))
            .expect("the pointer matches");

        assert_eq!(
            substitutions
                .expand_value(emitted)
                .expect("all names known"),
            json!({"id": "u-1", "session": ["s-1", "/home/x"]})
        );
    }
}
