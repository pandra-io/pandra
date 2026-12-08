//! The committed JSON Schemas are the published contract: they must match the types.

use std::path::Path;

#[test]
fn committed_schemas_are_up_to_date() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas")
        .join(pandra_protocol::SCHEMA_VERSION);
    let update = std::env::var_os("UPDATE_SCHEMAS").is_some();
    let schemas = pandra_protocol::schemas();
    let mut names: Vec<String> = Vec::new();
    for (name, schema) in schemas {
        let mut generated = serde_json::to_string_pretty(&schema).expect("a schema serializes");
        generated.push('\n');
        let path = dir.join(name);
        if update {
            std::fs::write(&path, &generated).expect("write the schema");
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            committed, generated,
            "{name} is stale; run UPDATE_SCHEMAS=1 cargo test -p pandra-protocol --test it schemas::"
        );
        names.push(name.to_owned());
    }
    // A committed file that no type generates would be published without being checked.
    let mut committed: Vec<String> = std::fs::read_dir(&dir)
        .expect("read the schema directory")
        .map(|entry| {
            entry
                .expect("read a schema directory entry")
                .file_name()
                .into_string()
                .expect("schema file names are UTF-8")
        })
        .collect();
    committed.sort();
    names.sort();
    assert_eq!(committed, names, "every committed schema is generated");
}

