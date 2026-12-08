//! Shell completion through the protocol the bash script speaks: the shell runs
//! `PANDRA_COMPLETE=bash pandra -- <words>` with the index of the word being completed, and the
//! binary prints the candidates separated by the separator it is given.

use std::fs;

use pandra_test_support::Scenario;

use crate::common::text;
use crate::runs::RunFixture;

/// The separator the bash script asks for.
const IFS: &str = "\u{b}";

/// The candidates for the last of `words`, as the bash script asks for them in `fixture`'s
/// project.
fn complete(fixture: &RunFixture, words: &[&str]) -> Vec<String> {
    let index = words.len().to_string();
    let mut args = vec!["--", "pandra"];
    args.extend_from_slice(words);
    let out = fixture.pandra_with(
        args,
        &[
            ("PANDRA_COMPLETE", "bash"),
            ("_CLAP_COMPLETE_INDEX", &index),
            ("_CLAP_IFS", IFS),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    text(&out.stdout)
        .split(IFS)
        .filter(|candidate| !candidate.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn sessions_are_offered_by_name_and_short_id() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    for name in [&["--name", "review"][..], &[]] {
        let mut args = vec!["run", ".", "--prompt", "x"];
        args.extend_from_slice(name);
        let out = fixture.pandra(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let mut short_ids: Vec<String> = fixture
        .sessions()
        .iter()
        .map(|session| session["session_id"].as_str().expect("an ID")[..12].to_owned())
        .collect();
    short_ids.push("review".to_owned());
    short_ids.sort();

    // An optional argument's position offers the options too.
    let mut offered: Vec<String> = complete(&fixture, &["resume", ""])
        .into_iter()
        .filter(|candidate| !candidate.starts_with('-'))
        .collect();
    offered.sort();
    assert_eq!(offered, short_ids);
}

#[test]
fn local_names_are_offered_for_a_reference() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["build"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    assert_eq!(complete(&fixture, &["run", "rev"]), ["reviewer"]);
}

#[test]
fn a_path_that_is_not_one_inert_word_is_not_offered() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    for name in ["good", "bad\u{1b}[2J", "semi;touch x", "star*"] {
        fs::create_dir(fixture.project.join(name)).expect("create a directory");
    }

    assert_eq!(complete(&fixture, &["run", "./g"]), ["./good/"]);
    for word in ["./b", "./se", "./st"] {
        assert_eq!(
            complete(&fixture, &["run", word]),
            Vec::<String>::new(),
            "{word}"
        );
    }
    assert_eq!(
        complete(&fixture, &["run", "x", "--workspace", "./b"]),
        Vec::<String>::new()
    );
    // A path from the home directory, as the user typed it.
    let home = fixture.sandbox.root.path().join("home");
    fs::create_dir(home.join("projtwo")).expect("create a directory");
    assert_eq!(
        complete(&fixture, &["run", "x", "--workspace", "~/proj"]),
        ["~/projtwo/"]
    );
}

/// Writes the reference record of the OCI repository `key` with the installed reference `installed`
/// of a package whose manifest `name` is `name`, and `pins`, as a pull and a guild lock write it.
/// `file` is the SHA-256 of `oci:<key>`, the record's file name.
fn plant_record(
    fixture: &RunFixture,
    file: &str,
    key: &str,
    installed: &str,
    name: &str,
    pins: &[&str],
) {
    let digest = format!("sha256:{}", "a".repeat(64));
    let pins: Vec<serde_json::Value> = pins
        .iter()
        .map(|pin| serde_json::json!({"lockfile": "/w/pandra.lock", "key": pin, "digest": digest}))
        .collect();
    let record = serde_json::json!({
        "version": 1,
        "identity": {"kind": "oci", "key": key},
        "installed": {"key": installed, "digest": digest},
        "pins": pins,
        "packages": {
            digest.as_str(): {
                "name": name,
                "commit": null,
                "fetched_at": "2026-11-12T09:00:00Z",
                "registry_names": {},
            },
        },
    });
    let references = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/store/references");
    fs::create_dir_all(&references).expect("create the references");
    fs::write(references.join(format!("{file}.json")), record.to_string())
        .expect("write the record");
}

#[test]
fn installed_references_are_offered_unless_unsafe() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    // A pin of a lockfile is not installed, and keys a planted record could hold are not one inert
    // word.
    plant_record(
        &fixture,
        "9fda84caa67bcbcebc2e5508b8c7f2c0f15abe64c4c94e1adae03ab48ec81494",
        "ghcr.io/acme/x",
        "tag:1.0",
        "x",
        &["tag:2"],
    );
    plant_record(
        &fixture,
        "95e12fed1206ea137980b63a8d6764628091834ff0896b8253197bab7cecfebf",
        "ghcr.io/acme/y",
        "tag:2;touch x",
        "y",
        &[],
    );
    plant_record(
        &fixture,
        "bc7f54d4fd4bf92f1239a2665ac016f586c04f83b379325d78ac9dd572c32329",
        "ghcr.io/acme/z",
        "tag:3\u{1b}[2J",
        "z",
        &[],
    );

    assert_eq!(complete(&fixture, &["run", "ghcr"]), ["ghcr.io/acme/x:1.0"]);
}

#[test]
fn short_names_are_offered_when_unique() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    plant_record(
        &fixture,
        "a4771d4ea60c89fbaff9a1abad18f7fa6e0d92170bcf012b29bb04089a45a489",
        "ghcr.io/acme/reviewer",
        "tag:1.0",
        "reviewer",
        &[],
    );
    plant_record(
        &fixture,
        "d369559bf98995688ff9a460afceca2e94462734bac417fbca99197dca43f38e",
        "ghcr.io/acme/writer",
        "tag:1.0",
        "writer",
        &[],
    );
    plant_record(
        &fixture,
        "5d635eeb68122210be2ad3630a5521485d1286e0ab17eac7c1c8664223953b71",
        "quay.io/acme/writer",
        "tag:1.0",
        "writer",
        &[],
    );

    assert_eq!(complete(&fixture, &["run", "r"]), ["reviewer"]);
    assert_eq!(complete(&fixture, &["run", "w"]), Vec::<String>::new());
}

#[test]
fn harnesses_and_schemas_are_offered() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));

    assert_eq!(
        complete(&fixture, &["run", "x", "--harness", ""]),
        ["claude-code", "codex", "pi", "antigravity"]
    );
    assert_eq!(
        complete(&fixture, &["schema", "agent-d"]),
        ["agent-definition"]
    );
}
