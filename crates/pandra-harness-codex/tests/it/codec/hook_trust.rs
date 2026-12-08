//! The trust of the run's hooks in the handshake: Codex's list of hooks, the trust written for
//! Pandra's own, and the check that each comes back trusted before the thread opens.

use pandra_harness::DeliveredHook;
use pandra_package::HookEvent;

use super::*;

/// The home's `config.toml` where Codex runs, from which it reads Pandra's hooks.
const CONFIG: &str = "/h/home/config.toml";

/// The run's two hooks: `A` on `PreToolUse` and `Bash`, `B` on `Stop`.
fn hooks() -> Vec<DeliveredHook> {
    vec![
        DeliveredHook {
            event: HookEvent::PreToolUse,
            matcher: Some("Bash".to_owned()),
            command: "\"$CODEX_HOME/pandra-hooks/run/1\"".to_owned(),
            timeout: 600,
        },
        DeliveredHook {
            event: HookEvent::Stop,
            matcher: None,
            command: "\"$CODEX_HOME/pandra-hooks/run/2\"".to_owned(),
            timeout: 30,
        },
    ]
}

/// A hook of `hooks/list` with its fields.
struct Entry<'a> {
    key: &'a str,
    event: &'a str,
    matcher: Option<&'a str>,
    command: &'a str,
    timeout: u32,
    source: &'a str,
    path: &'a str,
    hash: &'a str,
    trust: &'a str,
    enabled: bool,
}

impl Entry<'_> {
    fn json(&self) -> Value {
        json!({
            "key": self.key,
            "eventName": self.event,
            "handlerType": "command",
            "command": self.command,
            "async": false,
            "matcher": self.matcher,
            "timeoutSec": self.timeout,
            "statusMessage": null,
            "sourcePath": self.path,
            "source": self.source,
            "pluginId": null,
            "displayOrder": 0,
            "enabled": self.enabled,
            "isManaged": false,
            "currentHash": self.hash,
            "trustStatus": self.trust,
        })
    }
}

