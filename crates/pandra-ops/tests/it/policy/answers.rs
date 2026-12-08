//! The answers of a run's owner: a forged destination is refused, a policy past one control
//! message is cut and counted, and a request ID is bounded so that the part never cut stays
//! bounded too.

use pandra_ops::{ControlClient, ControlError, policy_ls_in};
use pandra_state::DiskPolicy;
use pandra_test_support::{DnsAnswer, GuestNet, TempDir};
use tokio::io::AsyncWriteExt as _;

use super::{allow, disk_policy, fixture, go, list, owner_of, served};
use crate::common::runs::RunFixture;
use crate::common::vm::vm_request;

/// A name of 253 bytes, the longest a destination takes, starting with `prefix` and `index`.
fn long_name(prefix: char, index: usize) -> String {
    let first = format!("{prefix}{index:04}{}", "a".repeat(58));
    [first, "b".repeat(63), "c".repeat(63), "d".repeat(61)].join(".")
}

/// The configuration of a run that adds 1,024 destinations of 253-byte names through `[policy]`.
fn many_configured() -> String {
    let hosts: Vec<String> = (0..1024)
        .map(|index| format!("\"{}\"", long_name('k', index)))
        .collect();
    format!("[policy]\nallow-hosts = [{}]\n", hosts.join(", "))
}

/// The refusals the guest causes: lookups of 1,000 names of 253 bytes.
async fn refuse_many(net: &GuestNet) {
    for index in 0..1000 {
        assert_eq!(
            net.resolve(&long_name('r', index)).await,
            DnsAnswer::NoSuchName,
            "refusal {index}"
        );
    }
}

/// The length of the answer of the owner at `socket` to the request `line`, after `hello`, and
/// the answer.
async fn raw_answer(socket: &std::path::Path, line: &str) -> (usize, serde_json::Value) {
    use tokio::io::AsyncBufReadExt as _;
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .expect("connect");
    let (read, mut write) = stream.into_split();
    let mut read = tokio::io::BufReader::new(read);
    let mut answer = Vec::new();
    let hello = r#"{"jsonrpc":"2.0","id":0,"method":"hello","params":{"protocol":{"min":1,"max":1},"pandra_version":"0.0.0"}}"#;
    for request in [hello, line] {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("write");
        answer.clear();
        read.read_until(b'\n', &mut answer).await.expect("read");
    }
    let value = serde_json::from_slice(&answer).expect("an answer");
    (answer.len() - 1, value)
}

/// The owner's answer to `line` sent as the first message of a connection, without `hello`.
async fn first_answer(socket: &std::path::Path, line: &str) -> serde_json::Value {
    use tokio::io::AsyncBufReadExt as _;
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .expect("connect");
    let (read, mut write) = stream.into_split();
    write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .expect("write");
    let mut answer = Vec::new();
    tokio::io::BufReader::new(read)
        .read_until(b'\n', &mut answer)
        .await
        .expect("read");
    serde_json::from_slice(&answer).expect("an answer")
}

/// An answer past one control message leaves out refused destinations first and counts them,
/// and a change is made whatever its answer keeps. A string request ID of 128 bytes is echoed in
/// an answer that still fits, and one of 129 is refused before anything is applied, by every
/// policy method, when the request does not parse, and before `hello`.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one run at the bounds, then each request checked"
)]
async fn refusals_past_one_message_are_cut() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, &many_configured()).await;
    let approved: Vec<String> = (0..999).map(|index| long_name('p', index)).collect();
    let one_more = long_name('p', 999);
    let drive = async {
        let session = served(&f).await;
        let shown: Vec<&str> = approved.iter().map(String::as_str).collect();
        allow(&f, &session, &shown).await.expect("999 allowed");
        refuse_many(&net).await;
        let listed = list(&f, &session).await;
        let (run, socket) = owner_of(&f, &session);
        let at_bound = format!(
            r#"{{"jsonrpc":"2.0","id":"{}","method":"policy","params":{{"run_id":"{run}"}}}}"#,
            "\\u0001".repeat(128)
        );
        let at_bound = raw_answer(&socket, &at_bound).await;
        let past: Vec<(usize, serde_json::Value)> = {
            let mut answers = Vec::new();
            for request in [
                format!(
                    r#"{{"jsonrpc":"2.0","id":"{}","method":"allow_hosts","params":{{"run_id":"{run}","destinations":["example.test"]}}}}"#,
                    "x".repeat(129)
                ),
                format!(
                    r#"{{"jsonrpc":"2.0","id":"{}","method":"policy","params":{{"run_id":"{run}"}}}}"#,
                    "x".repeat(129)
                ),
                format!(
                    r#"{{"jsonrpc":"2.0","id":"{}","method":"set_network","params":{{"run_id":"{run}","preset":"open"}}}}"#,
                    "x".repeat(129)
                ),
                // A request that does not parse is not echoed either.
                format!(
                    r#"{{"jsonrpc":"2.0","id":"{}","method":"policy","params":{{}}}}"#,
                    "x".repeat(500_000)
                ),
            ] {
                answers.push(raw_answer(&socket, &request).await);
            }
            // Before `hello` too.
            let first = format!(
                r#"{{"jsonrpc":"2.0","id":"{}","method":"policy","params":{{"run_id":"{run}"}}}}"#,
                "x".repeat(129)
            );
            answers.push((0, first_answer(&socket, &first).await));
            answers
        };
        // A `hello` echoes its ID when its answer fits one message, and is refused otherwise.
        let hello = |id: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":"{id}","method":"hello","params":{{"protocol":{{"min":1,"max":1}},"pandra_version":"0.0.0"}}}}"#
            )
        };
        let hellos = (
            first_answer(&socket, &hello(&"x".repeat(129))).await,
            first_answer(&socket, &hello(&"x".repeat(1_048_460))).await,
        );
        let preset = list(&f, &session)
            .await
            .expect("listed")
            .network
            .map(|network| network.preset);
        let still_refused = net.resolve("example.test").await;
        let changed = allow(&f, &session, &[&one_more]).await;
        let looked_up = net.resolve(&one_more).await;
        let kept = disk_policy(&f, &session);
        go(&f);
        (
            listed,
            at_bound,
            past,
            (preset, still_refused, hellos),
            changed,
            looked_up,
            kept,
        )
    };

    let (
        outcome,
        (
            listed,
            at_bound,
            past,
            (preset, still_refused, (echoed, too_long)),
            changed,
            looked_up,
            kept,
        ),
    ) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    // The change came after one more refusal, of `example.test`.
    for (row, document, refusals) in [("listed", listed, 1000), ("changed", changed, 1001)] {
        let document = document.expect(row);
        let network = document.network.as_ref().expect("a network");
        assert_eq!(document.destinations_beyond_limit, 0, "{row}");
        assert!(network.destinations.len() >= 1024 + 999, "{row}");
        let refused = &document.refused;
        assert!(refused.destinations.len() < 1000, "{row}");
        assert_eq!(
            u64::try_from(refused.destinations.len()).expect("a count")
                + refused.refused_beyond_limit,
            refusals,
            "{row}"
        );
    }
    assert_eq!(echoed["id"], "x".repeat(129));
    assert!(echoed["result"]["methods"].is_array(), "{echoed}");
    assert_eq!(too_long["id"], serde_json::Value::Null);
    assert_eq!(
        too_long["error"]["data"]["code"], "invalid_request",
        "{too_long}"
    );
    let (length, answer) = at_bound;
    assert!(
        length <= pandra_protocol::MAX_CONTROL_MESSAGE_BYTES,
        "{length}"
    );
    assert_eq!(answer["id"], "\u{1}".repeat(128));
    assert!(answer["result"]["refused"]["refused_beyond_limit"].as_u64() > Some(0));
    assert_eq!(past.len(), 5);
    for (_, answer) in past {
        assert_eq!(answer["id"], serde_json::Value::Null, "{answer}");
        assert_eq!(
            answer["error"]["data"]["code"], "invalid_request",
            "{answer}"
        );
    }
    assert_eq!(preset, Some(pandra_protocol::NetworkPreset::Minimal));
    assert_eq!(still_refused, DnsAnswer::NoSuchName);
    assert_ne!(looked_up, DnsAnswer::NoSuchName, "the change was made");
    assert_eq!(kept.allowed_hosts.len(), 1000);
    assert!(!kept.allowed_hosts.contains("example.test:443"));
}