/// The examples of the CLI specification, each with the published schema it must match; the
/// invalid row is an activity event with a tool input, which the stream never carries, and the
/// schema list row is written from the specification's rules, which give it no example.
#[test]
fn specification_examples_match_the_published_schemas() {
    let rows: [(&str, &str, bool); _] = [
        (
            "session-send.schema.json",
            r#"{"schema_version":"1.0","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","name":"review","run_id":"0123456789abcdef0123456789abcdef","warnings":[]}"#,
            true,
        ),
        (
            "session-list.schema.json",
            r#"{"schema_version":"1.0","sessions":[{"session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","name":null,"agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","state":"idle","last_run_outcome":"completed","workspace":"/home/me/project","created_at":"2026-11-07T06:12:03Z","updated_at":"2026-11-07T06:14:41Z"}],"warnings":[]}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"version","schema_version":"1.0"}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"session","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","name":null,"agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","workspace":"/home/me/.local/share/pandra/workspaces/9f2c4e1a7b3d","backend":"host","network":null}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"progress","phase":"running"}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"answer","text":null,"data":{"findings":[{"file":"src/auth.rs","line":42,"severity":"high","message":"Token compared with =="}]}}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"result","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","outcome":"completed","exit_code":0,"usage":{"input_tokens":18432,"output_tokens":912,"cached_input_tokens":15360,"cost_usd":0.0421},"skills":{"loaded":["review"],"preloaded":[],"not_loaded":["simplify"],"loaded_in_run":["review"]},"refused_beyond_limit":0}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"activity","update":"tool_call","text":null,"tool_call_id":"toolu_01","title":"Bash","kind":"execute","status":"pending","entries":null}"#,
            true,
        ),
        (
            "run-event.schema.json",
            r#"{"type":"activity","update":"tool_call","text":null,"tool_call_id":"toolu_01","title":"Bash","kind":"execute","status":"pending","entries":null,"input":{"command":"ls"}}"#,
            false,
        ),
        (
            "harness-list.schema.json",
            r#"{"schema_version":"1.0","harnesses":[{"harness":"claude-code","version":"2.1.317","source":"managed","path":"/home/me/.local/share/pandra/harnesses/claude-code/2.1.317/claude","support":{"supported":true,"reason":null,"needs":null},"in_use":"pinned","remediation":[],"platform":null},{"harness":"claude-code","version":"2.1.285","source":"search_path","path":"/usr/local/bin/claude","support":{"supported":true,"reason":null,"needs":null},"in_use":"no","remediation":[],"platform":null},{"harness":"codex","version":"0.98.0","source":"search_path","path":"/usr/local/bin/codex","support":{"supported":false,"reason":"too_old","needs":"0.150.0+"},"in_use":"yes","remediation":[],"platform":null},{"harness":"pi","version":"1.2.0","source":"managed","path":"/home/me/.local/share/pandra/harnesses/pi/1.2.0/pi","support":{"supported":false,"reason":"known_broken","needs":null},"in_use":"no","remediation":[],"platform":null}],"warnings":[]}"#,
            true,
        ),
        (
            "harness-install.schema.json",
            r#"{"schema_version":"1.0","installed":[{"harness":"claude-code","version":"2.1.317","path":"/home/me/.local/share/pandra/harnesses/claude-code/2.1.317/claude","already_installed":false,"platform":null}],"uses":[{"harness":"claude-code","version":"2.1.285","source":"search_path","path":"/usr/local/bin/claude","setting":null}],"warnings":[]}"#,
            true,
        ),
        (
            "harness-remove.schema.json",
            r#"{"schema_version":"1.0","harness":"claude-code","version":"2.1.317","platform":null,"warnings":[{"code":"harness_version_not_installed","message":"/home/me/.config/pandra/config.toml:14 still pins claude-code 2.1.317; the next run downloads it again","details":{"harness":"claude-code","version":"2.1.317"}}]}"#,
            true,
        ),
        (
            "harness-use.schema.json",
            r#"{"schema_version":"1.0","pin":{"version":"2.1.317","path":null,"file":"/home/me/.config/pandra/config.toml","line":14},"warnings":[]}"#,
            true,
        ),
        (
            "harness-unuse.schema.json",
            r#"{"schema_version":"1.0","removed":{"version":"2.1.317","path":null,"file":"/home/me/.config/pandra/config.toml","line":14},"warnings":[]}"#,
            true,
        ),
        (
            "policy.schema.json",
            r#"{"schema_version":"1.0","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"0123456789abcdef0123456789abcdef","network":{"preset":"minimal","destinations":[{"destination":"api.anthropic.com:443","source":"model","origin":null},{"destination":"internal.example.com:443","source":"config","origin":{"kind":"agent","key":"agents.reviewer.policy.allow-hosts","file":"/home/me/.config/pandra/config.toml","line":7}},{"destination":"example.com:443","source":"approved for the session","origin":null}],"publish":["8080:3000"]},"destinations_beyond_limit":2,"refused":{"destinations":[{"host":"registry.npmjs.org","port":null,"allow_command":"pandra policy allow host 9f2c4e1a7b3d registry.npmjs.org"},{"host":"10.0.0.5","port":22,"allow_command":null}],"refused_beyond_limit":3},"saved":{"file":"/home/me/.config/pandra/config.toml","table":"agents.reviewer.policy"},"warnings":[{"code":"destination_refused","message":"m","details":null}]}"#,
            true,
        ),
        (
            "schema-list.schema.json",
            r#"{"schema_version":"1.0","schemas":[{"name":"config","kind":"file","url":"https://pandra.io/schemas/config/v0.schema.json"},{"name":"version","kind":"cli","url":null}],"warnings":[]}"#,
            true,
        ),
    ];
    let schemas = pandra_protocol::schemas();
    for (name, example, valid) in rows {
        let (_, schema) = schemas
            .iter()
            .find(|(listed, _)| *listed == name)
            .unwrap_or_else(|| panic!("{name} is not a published schema"));
        let validator = jsonschema::validator_for(schema).expect("the schema compiles");
        let instance: serde_json::Value =
            serde_json::from_str(example).expect("an example is JSON");
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|error| error.to_string())
            .collect();
        assert_eq!(errors.is_empty(), valid, "{name}: {example}: {errors:?}");
    }
}

/// Only the error schema describes each code; every other schema that carries a code definition
/// is the same plain enum of the codes, in the same order, without their descriptions, so it
/// accepts the same strings.
#[test]
fn every_schema_lists_the_codes_the_error_schema_describes() {
    let schemas = pandra_protocol::schemas();
    let (_, error) = schemas
        .iter()
        .find(|(name, _)| *name == "error.schema.json")
        .expect("the error schema is published");
    for code in ["ErrorCode", "IssueCode"] {
        let described = &error["$defs"][code];
        let names: Vec<&serde_json::Value> = described["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("the error schema describes each {code}"))
            .iter()
            .map(|variant| &variant["const"])
            .collect();
        let plain = serde_json::json!({
            "description": described["description"],
            "type": "string",
            "enum": names,
        });
        for (name, schema) in &schemas {
            let Some(definition) = schema["$defs"].get(code) else {
                continue;
            };
            if *name == "error.schema.json" {
                continue;
            }
            assert_eq!(definition, &plain, "{name}: {code}");
        }
    }
}
