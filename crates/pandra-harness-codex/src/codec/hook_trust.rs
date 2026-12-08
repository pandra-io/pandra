//! Trusting the agent's hooks before the conversation starts: Codex runs a hook only once its
//! hash is recorded as trusted under its key in `hooks.state`, so Pandra asks the app server for
//! the hooks it found (`hooks/list`), writes the `currentHash` of each of its own as its
//! `trusted_hash` (`config/batchWrite`, as Codex's terminal interface writes the hooks a user
//! trusts in `write_hook_trusts` of `codex-rs/tui/src/hooks_rpc.rs`), and lists them again, so
//! each must come back enabled and trusted. Codex 0.167.0 and 0.173.0 answered this exchange as
//! the tests record it.
//!
//! Pandra's hooks are the entries read from the home's `config.toml`, which only Codex's user layer
//! reads, whose event, matcher, command, and timeout are those Pandra wrote, one entry per hook:
//! an entry of the account's plugins, of the home's `hooks.json`, or of the system layer comes
//! from another file and is never trusted here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pandra_harness::{
    Codec, CodecError, CodecEvent, CodecIo, DeliveredHook, EffortReport, FailureKind,
    HarnessFailure, HarnessReport, LoginReport, ModeReport, ProtocolError, RequestAnswer,
    RequestId, SubmissionId, Voice,
};
use pandra_package::HookEvent;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{CodexCodec, Waiting, initialize_params};
use crate::protocol::{Incoming, RpcError};

/// Codex's `eventName` for each event in `hooks/list`.
const fn event_name(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "sessionStart",
        HookEvent::UserPromptSubmit => "userPromptSubmit",
        HookEvent::PreToolUse => "preToolUse",
        HookEvent::PostToolUse => "postToolUse",
        HookEvent::Stop => "stop",
    }
}

/// The answer to `hooks/list`: the hooks of each working directory.
#[derive(Deserialize)]
struct HookList {
    data: Vec<DirHooks>,
}

/// The hooks of one working directory.
#[derive(Deserialize)]
struct DirHooks {
    hooks: Vec<ListedHook>,
}

/// A hook as `hooks/list` reports it (`HookMetadata` in Codex's app server protocol).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedHook {
    key: String,
    event_name: String,
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    timeout_sec: Option<u64>,
    #[serde(default)]
    source_path: Option<PathBuf>,
    current_hash: String,
    trust_status: String,
    enabled: bool,
}

/// What the exchange does next.
#[derive(Debug)]
pub(crate) enum TrustStep {
    /// Sends the request `method` with `params`, whose answer goes to the exchange.
    Send {
        /// The request's method.
        method: &'static str,
        /// Its parameters.
        params: Value,
    },
    /// Codex trusts every hook.
    Trusted,
    /// The exchange failed.
    Failed(HarnessFailure),
}

/// Which answer the exchange waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The first `hooks/list`.
    Listing,
    /// `config/batchWrite`.
    Writing,
    /// The second `hooks/list`.
    Checking,
}

/// The exchange that trusts the delivered hooks, without I/O.
#[derive(Debug)]
pub(crate) struct TrustExchange {
    hooks: Vec<DeliveredHook>,
    /// The home's `config.toml` where Codex runs, the source of Pandra's hooks.
    config: PathBuf,
    stage: Stage,
}

impl TrustExchange {
    /// The exchange for `hooks`, which Codex reads from `config`.
    pub(crate) fn new(hooks: Vec<DeliveredHook>, config: PathBuf) -> TrustExchange {
        TrustExchange {
            hooks,
            config,
            stage: Stage::Listing,
        }
    }

    /// The parameters of `hooks/list`: no directory, so Codex lists the hooks of its own working
    /// directory, which a thread without one takes too.
    pub(crate) fn list_request() -> Value {
        json!({ "cwds": [] })
    }