/// A configuration file at a path of 900 bytes under `f`'s directory, holding `f`'s configuration
/// and `extra`.
fn long_config(f: &RunFixture, extra: &str) -> std::path::PathBuf {
    let short = f
        .options()
        .config_file
        .expect("the fixture's configuration");
    let text = std::fs::read_to_string(&short).expect("the configuration");
    let mut dir = f.temp.path().to_path_buf();
    let name = "config.toml";
    loop {
        let left = 900 - dir.as_os_str().len() - 1 - name.len();
        if left == 0 {
            break;
        }
        // Each component is at most 200 bytes, and the last one ends the 900.
        let component = if left > 201 { 200 } else { left - 1 };
        dir.push("p".repeat(component.max(1)));
        if left <= 201 {
            break;
        }
    }
    std::fs::create_dir_all(&dir).expect("the long directory");
    let file = dir.join(name);
    std::fs::write(&file, format!("{text}\n{extra}")).expect("the long configuration");
    file
}

/// When the network's destinations alone pass one control message, they are cut from the end
/// and counted, and no refusal is listed.
#[tokio::test]
async fn destinations_past_one_message_are_cut() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let file = long_config(&f, &many_configured());
    assert_eq!(file.as_os_str().len(), 900);
    let cx = f.context_with(
        pandra_ops::ContextOptions {
            config_file: Some(file),
            ..f.options()
        },
        &[],
    );
    let drive = async {
        let session = served(&f).await;
        // A short refusal fits the bytes the cut destinations leave, and is still left out.
        assert_eq!(net.resolve("s.test").await, DnsAnswer::NoSuchName);
        refuse_many(&net).await;
        let listed = policy_ls_in(&cx, &session.to_string(), f.temp.path()).await;
        go(&f);
        listed
    };

    let (outcome, listed) = tokio::join!(f.run_in(&cx, vm_request()), drive);

    f.assert_ok(&outcome);
    let document = listed.expect("listed");
    assert!(document.destinations_beyond_limit > 0);
    assert_eq!(
        (
            document.refused.destinations.len(),
            document.refused.refused_beyond_limit
        ),
        (0, 1001)
    );
}

/// The owner parses each destination a request on its socket names, whoever sent it.
#[tokio::test]
async fn a_forged_request_is_refused() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let drive = async {
        let session = served(&f).await;
        let (run, socket) = owner_of(&f, &session);
        let mut client = ControlClient::connect(&socket).await.expect("connect");
        let forged = client.allow_hosts(&run, &["*".to_owned()]).await;
        let lookup = net.resolve("anything.example.test").await;
        let kept = disk_policy(&f, &session);
        go(&f);
        (forged, lookup, kept)
    };

    let (outcome, (forged, lookup, kept)) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    let Err(ControlError::Protocol(message)) = forged else {
        panic!("refused as invalid: {forged:?}");
    };
    assert!(message.contains("invalid destination"), "{message}");
    assert_eq!(lookup, DnsAnswer::NoSuchName);
    assert_eq!(kept, DiskPolicy::default());
}
