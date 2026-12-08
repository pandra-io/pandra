//! The committed JSON Schemas of `pandra.toml`, `pandra-guild.toml`, and `quest.toml` are the
//! published ones: they match their models and accept what the specifications show.

use std::path::Path;

use serde_json::{Value, json};

/// The URL that names the `v0` generation of the file format.
const SCHEMA_ID: &str = "https://pandra.io/schemas/agent-definition/v0.schema.json";

fn validator() -> jsonschema::Validator {
    compile(&pandra_project::definition_schema())
}

fn compile(schema: &Value) -> jsonschema::Validator {
    jsonschema::draft202012::meta::validate(schema).expect("a valid 2020-12 schema");
    jsonschema::draft202012::options()
        .offline()
        .build(schema)
        .expect("the schema compiles")
}

#[test]
fn committed_schemas_are_up_to_date() {
    let rows = [
        (
            pandra_project::definition_schema(),
            SCHEMA_ID,
            "schemas/pandra-toml/v0.json",
        ),
        (
            pandra_project::guild_schema(),
            "https://pandra.io/schemas/guild/v0.schema.json",
            "schemas/pandra-guild-toml/v0.json",
        ),
        (
            pandra_project::quest_schema(),
            "https://pandra.io/schemas/quest/v0.schema.json",
            "schemas/quest-toml/v0.json",
        ),
    ];
    for (schema, id, file) in rows {
        assert_eq!(schema["$id"], id);
        let mut generated = serde_json::to_string_pretty(&schema).expect("a schema serializes");
        generated.push('\n');
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
        if std::env::var_os("UPDATE_SCHEMAS").is_some() {
            std::fs::write(&path, &generated).expect("write the schema");
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            committed, generated,
            "{file} is stale; run UPDATE_SCHEMAS=1 cargo test -p pandra-project --test it schema::"
        );
    }
}

