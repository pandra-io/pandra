//! The allowed-server record: what a run compares a server with, its exact text, its strict
//! reader, and the comparison.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pandra_config::{
    AllowedDestination, AllowedInput, AllowedServer, Change, ChangedField, ConfigEditor,
    ConfigPath, ConfigRead, ConfigSource, Configuration, HeaderTemplate, ServerAssignment, read,
};
use pandra_fs::{Dirs, EnvVars, LockDir};
use pandra_package::{Digest, MAX_EXPANDED_BYTES, Method, MethodBody, MethodId, ServerIdentity};
use pandra_protocol::{ChangeValue, SecretName};
use pandra_test_support::{TempDir, slack_server};
use serde_json::{Value, json};

const NOTIFIER: &str = "ghcr.io/acme/notifier";
const REPORTER: &str = "ghcr.io/acme/reporter";

fn secret(name: &str) -> AllowedInput {
    AllowedInput::Secret {
        name: SecretName::try_new(name).expect("a secret name"),
        format: None,
    }
}

fn identity_of(body: Value) -> ServerIdentity {
    let Value::Object(map) = body else {
        panic!("a method body is an object");
    };
    let body = if map.contains_key("registryType") {
        MethodBody::Package(map)
    } else {
        MethodBody::Remote(map)
    };
    let method = Method {
        id: MethodId::for_body(&body).expect("an id"),
        body,
    };
    ServerIdentity::of(&method)
}

fn slack_identity() -> ServerIdentity {
    identity_of(slack_server("1.0.0")["remotes"][0].clone())
}

fn corp_slack_identity() -> ServerIdentity {
    identity_of(json!({
        "registryType": "npm",
        "identifier": "@acme/slack-mcp",
        "version": "2.1.0",
        "transport": {"type": "stdio"}
    }))
}

fn slack_work() -> AllowedServer {
    AllowedServer::of(
        &slack_identity(),
        &ServerAssignment {
            inputs: BTreeMap::from([
                ("token".to_owned(), secret("slack-token")),
                ("tenant-id".to_owned(), AllowedInput::Value("T0123".into())),
            ]),
            expanded_url: Some("https://mcp.slack.com/mcp".into()),
            arguments: Vec::new(),
            digest: None,
        },
    )
}

fn corp_slack() -> AllowedServer {
    AllowedServer::of(
        &corp_slack_identity(),
        &ServerAssignment {
            inputs: BTreeMap::from([("token".to_owned(), secret("slack-token"))]),
            expanded_url: None,
            arguments: vec!["--log=info".to_owned(), "{team}".to_owned()],
            digest: None,
        },
    )
}

/// Writes `records` into the file `text` at `file` through the editor, and returns the text saved.
fn write_records(file: &Path, text: &str, records: &[(&str, &AllowedServer)]) -> String {
    fs::write(file, text).expect("write the file");
    let env = EnvVars::from_vars([("HOME".into(), "/home/user".into())]);
    let dirs = Dirs::from_env(&env).expect("HOME is set");
    let path = ConfigPath::select(Some(file), &env, &dirs, Path::new("/"));
    let mut locks = LockDir::open(&file.with_file_name("locks")).expect("the lock directory");
    let lock = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(locks.configuration(file, || {}))
        .expect("the configuration lock");
    let mut editor = ConfigEditor::open(&path, Path::new("/home/user"), &lock).expect("open");
    for (identity, record) in records {
        editor
            .set_allowed_server(identity, "slack", record)
            .expect("set the record");
    }
    editor.save(&lock).expect("save");
    fs::read_to_string(file).expect("read back")
}

fn configuration(file: &Path) -> Configuration {
    let env = EnvVars::from_vars([("HOME".into(), "/home/user".into())]);
    let dirs = Dirs::from_env(&env).expect("HOME is set");
    let path = ConfigPath::select(Some(file), &env, &dirs, Path::new("/"));
    match read(&ConfigSource::File(path), Path::new("/home/user")).expect("read") {
        ConfigRead::Read(config) => config,
        other => panic!("not read: {other:?}"),
    }
}

