//! Pandra's answer tool: an MCP server on standard input and output with one tool, `submit`,
//! whose input schema is a run's output schema. A harness without structured answers of its own
//! starts it, and its agent gives the final answer by calling the tool. Each call is checked
//! against the schema and recorded in the answer file, which the run reads.
//!
//! What it reads comes from the harness and, through it, from the agent, so each line, each
//! call's arguments, and the run's whole use of the tool are bounded. The counts live in a file
//! beside the answer file, so a server the harness starts again in the same run goes on from
//! them. A line-framed loop of its own, rather than `rmcp`, gives its input these bounds.

use std::io::{self, BufRead, Read as _, Write};
use std::path::{Path, PathBuf};

use pandra_fs::{OpenMode, Opened, open_regular, write_atomic_unsynced};
use pandra_ops::{AnswerValidator, OutputSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MIB: u64 = 1024 * 1024;

/// How much of a run's use of the answer tool one server and those started after it take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnswerToolLimits {
    /// The most bytes read, every line counted, an overlong one included.
    pub read: u64,
    /// The most bytes written: the answers, the answer files, and the counts.
    pub written: u64,
    /// The most `tools/call` requests.
    pub calls: u32,
}

impl AnswerToolLimits {
    /// The limits of a run.
    pub const RUN: Self = Self {
        read: 64 * MIB,
        written: 64 * MIB,
        calls: 20,
    };
}

/// The most bytes of a line before its `\n`.
const MAX_LINE: u64 = 2 * MIB;

/// The most bytes of a call's arguments, serialized.
const MAX_ARGUMENTS: usize = 1024 * 1024;

/// How many refused calls a run takes; the last of them ends the answers.
const MAX_REFUSED: u32 = 5;

/// How many reasons a refusal gives.
const REASONS: usize = 5;

/// The most bytes of one reason, which can quote the agent's answer.
const MAX_REASON: usize = 4096;

/// The most bytes of the counts file read at the start.
const MAX_COUNTS: u64 = 4096;

/// What each write of the counts is charged: more than the longest record, whose numbers have
/// 20 digits at most.
const COUNTS_CHARGE: u64 = 256;

/// The part of the written budget that only the record ending the budget may take: an answer
/// file of 2 MiB at most, and the last counts.
const RESERVE: u64 = 2 * MIB + 4096;

/// The protocol versions the server answers with, the newest first, as `rmcp` negotiates them.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The tool's name.
const TOOL: &str = "submit";

const DESCRIPTION: &str = "Submits your final answer. Call it once, when your work is done, \
    with the answer as its arguments.";

const RECORDED: &str = "Answer recorded. End your turn now.";
const AGAIN: &str = "Call submit again with a corrected answer.";
const NO_MORE: &str = "No more answers are taken in this run.";
const SPENT: &str = "the answer tool's budget for this run is spent";
const UNREADABLE: &str = "the answer tool's counts for this run cannot be read";

/// The counts of a run's use of the tool, as the counts file holds them.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
struct Used {
    read: u64,
    written: u64,
    calls: u32,
    refused: u32,
    /// Whether the run has an accepted answer, which a refused call never replaces.
    accepted: bool,
}