    /// Reads the answer to the exchange's last request and says what comes next.
    pub(crate) fn on_answer(&mut self, answer: Result<Value, RpcError>) -> TrustStep {
        let result = match answer {
            Ok(result) => result,
            Err(error) => return TrustStep::Failed(trust_failure(error.message)),
        };
        match self.stage {
            Stage::Listing => match self.ours(result) {
                Ok(entries) => {
                    let state: Map<String, Value> = entries
                        .into_iter()
                        .map(|(_, entry)| {
                            (entry.key, json!({ "trusted_hash": entry.current_hash }))
                        })
                        .collect();
                    self.stage = Stage::Writing;
                    TrustStep::Send {
                        method: "config/batchWrite",
                        params: json!({
                            "edits": [{
                                "keyPath": "hooks.state",
                                "value": state,
                                "mergeStrategy": "upsert",
                            }],
                            "reloadUserConfig": true,
                        }),
                    }
                }
                Err(failure) => TrustStep::Failed(failure),
            },
            Stage::Writing => {
                self.stage = Stage::Checking;
                TrustStep::Send {
                    method: "hooks/list",
                    params: Self::list_request(),
                }
            }
            Stage::Checking => match self.ours(result) {
                Ok(entries) => {
                    let untrusted: Vec<&DeliveredHook> = entries
                        .iter()
                        .filter(|(_, entry)| !(entry.enabled && entry.trust_status == "trusted"))
                        .map(|(hook, _)| *hook)
                        .collect();
                    if untrusted.is_empty() {
                        TrustStep::Trusted
                    } else {
                        TrustStep::Failed(trust_failure(format!(
                            "Codex does not run {} without trusting {}",
                            hook_names(&untrusted),
                            if untrusted.len() == 1 { "it" } else { "them" }
                        )))
                    }
                }
                Err(failure) => TrustStep::Failed(failure),
            },
        }
    }

    /// Each delivered hook with its one entry in the list `result`.
    ///
    /// # Errors
    ///
    /// A failure when the list cannot be read, or when a hook has no entry or more than one.
    fn ours(&self, result: Value) -> Result<Vec<(&DeliveredHook, ListedHook)>, HarnessFailure> {
        let list: HookList = serde_json::from_value(result).map_err(|error| {
            trust_failure(format!("Codex's list of hooks is unreadable: {error}"))
        })?;
        let by_command: BTreeMap<&str, (usize, &DeliveredHook)> = self
            .hooks
            .iter()
            .enumerate()
            .map(|(index, hook)| (hook.command.as_str(), (index, hook)))
            .collect();
        let mut found: Vec<Vec<ListedHook>> = self.hooks.iter().map(|_| Vec::new()).collect();
        for entry in list.data.into_iter().flat_map(|dir| dir.hooks) {
            let Some(&(index, hook)) = entry.command.as_deref().and_then(|c| by_command.get(c))
            else {
                continue;
            };
            if is_entry_of(hook, &entry, &self.config) {
                found[index].push(entry);
            }
        }
        let missing: Vec<&DeliveredHook> = self
            .hooks
            .iter()
            .zip(&found)
            .filter(|(_, entries)| entries.len() != 1)
            .map(|(hook, _)| hook)
            .collect();
        if !missing.is_empty() {
            return Err(trust_failure(format!(
                "Codex does not list {} once as Pandra wrote {}",
                hook_names(&missing),
                if missing.len() == 1 { "it" } else { "them" }
            )));
        }
        Ok(self
            .hooks
            .iter()
            .zip(found)
            .filter_map(|(hook, mut entries)| entries.pop().map(|entry| (hook, entry)))
            .collect())
    }
}

/// Whether `entry` is `hook` as Pandra wrote it in `config`.
fn is_entry_of(hook: &DeliveredHook, entry: &ListedHook, config: &Path) -> bool {
    entry.source_path.as_deref() == Some(config)
        && entry.event_name == event_name(hook.event)
        && entry.matcher == hook.matcher
        && entry.timeout_sec == Some(u64::from(hook.timeout))
}

/// The hooks by event and command, for a message.
fn hook_names(hooks: &[&DeliveredHook]) -> String {
    let names: Vec<String> = hooks
        .iter()
        .map(|hook| format!("the {} hook {}", hook.event.as_str(), hook.command))
        .collect();
    names.join(", ")
}

/// A failure to trust the hooks, with `message`.
fn trust_failure(message: String) -> HarnessFailure {
    HarnessFailure {
        kind: FailureKind::HookTrust,
        message,
    }
}