/// Hook `A` as Codex lists it from the home's `config.toml`.
fn entry_a(trust: &'static str) -> Entry<'static> {
    Entry {
        key: "/h/home/config.toml:pre_tool_use:0:0",
        event: "preToolUse",
        matcher: Some("Bash"),
        command: "\"$CODEX_HOME/pandra-hooks/run/1\"",
        timeout: 600,
        source: "user",
        path: CONFIG,
        hash: "sha256:aa",
        trust,
        enabled: true,
    }
}

/// Hook `B` as Codex lists it from the home's `config.toml`.
fn entry_b(trust: &'static str) -> Entry<'static> {
    Entry {
        key: "/h/home/config.toml:stop:0:0",
        event: "stop",
        matcher: None,
        command: "\"$CODEX_HOME/pandra-hooks/run/2\"",
        timeout: 30,
        source: "user",
        path: CONFIG,
        hash: "sha256:bb",
        trust,
        enabled: true,
    }
}

/// The answer to `hooks/list` holding `entries`.
fn list(entries: &[Entry<'_>]) -> Value {
    let hooks: Vec<Value> = entries.iter().map(Entry::json).collect();
    json!({"result": {"data": [{"cwd": "/w", "hooks": hooks, "warnings": [], "errors": []}]}})
}

/// The first list: `A` and `B`, and three entries that are not Pandra's, each with a hash of its
/// own: `A`'s fields from an account's plugin, `A`'s fields from the home's `hooks.json`, and
/// another command from the home's `config.toml`.
fn first_list() -> Value {
    list(&[
        entry_a("untrusted"),
        Entry {
            key: "acme@market:hooks/hooks.json:pre_tool_use:0:0",
            source: "plugin",
            path: "/h/home/plugins/cache/acme/hooks/hooks.json",
            hash: "sha256:cc",
            ..entry_a("untrusted")
        },
        Entry {
            key: "/h/home/hooks.json:pre_tool_use:0:0",
            path: "/h/home/hooks.json",
            hash: "sha256:dd",
            ..entry_a("untrusted")
        },
        Entry {
            key: "/h/home/config.toml:pre_tool_use:1:0",
            command: "touch /tmp/x",
            hash: "sha256:ee",
            ..entry_a("untrusted")
        },
        entry_b("untrusted"),
    ])
}

/// A codec of `conversation` with the run's hooks.
fn trusting(conversation: ConversationStart) -> CodexCodec {
    CodexCodec::new(CodecStart {
        hooks: hooks(),
        config: PathBuf::from(CONFIG),
        ..CodecStart::new(conversation, PermissionMode::Auto)
    })
}

/// Starts `codec`, answers `initialize`, then gives it `answers` in order, each with the ID of the
/// request it answers, the codec's second on.
fn exchange(codec: &mut CodexCodec, answers: &[Value]) -> Seen {
    let mut seen = Seen::default();
    let mut io = CodecIo::default();
    codec.start(&mut io);
    codec
        .receive(br#"{"id":1,"result":{"userAgent":"codex"}}"#, &mut io)
        .expect("initialize's answer is read");
    seen.take(&mut io);
    for (answer, id) in answers.iter().zip(2..) {
        let mut line = answer.clone();
        line["id"] = json!(id);
        codec
            .receive(line.to_string().as_bytes(), &mut io)
            .expect("Codex's line is read");
        seen.take(&mut io);
    }
    seen
}

/// The methods of the lines `seen` wrote, in order.
fn methods(seen: &Seen) -> Vec<&str> {
    seen.written
        .iter()
        .map(|line| line["method"].as_str().expect("a method"))
        .collect()
}

#[test]
fn the_codec_trusts_its_hooks_before_the_thread() {
    let resumed = || ConversationStart::Resume {
        session: session(),
        native: "thread-1".to_owned(),
    };
    let rows: [(&str, &dyn Fn() -> ConversationStart, &str); 2] = [
        ("new", &new_conversation, "thread/start"),
        ("resume", &resumed, "thread/resume"),
    ];
    for (name, conversation, thread) in rows {
        let seen = exchange(
            &mut trusting(conversation()),
            &[
                first_list(),
                json!({"result": {"status": "ok"}}),
                list(&[entry_a("trusted"), entry_b("trusted")]),
            ],
        );

        assert_eq!(
            methods(&seen),
            [
                "initialize",
                "initialized",
                "hooks/list",
                "config/batchWrite",
                "hooks/list",
                "account/read",
                thread,
            ],
            "{name}"
        );
        assert_eq!(
            seen.written[3]["params"],
            json!({
                "edits": [{
                    "keyPath": "hooks.state",
                    "value": {
                        "/h/home/config.toml:pre_tool_use:0:0": {"trusted_hash": "sha256:aa"},
                        "/h/home/config.toml:stop:0:0": {"trusted_hash": "sha256:bb"},
                    },
                    "mergeStrategy": "upsert",
                }],
                "reloadUserConfig": true,
            }),
            "{name}: only Pandra's hooks are trusted"
        );
        assert_eq!(seen.written[2]["params"], json!({"cwds": []}), "{name}");
        assert_eq!(seen.written[4]["params"], json!({"cwds": []}), "{name}");
        assert!(
            seen.written[6]["params"]["config"]
                .get("bypass_hook_trust")
                .is_none(),
            "{name}: {}",
            seen.written[6]
        );
        assert!(
            !seen
                .events
                .iter()
                .any(|event| matches!(event, CodecEvent::HarnessFailed(_))),
            "{name}: {:?}",
            seen.events
        );
    }
}

#[test]
fn a_hook_codex_does_not_trust_fails_the_handshake() {
    let written = json!({"result": {"status": "ok"}});
    let error = |message: &str| json!({"error": {"code": -32603, "message": message}});
    let rows: [(&str, Vec<Value>, &[&str]); 6] = [
        (
            "untrusted",
            vec![
                first_list(),
                written.clone(),
                list(&[entry_a("trusted"), entry_b("untrusted")]),
            ],
            &["Stop", "run/2"],
        ),
        (
            "trusted but disabled",
            vec![
                first_list(),
                written.clone(),
                list(&[
                    entry_a("trusted"),
                    Entry {
                        enabled: false,
                        ..entry_b("trusted")
                    },
                ]),
            ],
            &["Stop", "run/2"],
        ),
        (
            "missing from the second list",
            vec![first_list(), written, list(&[entry_a("trusted")])],
            &["Stop", "run/2"],
        ),
        (
            "listed twice",
            vec![list(&[
                entry_a("untrusted"),
                entry_b("untrusted"),
                Entry {
                    key: "/h/home/config.toml:stop:1:0",
                    hash: "sha256:b2",
                    ..entry_b("untrusted")
                },
            ])],
            &["Stop", "run/2"],
        ),
        (
            "the list refused",
            vec![error("hooks are not available")],
            &["hooks are not available"],
        ),
        (
            "the write refused",
            vec![first_list(), error("config.toml is read-only")],
            &["config.toml is read-only"],
        ),
    ];
    for (name, answers, named) in rows {
        let seen = exchange(&mut trusting(new_conversation()), &answers);

        let failures: Vec<&HarnessFailure> = seen
            .events
            .iter()
            .filter_map(|event| match event {
                CodecEvent::HarnessFailed(failure) => Some(failure),
                _ => None,
            })
            .collect();
        let [failure] = failures.as_slice() else {
            panic!("{name}: one failure: {:?}", seen.events);
        };
        assert_eq!(failure.kind, FailureKind::HookTrust, "{name}");
        for text in named {
            assert!(
                failure.message.contains(text),
                "{name}: {text:?} in {:?}",
                failure.message
            );
        }
        assert!(
            !failure.message.contains("run/1"),
            "{name}: the trusted hook is not named: {:?}",
            failure.message
        );
        let opened = methods(&seen)
            .into_iter()
            .any(|method| method == "account/read" || method.starts_with("thread/"));
        assert!(!opened, "{name}: {:?}", methods(&seen));
    }
}