#[test]
fn schema_accepts_the_spec_example() {
    // The example of the agent definition specification, as a TOML-aware editor hands it over.
    let example = json!({
        "name": "reviewer",
        "version": "1.2.0",
        "description": "Reviews pull requests for correctness and style",
        "instructions": [{"path": "instructions.md"}],
        "skills": {
            "test-driven-development": {
                "git": "https://github.com/obra/superpowers",
                "path": "skills/test-driven-development",
                "tag": "v4.0.0"
            }
        },
        "mcp-servers": {
            "github": {
                "registry": "io.github.github/github-mcp-server",
                "version": "1.4.0",
                "method": "remote"
            }
        }
    });
    let validator = validator();
    let errors: Vec<String> = validator
        .iter_errors(&example)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn schema_refuses_sources_with_conflicting_keys() {
    let validator = validator();
    let sha = "0".repeat(64);
    let sha = sha.as_str();
    let with_skill = |skill: Value| json!({"name": "a", "skills": {"s": skill}});
    let with_instructions = |entry: Value| json!({"name": "a", "instructions": [entry]});
    for (definition, valid) in [
        (with_skill(json!({"path": "a"})), true),
        (
            with_skill(json!({"url": "https://h/a.tgz", "path": "a", "sha256": sha})),
            true,
        ),
        (with_instructions(json!({"text": "Be brief."})), true),
        (with_skill(json!({})), false),
        (
            with_skill(json!({"git": "https://h/r", "url": "https://h/a.tgz"})),
            false,
        ),
        (
            with_skill(json!({"git": "https://h/r", "tag": "v1", "rev": &sha[..40]})),
            false,
        ),
        (
            with_skill(json!({"git": "https://h/r", "sha256": sha})),
            false,
        ),
        (with_skill(json!({"path": "a", "branch": "main"})), false),
        (with_skill(json!({"text": "Be brief."})), false),
        (
            with_instructions(json!({"text": "Be brief.", "path": "a"})),
            false,
        ),
    ] {
        assert_eq!(validator.is_valid(&definition), valid, "{definition}");
    }
}

/// A hook takes a matcher only on the events that have one, and runs a file below `hooks/`.
#[test]
fn schema_reads_hooks() {
    let validator = validator();
    let with_hook = |hook: Value| json!({"name": "a", "hooks": [hook]});
    for (definition, valid) in [
        (
            with_hook(
                json!({"event": "PostToolUse", "matcher": "Edit|Write", "command": "hooks/format.sh", "timeout": 30}),
            ),
            true,
        ),
        (
            with_hook(json!({"event": "Stop", "command": "hooks/.hidden/a.sh"})),
            true,
        ),
        (
            with_hook(json!({"event": "Stop", "matcher": "x", "command": "hooks/a.sh"})),
            false,
        ),
        (
            with_hook(json!({"event": "Stop", "command": "hooks/../a.sh"})),
            false,
        ),
        (
            with_hook(json!({"event": "Stop", "command": "scripts/a.sh"})),
            false,
        ),
        (
            json!({"name": "a", "plugins": {"p": {"path": "p", "hooks": false}}}),
            true,
        ),
    ] {
        assert_eq!(validator.is_valid(&definition), valid, "{definition}");
    }
}

/// `[base]` takes a project or a package, never an archive; no other table takes `oci`.
#[test]
fn schema_reads_the_base() {
    let validator = validator();
    let with_base = |base: Value| json!({"name": "a", "base": base});
    for (definition, valid) in [
        (
            with_base(json!({"oci": "ghcr.io/acme/reviewer:1", "exclude-skills": ["a"]})),
            true,
        ),
        (
            with_base(json!({"git": "https://h/r", "path": "p", "tag": "v1"})),
            true,
        ),
        (
            with_base(json!({"path": "../base", "exclude-instructions": true})),
            true,
        ),
        (with_base(json!({})), false),
        (
            with_base(json!({"oci": "ghcr.io/acme/reviewer:1", "path": "p"})),
            false,
        ),
        (
            with_base(json!({"oci": "ghcr.io/acme/reviewer:1", "tag": "v1"})),
            false,
        ),
        (with_base(json!({"url": "https://h/a.tgz"})), false),
        (
            with_base(json!({"path": "../base", "exclude-prompt": true})),
            false,
        ),
        (
            json!({"name": "a", "skills": {"s": {"oci": "ghcr.io/acme/reviewer:1"}}}),
            false,
        ),
        (
            json!({"name": "a", "plugins": {"p": {"path": "p", "oci": "ghcr.io/acme/p:1"}}}),
            false,
        ),
    ] {
        assert_eq!(validator.is_valid(&definition), valid, "{definition}");
    }
}

#[test]
fn schema_accepts_mcp_forms_and_refuses_unknown_keys() {
    let validator = validator();
    let with_server = |server: Value| json!({"name": "a", "mcp-servers": {"x": server}});
    for (label, server, valid) in [
        (
            "registry with an adjustment",
            json!({"registry": "io.github.acme/notes", "registry-url": "http://127.0.0.1:9", "inputs": {"Authorization": {"description": "d", "default": "x"}}}),
            true,
        ),
        (
            "package with an input",
            json!({"package": "npm", "name": "@modelcontextprotocol/server-time", "version": "1.0.0", "args": ["--local-timezone={timezone}"], "required": true, "inputs": {"timezone": {"description": "IANA time zone name", "default": "UTC"}}}),
            true,
        ),
        (
            "remote with a secret input",
            json!({"url": "https://search.example.com/mcp", "transport": "sse", "headers": {"Authorization": "Bearer {token}"}, "inputs": {"token": {"secret": true, "required": true, "format": "string"}}}),
            true,
        ),
        (
            "the bundled example of the specification",
            json!({"runtime": "node", "path": "servers/notes", "entry": "dist/index.js", "args": ["--root", "${WORKSPACE}"], "env": {"NOTES_TOKEN": "{token}"}, "inputs": {"token": {"description": "Notes API token", "secret": true, "required": true}}}),
            true,
        ),
        (
            "runtime with url",
            json!({"runtime": "node", "path": "servers/notes", "entry": "dist/index.js", "url": "https://h/mcp"}),
            false,
        ),
        (
            "a bundled input with choices",
            json!({"runtime": "node", "path": "servers/notes", "entry": "dist/index.js", "args": ["{zone}"], "inputs": {"zone": {"choices": ["UTC"]}}}),
            false,
        ),
        (
            "unknown key",
            json!({"url": "https://h/mcp", "cwd": "/"}),
            false,
        ),
        (
            "two forms",
            json!({"url": "https://h/mcp", "registry": "a/b"}),
            false,
        ),
        ("no form", json!({"required": true}), false),
        (
            "a registry input declared",
            json!({"registry": "a/b", "inputs": {"X": {"secret": true}}}),
            false,
        ),
        (
            "a package without a version",
            json!({"package": "npm", "name": "a"}),
            false,
        ),
        (
            "a remote with package keys",
            json!({"url": "https://h/mcp", "args": ["x"]}),
            false,
        ),
    ] {
        assert_eq!(validator.is_valid(&with_server(server)), valid, "{label}");
    }
}

#[test]
fn guild_schema_reads_members() {
    let validator = compile(&pandra_project::guild_schema());
    for (guild, valid) in [
        // The example of the guild file specification, as a TOML-aware editor hands it over.
        (
            json!({"members": {
                "reviewer": {"oci": "ghcr.io/acme/reviewer:1.2.0"},
                "docs-writer": {
                    "git": "https://github.com/acme/agents",
                    "path": "docs-writer",
                    "tag": "v0.3.0"
                },
                "release-notes": {"path": "agents/release-notes"}
            }}),
            true,
        ),
        (
            json!({"members": {"r": {"oci": "ghcr.io/acme/r:1", "harness": "codex"}}}),
            false,
        ),
        (
            json!({"members": {"r": {"oci": "ghcr.io/acme/r:1", "git": "https://h/r"}}}),
            false,
        ),
        (json!({"members": {"Reviewer": {"path": "r"}}}), false),
        (json!({"members": {"a--b": {"path": "r"}}}), false),
        (json!({"members": {"a".repeat(64): {"path": "r"}}}), true),
        (json!({"members": {"a".repeat(65): {"path": "r"}}}), false),
        (json!({"defaults": {}}), false),
        // A quest names its quest file's directory, and nothing else.
        (json!({"quests": {"q": {"path": "q"}}}), true),
        (
            json!({"quests": {"q": {"path": "q", "steps": [{"name": "a", "member": "m"}]}}}),
            false,
        ),
        (json!({"quests": {"q": {}}}), false),
    ] {
        assert_eq!(validator.is_valid(&guild), valid, "{guild}");
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn quest_schema_reads_quests() {
    let validator = compile(&pandra_project::quest_schema());
    for (quest, valid) in [
        // The `change` and `fix` examples of the quest specification.
        (
            json!({
                "description": "Implement a change, reviewed, with its release note.",
                "steps": [
                    {
                        "name": "implement",
                        "member": "implementer",
                        "prompt": "Implement it.\n\n${{ steps.previous.output }}\n",
                        "max-retries": 2,
                        "checks": [
                            {"name": "code", "member": "code-reviewer", "prompt": "${{ quest.prompt }}"},
                            {"name": "security", "member": "security-reviewer"}
                        ]
                    },
                    {"name": "release-note", "member": "release-notes"}
                ]
            }),
            true,
        ),
        (
            json!({"steps": [
                {
                    "name": "triage",
                    "member": "triager",
                    "output-schema": "schemas/triage.json",
                    "next": [
                        {"when": {"output": {"reproduced": false}}, "to": "end"},
                        {"when": {"output": {"size": "small"}}, "to": "implement"}
                    ]
                },
                {"name": "plan", "member": "planner"},
                {"name": "implement", "member": "implementer"}
            ]}),
            true,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "timeout": 3}]}),
            false,
        ),
        // The command examples of the quest specification.
        (
            json!({"steps": [
                {
                    "name": "implement",
                    "member": "implementer",
                    "checks": [{"name": "tests", "run": "cargo test\n"}]
                },
                {
                    "name": "labels",
                    "run": "gh pr view --json labels\n",
                    "next": [{"when": {"output": "true"}, "to": "pull-request"}]
                },
                {"name": "release-note", "member": "release-notes"},
                {"name": "pull-request", "run": "git push -u origin HEAD\ngh pr create --fill\n"}
            ]}),
            true,
        ),
        // Checks that wait for others and run again after every send-back.
        (
            json!({"steps": [{
                "name": "a",
                "member": "implementer",
                "checks": [
                    {"name": "tests", "run": "cargo test", "rerun": "always"},
                    {"name": "docs", "member": "code-reviewer", "needs": []},
                    {"name": "simplify", "member": "code-reviewer", "needs": ["tests"], "rerun": "always"},
                    {"name": "code", "run": "cargo clippy", "needs": ["simplify"]},
                    {"name": "security", "member": "security-reviewer", "needs": ["simplify", "docs"], "rerun": "changes-requested"}
                ]
            }]}),
            true,
        ),
        (
            json!({"steps": [{
                "name": "a",
                "member": "m",
                "output-schema": "a.json",
                "next": [{"when": {"done": true}, "to": "end"}]
            }]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "run": "make"}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "run": "make", "prompt": "x"}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "checks": [{"name": "c", "run": "make", "prompt": "x"}]}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "checks": [{"name": "c", "member": "m", "output-schema": "schemas/review.json"}]}]}),
            true,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "checks": [{"name": "c", "run": "make", "output-schema": "schemas/review.json"}]}]}),
            false,
        ),
        (json!({"steps": [{"name": "a", "run": " \n"}]}), false),
        (
            json!({"steps": [{"name": "a", "run": "echo ${{ quest.prompt }}"}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m"}], "quests": {"q": {"path": "q"}}}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "output-schema": "a.json", "ask-user": [{"when": {"output": {"status": "questions"}}}]}]}),
            true,
        ),
        (
            json!({"steps": [{"name": "a", "run": "make", "output-schema": "a.json", "ask-user": [{"when": {"output": {"status": "questions"}}}]}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "ask-user": [{"when": {"output": {"status": "questions"}}}]}]}),
            false,
        ),
        (
            json!({"steps": [{"name": "a", "member": "m", "output-schema": "a.json", "ask-user": [{"when": {"output": "questions"}}]}]}),
            false,
        ),
        (json!({"steps": [{"name": "a", "member": "m"}]}), true),
    ] {
        assert_eq!(validator.is_valid(&quest), valid, "{quest}");
    }
}

#[test]
fn guild_schema_reads_profiles() {
    let validator = compile(&pandra_project::guild_schema());
    for (guild, valid) in [
        // The profiles example of the guild file specification.
        (
            json!({"profiles": {
                "cross-review": {"members": {"second-reviewer": {"harness": "codex", "effort": "high"}}},
                "deep": {"members": {"planner": {"harness": "claude-code", "model": "opus", "effort": "max"}}}
            }}),
            true,
        ),
        (json!({"profiles": {"p": {}}}), true),
        (
            json!({"profiles": {"p": {"members": {"a": {"provider": "x"}}}}}),
            false,
        ),
        (json!({"profiles": {"p": {"description": "x"}}}), false),
        (
            json!({"profiles": {"p": {"members": {"a": {"model": "opus"}}}}}),
            false,
        ),
        (
            json!({"profiles": {"p": {"members": {"a": {"harness": "vscode"}}}}}),
            false,
        ),
        (json!({"profiles": {"P_1": {}}}), false),
    ] {
        assert_eq!(validator.is_valid(&guild), valid, "{guild}");
    }
}