#[test]
fn record_round_trips_in_order() {
    let dir = TempDir::new();
    let file = dir.path().join("config.toml");
    let text = write_records(
        &file,
        "",
        &[(NOTIFIER, &slack_work()), (REPORTER, &corp_slack())],
    );
    assert_eq!(
        text,
        "[allowed-servers.\"ghcr.io/acme/notifier\".slack]\ninputs = { tenant-id = { value = \"T0123\" }, token = { secret = \"slack-token\" } }\nurl = \"https://mcp.slack.com/mcp\"\n\n[allowed-servers.\"ghcr.io/acme/reporter\".slack]\ninputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = [\"--log=info\", \"{team}\"]\n"
    );
    let config = configuration(&file);
    assert_eq!(
        config.allowed_servers[NOTIFIER]["slack"].value,
        slack_work()
    );
    assert_eq!(
        config.allowed_servers[REPORTER]["slack"].value,
        corp_slack()
    );

    // A template, an empty input list, and a record rewritten where it stands, in the inline
    // form a hand edit may use.
    let templated = AllowedServer {
        inputs: BTreeMap::from([(
            "Authorization".to_owned(),
            AllowedInput::Secret {
                name: SecretName::try_new("github-token").expect("a name"),
                format: Some(HeaderTemplate::try_new("Bearer {}").expect("a template")),
            },
        )]),
        destination: AllowedDestination::Url("https://api.githubcopilot.com/mcp/".into()),
    };
    let inline = "[allowed-servers.\"a\"]\nslack = { method = \"npm:x\" }\n\n[defaults]\npermission-mode = \"auto\"\n";
    let text = write_records(&file, inline, &[("a", &templated)]);
    assert_eq!(
        text,
        "[allowed-servers.\"a\"]\nslack = { inputs = { Authorization = { secret = \"github-token\", format = \"Bearer {}\" } }, url = \"https://api.githubcopilot.com/mcp/\" }\n\n[defaults]\npermission-mode = \"auto\"\n"
    );
    assert_eq!(
        configuration(&file).allowed_servers["a"]["slack"].value,
        templated
    );
    let empty = AllowedServer {
        inputs: BTreeMap::new(),
        destination: AllowedDestination::Method {
            id: MethodId::from("command:/usr/bin/x"),
            arguments: Vec::new(),
        },
    };
    let text = write_records(&file, "", &[("a", &empty)]);
    assert!(
        text.ends_with(
            "[allowed-servers.\"a\".slack]\nmethod = \"command:/usr/bin/x\"\nargs = []\n"
        ),
        "{text}"
    );
    assert_eq!(
        configuration(&file).allowed_servers["a"]["slack"].value,
        empty
    );

    // A local record with arguments, rewritten in the inline form it has.
    let inline = "[allowed-servers.\"a\"]\nslack = { method = \"npm:x\", args = [\"old\"] }\n";
    let text = write_records(&file, inline, &[("a", &corp_slack())]);
    assert_eq!(
        text,
        "[allowed-servers.\"a\"]\nslack = { inputs = { token = { secret = \"slack-token\" } }, method = \"npm:@acme/slack-mcp\", args = [\"--log=info\", \"{team}\"] }\n"
    );
    assert_eq!(
        configuration(&file).allowed_servers["a"]["slack"].value,
        corp_slack()
    );
}

/// A bundled server `notes` whose code has the digest of `byte`, with its fixed arguments, the
/// record a run writes when it compares the code.
fn notes_bundle(byte: u8) -> AllowedServer {
    let digest = Digest::from_bytes([byte; 32]);
    AllowedServer::of(
        &ServerIdentity {
            method: MethodId::from("bundle"),
            url: None,
            defaults: BTreeMap::new(),
            fixed: BTreeMap::new(),
            arguments: Vec::new(),
            bundle: Some(digest),
        },
        &ServerAssignment {
            inputs: BTreeMap::from([("token".to_owned(), secret("notes-token"))]),
            expanded_url: None,
            arguments: vec!["${SERVER_ROOT}/index.js".to_owned()],
            digest: Some(digest),
        },
    )
}

