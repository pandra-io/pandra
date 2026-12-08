//! The committed JSON Schema of `config.toml` is the published one: it matches the model.

use std::path::Path;

use serde_json::json;

#[test]
fn committed_schema_is_up_to_date() {
    let schema = pandra_config::configuration_schema();
    assert_eq!(schema["$id"], pandra_config::CONFIG_TOML_SCHEMA_URL);
    assert_eq!(schema["title"], "config.toml");
    let mut generated = serde_json::to_string_pretty(&schema).expect("a schema serializes");
    generated.push('\n');
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/config-toml/v0.json");
    if std::env::var_os("UPDATE_SCHEMAS").is_some() {
        std::fs::write(&path, &generated).expect("write the schema");
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        committed, generated,
        "v0.json is stale; run UPDATE_SCHEMAS=1 cargo test -p pandra-config --test it schema::"
    );
    assert_eq!(pandra_config::CONFIG_TOML_SCHEMA, committed);
}

#[test]
fn both_tables_take_the_source_lists() {
    let schema = pandra_config::configuration_schema();
    let defs = &schema["$defs"];
    let lists = [
        ("instruction-sources", "InstructionSources"),
        ("skill-sources", "SkillSources"),
    ];
    for table in ["DefaultsFile", "AgentFile"] {
        for (key, list) in lists {
            assert_eq!(
                defs[table]["properties"][key]["$ref"],
                format!("#/$defs/{list}"),
                "{table}.{key}"
            );
        }
    }
    let entries = |name: &str| -> Vec<String> {
        defs[name]["oneOf"]
            .as_array()
            .expect("a oneOf")
            .iter()
            .map(|entry| entry["const"].as_str().expect("a const").to_owned())
            .collect()
    };
    for (_, list) in lists {
        assert_eq!(defs[list]["uniqueItems"], true, "{list}");
    }
    assert_eq!(
        entries("InstructionSource"),
        ["pandra", "home", "repo", "skill-guide"]
    );
    // A repository's skills are not a source.
    assert_eq!(entries("SkillSource"), ["pandra", "home"]);
}

#[test]
fn vm_tables() {
    let schema = pandra_config::configuration_schema();
    jsonschema::draft202012::meta::validate(&schema).expect("a valid 2020-12 schema");
    let validator = jsonschema::draft202012::options()
        .offline()
        .build(&schema)
        .expect("the schema compiles");
    // The file as a TOML-aware editor hands it over.
    let valid = json!({
        "defaults": {"backend": "vm"},
        "vm": {
            "image": "ghcr.io/acme/base:1",
            "cpus": 2,
            "memory": "8GiB",
            "kernel": "~/vm/Image",
            "guest": "/g/pandra",
            "ports": ["3000", "8080:3000"]
        },
        "policy": {"network-preset": "balanced", "allow-hosts": ["a.test", "*.b.test:8443"]},
        "agents": {"reviewer": {"backend": "host", "vm": {"image": "r.test/a:1", "cpus": 1000, "memory": "512MiB", "ports": ["8080:3000"]}, "policy": {"network-preset": "strict", "allow-hosts": ["localhost:5432"]}}}
    });
    assert!(
        validator.is_valid(&valid),
        "{:?}",
        validator.validate(&valid).err()
    );
    let invalid = [
        ("backend", json!({"defaults": {"backend": "docker"}})),
        (
            "an agent's backend",
            json!({"agents": {"a": {"backend": "VM"}}}),
        ),
        ("cpus 0", json!({"vm": {"cpus": 0}})),
        ("cpus 1001", json!({"vm": {"cpus": 1001}})),
        ("cpus as a string", json!({"vm": {"cpus": "4"}})),
        ("memory 8G", json!({"vm": {"memory": "8G"}})),
        (
            "memory 08GiB",
            json!({"agents": {"a": {"vm": {"memory": "08GiB"}}}}),
        ),
        ("a typo", json!({"vm": {"imge": "x:1"}})),
        (
            "an agent's kernel",
            json!({"agents": {"a": {"vm": {"kernel": "/k"}}}}),
        ),
        ("port 0x", json!({"vm": {"ports": ["0x"]}})),
        ("ports as a string", json!({"vm": {"ports": "80"}})),
        ("a preset", json!({"policy": {"network-preset": "wide"}})),
        (
            "allow-hosts as a string",
            json!({"policy": {"allow-hosts": "a.test"}}),
        ),
        (
            "a typo in policy",
            json!({"policy": {"allow-host": ["a.test"]}}),
        ),
        (
            "a [vm.policy] table",
            json!({"vm": {"policy": {"network-preset": "open"}}}),
        ),
    ];
    for (name, file) in invalid {
        assert!(!validator.is_valid(&file), "{name} is valid");
    }
}