impl CodexCodec {
    /// Writes what follows the answer to `initialize`: `initialized`, then the hooks' trust when
    /// the run has hooks, or else what opens the thread.
    pub(super) fn initialized(&mut self, io: &mut CodecIo) {
        io.send_json(&json!({ "method": "initialized" }));
        if self.trust.is_some() {
            self.request(
                "hooks/list",
                &TrustExchange::list_request(),
                Waiting::Trust,
                io,
            );
        } else {
            self.open_thread(io);
        }
    }

    /// Reads the answer to a request of the hooks' trust: the next request, the thread once Codex
    /// trusts every hook, or the end of the handshake with the failure.
    pub(super) fn on_trust(&mut self, outcome: Result<Value, RpcError>, io: &mut CodecIo) {
        let trust = self
            .trust
            .as_mut()
            .expect("a trust request has its exchange");
        match trust.on_answer(outcome) {
            TrustStep::Send { method, params } => {
                self.request(method, &params, Waiting::Trust, io);
            }
            TrustStep::Trusted => {
                self.trust = None;
                self.open_thread(io);
            }
            TrustStep::Failed(failure) => {
                self.handshake = None;
                io.emit(CodecEvent::HarnessFailed(failure));
            }
        }
    }
}

/// A codec that only trusts the hooks: it sends `initialize`, runs the exchange, and reports the
/// harness ready once Codex trusts every hook, opening no thread.
#[derive(Debug)]
pub(crate) struct HookTrustCodec {
    exchange: TrustExchange,
    /// The ID of the request whose answer the codec waits for.
    waiting: u64,
    /// Whether that request is `initialize`.
    initializing: bool,
}

impl HookTrustCodec {
    /// The codec for `exchange`.
    pub(crate) fn new(exchange: TrustExchange) -> HookTrustCodec {
        HookTrustCodec {
            exchange,
            waiting: 0,
            initializing: true,
        }
    }

    fn request(&mut self, method: &str, params: &Value, io: &mut CodecIo) {
        self.waiting += 1;
        io.send_json(&json!({ "id": self.waiting, "method": method, "params": params }));
    }
}

impl Codec for HookTrustCodec {
    fn start(&mut self, io: &mut CodecIo) {
        self.request("initialize", &initialize_params(), io);
    }

    fn receive(&mut self, line: &[u8], io: &mut CodecIo) -> Result<(), ProtocolError> {
        let incoming = Incoming::parse(line).map_err(|reason| ProtocolError::bounded(&reason))?;
        let Incoming::Response { id, outcome } = incoming else {
            return Ok(());
        };
        if id.as_u64() != Some(self.waiting) {
            return Ok(());
        }
        if self.initializing {
            self.initializing = false;
            match outcome {
                Ok(_) => {
                    io.send_json(&json!({ "method": "initialized" }));
                    self.request("hooks/list", &TrustExchange::list_request(), io);
                }
                Err(error) => io.emit(CodecEvent::HarnessFailed(trust_failure(error.message))),
            }
            return Ok(());
        }
        match self.exchange.on_answer(outcome) {
            TrustStep::Send { method, params } => self.request(method, &params, io),
            TrustStep::Trusted => io.emit(CodecEvent::Ready(HarnessReport {
                permission_mode: ModeReport::NotApplicable,
                login: LoginReport::Unknown,
                model: None,
                effort: EffortReport::NotRequested,
                commands: Vec::new(),
            })),
            TrustStep::Failed(failure) => io.emit(CodecEvent::HarnessFailed(failure)),
        }
        Ok(())
    }

    fn submit(
        &mut self,
        _submission: &SubmissionId,
        _prompt: &str,
        _io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }

    fn can_steer(&self) -> bool {
        false
    }

    fn steer(
        &mut self,
        _submission: &SubmissionId,
        _text: &str,
        _voice: Voice,
        _io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }

    fn interrupt(&mut self, _io: &mut CodecIo) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }

    fn answer(
        &mut self,
        _request: &RequestId,
        _answer: RequestAnswer,
        _io: &mut CodecIo,
    ) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }

    fn query_servers(&mut self, _io: &mut CodecIo) -> Result<(), CodecError> {
        Err(CodecError::OutOfOrder)
    }
}