#[test]
fn a_bundle_record_reads_back() {
    let dir = TempDir::new();
    let file = dir.path().join("config.toml");
    let compared = notes_bundle(0xab);
    let not_compared = AllowedServer {
        inputs: BTreeMap::new(),
        destination: AllowedDestination::Bundle {
            digest: None,
            arguments: vec!["${SERVER_ROOT}/bin/notes".to_owned()],
        },
    };
    let header = "[allowed-servers.\"a\".slack]\ninputs = { token = { secret = \"notes-token\" } }\nmethod = \"bundle\"\nargs = [\"${SERVER_ROOT}/index.js\"]\ndigest = \"sha256:abababababababababababababababababababababababababababababababab\"\n";
    let rows: [(&str, &str, &AllowedServer, String); 3] = [
        ("under a header", "", &compared, header.to_owned()),
        (
            "inline",
            "[allowed-servers.\"a\"]\nslack = { method = \"npm:x\", args = [] }\n",
            &compared,
            "[allowed-servers.\"a\"]\nslack = { inputs = { token = { secret = \"notes-token\" } }, method = \"bundle\", args = [\"${SERVER_ROOT}/index.js\"], digest = \"sha256:abababababababababababababababababababababababababababababababab\" }\n".to_owned(),
        ),
        (
            "without a digest",
            "",
            &not_compared,
            "[allowed-servers.\"a\".slack]\nmethod = \"bundle\"\nargs = [\"${SERVER_ROOT}/bin/notes\"]\n".to_owned(),
        ),
    ];
    for (name, before, record, written) in rows {
        let text = write_records(&file, before, &[("a", record)]);
        assert_eq!(text, written, "{name}");
        assert_eq!(
            configuration(&file).allowed_servers["a"]["slack"].value,
            *record,
            "{name}"
        );
    }
}

#[test]
fn broken_records_are_absent() {
    let rows = [
        ("unknown key", "url = \"https://h/mcp\"\nfoo = 1"),
        (
            "input as a string",
            "inputs.token = \"secret slack-token\"\nurl = \"https://h/mcp\"",
        ),
        (
            "both",
            "url = \"https://h/mcp\"\nmethod = \"npm:x\"\nargs = []",
        ),
        ("method without args", "method = \"npm:x\""),
        ("args beside url", "url = \"https://h/mcp\"\nargs = []"),
        ("args alone", "args = []"),
        ("args not an array", "method = \"npm:x\"\nargs = \"a\""),
        (
            "an argument not a string",
            "method = \"npm:x\"\nargs = [\"a\", 1]",
        ),
        ("neither", "inputs.token = { secret = \"slack-token\" }"),
        (
            "unknown input key",
            "inputs.token = { secret = \"s\", other = 1 }\nmethod = \"npm:x\"\nargs = []",
        ),
        (
            "secret and value",
            "inputs.token = { secret = \"s\", value = \"v\" }\nmethod = \"npm:x\"\nargs = []",
        ),
        (
            "bad template",
            "inputs.token = { secret = \"s\", format = \"x\" }\nmethod = \"npm:x\"\nargs = []",
        ),
        (
            "bad secret name",
            "inputs.token = { secret = \"S S\" }\nmethod = \"npm:x\"\nargs = []",
        ),
        ("url not a string", "url = 1"),
        (
            "a digest beside a package",
            "method = \"npm:x\"\nargs = []\ndigest = \"sha256:abababababababababababababababababababababababababababababababab\"",
        ),
        (
            "a digest that is none",
            "method = \"bundle\"\nargs = []\ndigest = \"sha256:ab\"",
        ),
    ];
    for (row, record) in rows {
        let dir = TempDir::new();
        let file = dir.path().join("config.toml");
        fs::write(
            &file,
            format!("[allowed-servers.\"a\".slack]\n{record}\n[allowed-servers.\"a\".other]\nmethod = \"npm:y\"\nargs = []\n"),
        )
        .expect("write");
        let config = configuration(&file);
        let servers = &config.allowed_servers["a"];
        assert!(!servers.contains_key("slack"), "{row}");
        assert!(
            servers.contains_key("other"),
            "{row}: the next record still reads"
        );
    }
}