/// Serves the answer tool for `schema` on `input` and `output` until the input ends, recording
/// each call in the file `answer` and the run's counts in `answer` with `.used` appended.
///
/// # Errors
///
/// When the schema does not compile, when a line is longer than 2 MiB, when the counts file
/// cannot be read, when the run's budget is spent, which also writes `exhausted` to the answer
/// file, and when reading, writing, or replacing a file fails.
pub fn serve_answer_tool(
    schema: OutputSchema,
    answer: &Path,
    limits: AnswerToolLimits,
    mut input: impl BufRead,
    output: impl Write,
) -> io::Result<()> {
    let validator = AnswerValidator::new(&schema)
        .map_err(|issue| io::Error::new(io::ErrorKind::InvalidInput, issue.message))?;
    let mut used_path = answer.as_os_str().to_owned();
    used_path.push(".used");
    let mut server = Server {
        validator,
        schema: schema.value,
        answer,
        used_path: PathBuf::from(used_path),
        limits,
        used: Used::default(),
        output,
    };
    match read_used(&server.used_path) {
        Some(used) => server.used = used,
        None => return server.spend(UNREADABLE),
    }
    if server.spent() {
        return Err(io::Error::other(SPENT));
    }
    loop {
        // One byte past what is left tells a read that passes the budget from one that ends at it.
        let left = limits.read.saturating_sub(server.used.read);
        let cap = (MAX_LINE + 1).min(left.saturating_add(1));
        let mut line = Vec::new();
        input.by_ref().take(cap).read_until(b'\n', &mut line)?;
        let length = u64::try_from(line.len()).unwrap_or(u64::MAX);
        if length == 0 {
            return Ok(());
        }
        server.used.read = server.used.read.saturating_add(length);
        if server.used.read > limits.read {
            return server.spend(SPENT);
        }
        if line.last() != Some(&b'\n') {
            server.charge(0)?;
            if length > MAX_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a line is longer than 2 MiB",
                ));
            }
            // The input ended inside a line.
            return Ok(());
        }
        server.answer_line(&line)?;
    }
}

/// The counts in the file at `path`: none when there is no file, and `None` when it cannot be
/// read, is not a regular file, is larger than 4 KiB, or does not hold the counts.
fn read_used(path: &Path) -> Option<Used> {
    match open_regular(path, OpenMode::Read) {
        Ok(Opened::Missing) => Some(Used::default()),
        Ok(Opened::File(file)) => {
            let mut bytes = Vec::new();
            file.take(MAX_COUNTS + 1).read_to_end(&mut bytes).ok()?;
            if u64::try_from(bytes.len()).ok()? > MAX_COUNTS {
                return None;
            }
            serde_json::from_slice(&bytes).ok()
        }
        Ok(Opened::NotRegular) | Err(_) => None,
    }
}

/// A JSON-RPC message, with only the fields the server reads.
#[derive(Deserialize)]
struct Message {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
}

/// What a call does: its result, and what the answer file then holds when it changes.
struct Call {
    result: Value,
    file: Option<Value>,
}

struct Server<'a, W> {
    validator: AnswerValidator,
    schema: Value,
    answer: &'a Path,
    used_path: PathBuf,
    limits: AnswerToolLimits,
    used: Used,
    output: W,
}