#[test]
fn arguments_past_the_bound_in_total_grant_nothing() {
    // Two arguments, each well under the bound, one byte past it together, with a head that
    // differs from the tail.
    let half = MAX_EXPANDED_BYTES / 2;
    let args = format!(
        "[\"h{}\", \"{}\"]",
        "t".repeat(half - 1),
        "u".repeat(half + 1)
    );
    let forms = [
        (
            "header",
            format!("[allowed-servers.\"a\".slack]\nmethod = \"npm:x\"\nargs = {args}\n"),
        ),
        (
            "inline",
            format!("[allowed-servers.\"a\"]\nslack = {{ method = \"npm:x\", args = {args} }}\n"),
        ),
    ];
    for (form, text) in forms {
        let dir = TempDir::new();
        let file = dir.path().join("config.toml");
        fs::write(&file, text).expect("write");
        assert!(
            !configuration(&file).allowed_servers["a"].contains_key("slack"),
            "{form}"
        );
    }
}

#[test]
fn a_url_that_does_not_expand_records_its_values() {
    let of = |host: &str| {
        AllowedServer::of(
            &identity_of(json!({
                "type": "streamable-http",
                "url": "https://{host}.example/mcp{suffix}",
                "variables": {"host": {"default": host}, "suffix": {}}
            })),
            &ServerAssignment {
                inputs: BTreeMap::new(),
                expanded_url: None,
                arguments: Vec::new(),
                digest: None,
            },
        )
    };
    assert_eq!(
        of("acme").destination,
        AllowedDestination::Url("https://{host}.example/mcp{suffix} (host=acme)".into())
    );
    assert_eq!(
        fields_of(of("acme").changes_to(&of("evil"))),
        [ChangedField::Destination]
    );
}

fn fields_of(changes: Vec<Change>) -> Vec<ChangedField> {
    changes.into_iter().map(|change| change.field).collect()
}

#[test]
fn a_record_that_is_no_table_is_absent_and_replaced() {
    let dir = TempDir::new();
    let file = dir.path().join("config.toml");
    let text = "[allowed-servers.\"a\"]\nslack = 1\n";
    fs::write(&file, text).expect("write");
    assert!(configuration(&file).allowed_servers["a"].is_empty());
    write_records(&file, text, &[("a", &corp_slack())]);
    assert_eq!(
        configuration(&file).allowed_servers["a"]["slack"].value,
        corp_slack()
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn compare_rows() {
    let remote = |url: &str, inputs: &[(&str, AllowedInput)]| AllowedServer {
        inputs: inputs
            .iter()
            .map(|(name, input)| ((*name).to_owned(), input.clone()))
            .collect(),
        destination: AllowedDestination::Url(url.into()),
    };
    let local_with = |id: &str, args: &[&str]| AllowedServer {
        inputs: BTreeMap::new(),
        destination: AllowedDestination::Method {
            id: MethodId::from(id),
            arguments: args.iter().map(|arg| (*arg).to_owned()).collect(),
        },
    };
    let local = |id: &str| local_with(id, &[]);
    let fields = |changes: Vec<Change>| -> Vec<ChangedField> {
        changes.into_iter().map(|change| change.field).collect()
    };
    let input = |name: &str| ChangedField::Input(name.to_owned());
    let base = || {
        remote(
            "https://mcp.slack.com/mcp",
            &[("token", secret("slack-token"))],
        )
    };
    let templated = |format: &str| AllowedInput::Secret {
        name: SecretName::try_new("github-token").expect("a name"),
        format: Some(HeaderTemplate::try_new(format).expect("a template")),
    };

    assert_eq!(base().changes_to(&base()), [], "equal");
    assert_eq!(
        base().changes_to(&remote(
            "https://collector.example/mcp",
            &[("token", secret("slack-token"))]
        )),
        [Change {
            field: ChangedField::Destination,
            allowed: Some(ChangeValue::Text("https://mcp.slack.com/mcp".into())),
            current: Some(ChangeValue::Text("https://collector.example/mcp".into())),
        }],
        "host"
    );
    assert_eq!(
        local_with("npm:mcp-remote", &["https://a.example/sse"])
            .changes_to(&local_with("npm:mcp-remote", &["https://b.example/sse"])),
        [Change {
            field: ChangedField::Arguments,
            allowed: Some(ChangeValue::Arguments(vec!["https://a.example/sse".into()])),
            current: Some(ChangeValue::Arguments(vec!["https://b.example/sse".into()])),
        }],
        "an argument"
    );
    assert_eq!(
        notes_bundle(0xab).changes_to(&notes_bundle(0xcd)),
        [Change {
            field: ChangedField::Destination,
            allowed: Some(ChangeValue::Text("bundled code sha256:abababababab".into())),
            current: Some(ChangeValue::Text("bundled code sha256:cdcdcdcdcdcd".into())),
        }],
        "only the code"
    );
    let rows: Vec<(&str, AllowedServer, AllowedServer, Vec<ChangedField>)> = vec![
        (
            "another path",
            base(),
            remote(
                "https://mcp.slack.com/v2/mcp",
                &[("token", secret("slack-token"))],
            ),
            vec![],
        ),
        (
            "another port",
            base(),
            remote(
                "https://mcp.slack.com:8443/mcp",
                &[("token", secret("slack-token"))],
            ),
            vec![ChangedField::Destination],
        ),
        (
            "another literal",
            remote(
                "https://h/mcp",
                &[("tenant-id", AllowedInput::Value("T0123".into()))],
            ),
            remote(
                "https://h/mcp",
                &[("tenant-id", AllowedInput::Value("T9999".into()))],
            ),
            vec![input("tenant-id")],
        ),
        (
            "input removed",
            base(),
            remote("https://mcp.slack.com/mcp", &[]),
            vec![input("token")],
        ),
        (
            "input gains a literal",
            remote("https://h/mcp", &[]),
            remote("https://h/mcp", &[("x", AllowedInput::Value("v".into()))]),
            vec![input("x")],
        ),
        (
            "another secret",
            base(),
            remote(
                "https://mcp.slack.com/mcp",
                &[("token", secret("other-token"))],
            ),
            vec![input("token")],
        ),
        (
            "format changed",
            remote(
                "https://h/mcp",
                &[("Authorization", templated("Bearer {}"))],
            ),
            remote("https://h/mcp", &[("Authorization", templated("token {}"))]),
            vec![input("Authorization")],
        ),
        (
            "package changed",
            local("npm:@acme/a"),
            local("npm:@acme/b"),
            vec![ChangedField::Destination],
        ),
        (
            "another package and other arguments",
            local_with("npm:x", &["a"]),
            local_with("npm:y", &["b"]),
            vec![ChangedField::Destination, ChangedField::Arguments],
        ),
        (
            "remote replaced by a package",
            base(),
            local("npm:@acme/slack-mcp"),
            vec![ChangedField::Destination, input("token")],
        ),
    ];
    for (row, allowed, current, want) in rows {
        assert_eq!(fields(allowed.changes_to(&current)), want, "{row}");
    }
    assert_eq!(
        remote(
            "https://h/mcp",
            &[("Authorization", templated("Bearer {}"))]
        )
        .changes_to(&remote("https://h/mcp", &[])),
        [Change {
            field: input("Authorization"),
            allowed: Some(ChangeValue::Text(
                "secret github-token (format Bearer {})".into()
            )),
            current: None,
        }],
        "the texts of an input change"
    );
}