impl<W: Write> Server<'_, W> {
    /// Whether the written budget is past its reserve, which only the record that ends the budget
    /// enters, and which it spends whole.
    fn spent(&self) -> bool {
        self.limits.written.saturating_sub(self.used.written) < RESERVE
    }

    /// Answers one line: charges what it writes and writes the counts, then the answer file when
    /// a call changes it, then the answer.
    fn answer_line(&mut self, line: &[u8]) -> io::Result<()> {
        let (id, outcome) = match serde_json::from_slice::<Message>(line) {
            Err(_) => (Value::Null, Err((-32700, "parse error"))),
            // A notification, or a client's answer to a request, is not answered.
            Ok(Message { id: None, .. } | Message { method: None, .. }) => {
                return self.charge(0);
            }
            Ok(Message {
                id: Some(id),
                method: Some(method),
                params,
            }) => {
                let outcome = match method.as_str() {
                    "initialize" => Ok(Call {
                        result: initialize(&params),
                        file: None,
                    }),
                    "ping" => Ok(Call {
                        result: json!({}),
                        file: None,
                    }),
                    "tools/list" => Ok(Call {
                        result: json!({"tools": [{
                            "name": TOOL,
                            "description": DESCRIPTION,
                            "inputSchema": self.schema,
                        }]}),
                        file: None,
                    }),
                    "tools/call" => {
                        self.used.calls = self.used.calls.saturating_add(1);
                        if self.used.calls > self.limits.calls {
                            return self.spend(SPENT);
                        }
                        self.call(&params)
                    }
                    _ => Err((-32601, "method not found")),
                };
                (id, outcome)
            }
        };
        let (reply, file) = match outcome {
            Ok(Call { result, file }) => {
                (json!({"jsonrpc": "2.0", "id": id, "result": result}), file)
            }
            Err((code, message)) => (
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
                None,
            ),
        };
        let mut reply = serde_json::to_vec(&reply).map_err(io::Error::other)?;
        reply.push(b'\n');
        let file = file
            .map(|file| serde_json::to_vec(&file).map_err(io::Error::other))
            .transpose()?;
        let length = |bytes: &[u8]| u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.charge(length(&reply) + file.as_deref().map_or(0, length))?;
        if let Some(file) = file {
            write_atomic_unsynced(self.answer, &file, 0o600).map_err(io::Error::other)?;
        }
        self.output.write_all(&reply)?;
        self.output.flush()
    }

    /// A `tools/call`, already counted.
    fn call(&mut self, params: &Value) -> Result<Call, (i64, &'static str)> {
        if params.get("name").and_then(Value::as_str) != Some(TOOL) {
            return Err((-32602, "unknown tool"));
        }
        if self.used.refused >= MAX_REFUSED {
            return Ok(Call {
                result: error_text(NO_MORE),
                file: None,
            });
        }
        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
        let size = serde_json::to_vec(&arguments).map_or(usize::MAX, |bytes| bytes.len());
        let (answer, mut reasons, more) = if size > MAX_ARGUMENTS {
            (
                Value::Null,
                vec!["the answer is larger than 1 MiB".to_owned()],
                0,
            )
        } else {
            let Some((reasons, more)) = self.validator.failures(&arguments, REASONS) else {
                self.used.accepted = true;
                return Ok(Call {
                    result: text(RECORDED),
                    file: Some(json!({"status": "accepted", "answer": arguments})),
                });
            };
            (arguments, reasons, more)
        };
        for reason in &mut reasons {
            reason.truncate(reason.floor_char_boundary(MAX_REASON));
        }
        self.used.refused += 1;
        let mut shown = reasons.clone();
        if more > 0 {
            shown.push(format!("and {more} more"));
        }
        let shown = shown.join("; ");
        let last = self.used.refused >= MAX_REFUSED;
        let ending = if last { NO_MORE } else { AGAIN };
        let file = if last {
            Some(json!({"status": "exhausted", "answer": answer, "reasons": reasons}))
        } else if self.used.accepted {
            None
        } else {
            Some(json!({"status": "refused", "answer": answer, "reasons": reasons}))
        };
        Ok(Call {
            result: error_text(&format!(
                "The answer does not match the schema: {shown}. {ending}"
            )),
            file,
        })
    }

    /// Charges `bytes` of output and the write of the counts, then writes the counts, or ends the
    /// budget when they would enter its reserve.
    fn charge(&mut self, bytes: u64) -> io::Result<()> {
        let written = self
            .used
            .written
            .saturating_add(COUNTS_CHARGE)
            .saturating_add(bytes);
        if self.limits.written.saturating_sub(written) < RESERVE {
            return self.spend(SPENT);
        }
        self.used.written = written;
        self.write_used()
    }

    /// Writes `exhausted` with `reason` to the answer file and counts the whole budget spent, so
    /// a server started again ends at once, and returns the error that ends the server.
    fn spend(&mut self, reason: &str) -> io::Result<()> {
        self.used.written = self.limits.written;
        self.write_used()?;
        let record = json!({"status": "exhausted", "answer": null, "reasons": [reason]});
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        write_atomic_unsynced(self.answer, &bytes, 0o600).map_err(io::Error::other)?;
        Err(io::Error::other(reason.to_owned()))
    }

    fn write_used(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.used).map_err(io::Error::other)?;
        write_atomic_unsynced(&self.used_path, &bytes, 0o600).map_err(io::Error::other)
    }
}

/// The result of `initialize`: the client's protocol version when the server knows it, else
/// the newest.
fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = VERSIONS
        .iter()
        .find(|known| Some(**known) == asked)
        .unwrap_or(&VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "pandra-answer", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// A call's result of one text.
fn text(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

/// A call's error result of one text, which tells the agent the call failed.
fn error_text(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}
