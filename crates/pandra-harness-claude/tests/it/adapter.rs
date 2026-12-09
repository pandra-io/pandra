//! The Claude Code adapter: the command line and environment of a run, what a run takes from the
//! host's Claude Code settings, the files a package becomes, and the capabilities of a version.
//!
//! Expected argument vectors and environments are written out by hand; credential values are
//! dummies.

mod host;
mod tui;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, Capabilities, ConversationStart, FileRole, HomeEntry, HomeUpdate, Instructions,
    JsonKey, Launch, LaunchArg, LaunchFile, LaunchInput, LaunchPlace, ModelList, PrepareInput,
    RoleRef, RootRule, StructuredAnswers, VersionProblem, prepare_skills,
};
use pandra_harness_claude::{ClaudeCode, OWNED_ARGS};
use pandra_package::{FileMode, Hook, Node, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{Effort, InstructionsMode, InteractionMode, PermissionMode};
use serde_json::{Value, json};

use crate::{launch, new_session, session};

/// The conversation ID of [`session`] in UUID form.
const SESSION_UUID: &str = "11111111-1111-4111-9111-111111111111";

/// A conversation Claude Code already has, which a resume continues.
const RESUMED: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn env(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        pairs
            .iter()
            .map(|&(name, value)| (name.into(), value.into())),
    )
}

fn text(value: &str) -> LaunchArg {
    LaunchArg::Text(value.into())
}

fn texts(values: &[&str]) -> Vec<LaunchArg> {
    values.iter().copied().map(text).collect()
}

fn instructions_file() -> LaunchArg {
    LaunchArg::Path(RoleRef {
        role: FileRole::Generation,
        path: "instructions.md".to_owned(),
    })
}

/// The arguments of every headless launch of a new session in `mode`, before the options and
/// the instructions.
fn fixed_args(mode: &str) -> Vec<LaunchArg> {
    conversation_args(&["--session-id", SESSION_UUID], mode)
}

/// The arguments of every headless launch in `mode` whose conversation is given by
/// `conversation`, before the options and the instructions.
fn conversation_args(conversation: &[&str], mode: &str) -> Vec<LaunchArg> {
    let mut args = texts(&[
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    args.extend(texts(conversation));
    args.extend(texts(&[
        "--permission-mode",
        mode,
        "--permission-prompts",
        "none",
        "--setting-sources",
        "user",
        "--strict-mcp-config",
        "--disallowedTools",
        "ListAgents,SendMessage",
    ]));
    args
}

/// The variables of every launch, with the secure storage directory `secure_storage`.
fn fixed_env(secure_storage: &str) -> Vec<(OsString, LaunchArg)> {
    vec![
        (
            "CLAUDE_CONFIG_DIR".into(),
            LaunchArg::Path(RoleRef {
                role: FileRole::Home,
                path: String::new(),
            }),
        ),
        (
            "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
            text(secure_storage),
        ),
        ("CLAUDE_CODE_PROJECT_DIR_NAME".into(), text("pandra")),
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), text("1")),
        ("DISABLE_AUTOUPDATER".into(), text("1")),
        ("DISABLE_UPDATES".into(), text("1")),
        ("CLAUDE_CODE_ENABLE_CFC".into(), text("0")),
    ]
}

/// The host files for a host settings file holding `settings`, keyed as the adapter asked.
fn host_settings(settings: &[u8]) -> BTreeMap<&'static str, Vec<u8>> {
    let files = ClaudeCode::new().host_files(&env(&[]), Path::new("/home/u"));
    let [file] = files.as_slice() else {
        panic!("one host file, got {files:?}");
    };
    BTreeMap::from([(file.id, settings.to_vec())])
}

#[test]
fn launch_new_session_auto() {
    let env = env(&[("HOME", "/home/u")]);
    let host_files = BTreeMap::new();
    let launched = launch(&LaunchInput {
        instructions: Some(InstructionsMode::Append),
        ..new_session(PermissionMode::Auto, &env, &host_files)
    });

    let mut args = fixed_args("auto");
    args.extend([text("--append-system-prompt-file"), instructions_file()]);
    assert_eq!(launched.args, args);
    assert!(
        launched.env == fixed_env(""),
        "env names: {:?}",
        launched
            .env
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    );
    assert_eq!(launched.cwd, FileRole::Workspace);
    assert!(launched.files.is_empty(), "{:?}", launched.files);
    // CLAUDE_CODE_PROJECT_DIR_NAME=pandra puts the transcript where the session record says it is.
    assert_eq!(
        ClaudeCode::new().conversation_file(SESSION_UUID),
        Some(RoleRef {
            role: FileRole::Home,
            path: format!("projects/pandra/{SESSION_UUID}.jsonl"),
        })
    );
}

/// A launch for a guest turns Claude Code's nonessential traffic off, which a run's network rules
/// would only refuse; a launch on the host leaves it to the user.
#[test]
fn a_guest_launch_turns_nonessential_traffic_off() {
    let env = env(&[("HOME", "/home/u")]);
    let host_files = BTreeMap::new();
    let mut guest = fixed_env("");
    guest.push(("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), text("1")));

    for (place, expected) in [
        (LaunchPlace::Host, fixed_env("")),
        (LaunchPlace::Guest, guest),
    ] {
        let launched = launch(&LaunchInput {
            place,
            ..new_session(PermissionMode::Auto, &env, &host_files)
        });

        assert!(
            launched.env == expected,
            "{place:?}: env names {:?}",
            launched
                .env
                .iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(
        ClaudeCode::new().guest_env(),
        ["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"]
    );
}

#[test]
fn acp_launch_adds_the_permission_prompt_tool() {
    let env = env(&[("HOME", "/home/u")]);
    let host_files = BTreeMap::new();
    let input = LaunchInput {
        interaction: InteractionMode::Acp,
        ..new_session(PermissionMode::Auto, &env, &host_files)
    };

    let launched = launch(&input);

    // The requests reach the codec, which relays them, instead of being denied unasked.
    let args = texts(&[
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--session-id",
        SESSION_UUID,
        "--permission-mode",
        "auto",
        "--permission-prompt-tool",
        "stdio",
        "--setting-sources",
        "user",
        "--strict-mcp-config",
        "--disallowedTools",
        "ListAgents,SendMessage",
    ]);
    assert_eq!(launched.args, args);
}

#[test]
fn launch_passes_the_instructions_as_asked() {
    let env = env(&[]);
    let host_files = BTreeMap::new();
    let home_line = || LaunchArg::Prefixed {
        prefix: "In this session, $CLAUDE_CONFIG_DIR is ".into(),
        path: RoleRef {
            role: FileRole::Home,
            path: String::new(),
        },
    };
    let rows = [
        (
            "replace",
            PermissionMode::Bypass,
            Some(InstructionsMode::Replace),
            false,
            "bypassPermissions",
            vec![text("--system-prompt-file"), instructions_file()],
        ),
        (
            "none",
            PermissionMode::Auto,
            None,
            false,
            "auto",
            Vec::new(),
        ),
        (
            "append with preloads",
            PermissionMode::Auto,
            Some(InstructionsMode::Append),
            true,
            "auto",
            vec![
                text("--append-system-prompt-file"),
                instructions_file(),
                text("--append-system-prompt"),
                home_line(),
            ],
        ),
        (
            "replace with preloads",
            PermissionMode::Bypass,
            Some(InstructionsMode::Replace),
            true,
            "bypassPermissions",
            vec![
                text("--system-prompt-file"),
                instructions_file(),
                text("--append-system-prompt"),
                home_line(),
            ],
        ),
    ];
    for (name, permission, instructions, preloaded_skills, mode, instruction_args) in rows {
        let launched = launch(&LaunchInput {
            instructions,
            preloaded_skills,
            ..new_session(permission, &env, &host_files)
        });

        let mut args = fixed_args(mode);
        args.extend(instruction_args);
        assert_eq!(launched.args, args, "{name}");
    }
}

/// `read-only` runs in `dontAsk` with the tools that write or act elsewhere and the plan-mode tools
/// denied, in the one `--disallowedTools` that also denies the other sessions' tools unless the
/// target lists them.
#[test]
fn launch_read_only_denies_the_tools_that_write() {
    let env = env(&[]);
    let host_files = BTreeMap::new();
    let features = ["other-sessions".to_owned()];
    let rows: [(&[String], &[&str]); 2] = [
        (
            &[],
            &[
                "--disallowedTools",
                "Edit,Write,NotebookEdit,RemoteTrigger,SendToProject,EnterPlanMode,ExitPlanMode,EnterWorktree,ExitWorktree,Agent(isolation:*),CronCreate,CronDelete,ListAgents,SendMessage",
            ],
        ),
        (
            &features,
            &[
                "--disallowedTools",
                "Edit,Write,NotebookEdit,RemoteTrigger,SendToProject,EnterPlanMode,ExitPlanMode,EnterWorktree,ExitWorktree,Agent(isolation:*),CronCreate,CronDelete",
            ],
        ),
    ];
    for (features, denied) in rows {
        let launched = launch(&LaunchInput {
            features,
            ..new_session(PermissionMode::ReadOnly, &env, &host_files)
        });
        let mut args = fixed_args("dontAsk");
        args.truncate(args.len() - 2);
        args.extend(texts(denied));
        assert_eq!(launched.args, args, "{features:?}");
    }
}

/// A `read-only` launch lets the agent read the directories of its skills with one
/// `Read(//<dir>/**)` rule each in the run's settings file, beside the host's `apiKeyHelper`, with
/// the characters Claude Code reads as a pattern escaped, and the rule's text escaped again; a
/// path a rule cannot carry gets none, and the other modes get no rules or file.
#[test]
fn read_only_launches_allow_reading_the_skills() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    struct Row<'a> {
        name: &'a str,
        permission: PermissionMode,
        host_files: &'a BTreeMap<&'static str, Vec<u8>>,
        readable_dirs: &'a [PathBuf],
        settings: Option<Value>,
        settings_args: Option<[LaunchArg; 2]>,
    }

    let env = env(&[]);
    let no_login = BTreeMap::new();
    let helper = host_settings(br#"{"apiKeyHelper":"/bin/h"}"#);
    let skills = [PathBuf::from("/d/h/skills"), PathBuf::from("/d/g")];
    let unusable = [
        PathBuf::from("/d/a*b?c[1]\\e(f)"),
        PathBuf::from("/d/x\ny"),
        PathBuf::from(OsStr::from_bytes(b"/d/\xff")),
        PathBuf::from("/d/ok"),
    ];
    let settings_file = LaunchArg::Path(RoleRef {
        role: FileRole::Run,
        path: "settings.json".to_owned(),
    });
    let rows = [
        Row {
            name: "read-only",
            permission: PermissionMode::ReadOnly,
            host_files: &no_login,
            readable_dirs: &skills,
            settings: Some(
                json!({"permissions": {"allow": ["Read(//d/h/skills/**)", "Read(//d/g/**)"]}}),
            ),
            settings_args: Some([text("--settings"), settings_file.clone()]),
        },
        Row {
            name: "read-only with the host's helper",
            permission: PermissionMode::ReadOnly,
            host_files: &helper,
            readable_dirs: &skills,
            settings: Some(json!({
                "apiKeyHelper": "/bin/h",
                "permissions": {"allow": ["Read(//d/h/skills/**)", "Read(//d/g/**)"]},
            })),
            settings_args: Some([text("--settings"), settings_file.clone()]),
        },
        Row {
            name: "auto",
            permission: PermissionMode::Auto,
            host_files: &no_login,
            readable_dirs: &skills,
            settings: None,
            settings_args: None,
        },
        Row {
            name: "bypass",
            permission: PermissionMode::Bypass,
            host_files: &no_login,
            readable_dirs: &skills,
            settings: None,
            settings_args: None,
        },
        Row {
            name: "escaped and left out",
            permission: PermissionMode::ReadOnly,
            host_files: &no_login,
            readable_dirs: &unusable,
            settings: Some(json!({"permissions": {"allow": [
                "Read(//d/a\\\\*b\\\\?c\\\\[1\\\\]\\\\\\\\e\\(f\\)/**)",
                "Read(//d/ok/**)",
            ]}})),
            settings_args: Some([text("--settings"), settings_file]),
        },
    ];
    for row in rows {
        let name = row.name;
        let launched = launch(&LaunchInput {
            readable_dirs: row.readable_dirs,
            ..new_session(row.permission, &env, row.host_files)
        });
        let written = launched
            .files
            .iter()
            .find(|file| file.path == "settings.json")
            .map(|file| serde_json::from_slice::<Value>(&file.contents).expect("JSON"));
        assert_eq!(written, row.settings, "{name}");
        // From the first `--settings` to the end, which the pair closes.
        let settings_args = launched
            .args
            .iter()
            .position(|arg| *arg == text("--settings"))
            .map(|at| &launched.args[at..]);
        assert_eq!(
            settings_args,
            row.settings_args.as_ref().map(|args| &args[..]),
            "{name}"
        );
    }
}

/// A resume with every option: the conversation is given as `--resume`, the model and effort as
/// `--model` and `--effort`, the provider `anthropic` and the schema add no argument (the schema
/// travels in the codec's `initialize` request), and the harness arguments come last, after
/// everything the adapter adds.
#[test]
fn resume_and_options_in_the_launch() {
    let env = env(&[]);
    let host_files = BTreeMap::new();
    let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}}});
    let harness_args = [OsString::from("--add-dir"), OsString::from("/x")];
    let launched = launch(&LaunchInput {
        conversation: ConversationStart::Resume {
            session: session(),
            native: RESUMED.to_owned(),
        },
        model: Some("sonnet"),
        effort: Some(Effort::Max),
        provider: Some("anthropic"),
        output_schema: Some(&schema),
        harness_args: &harness_args,
        ..new_session(PermissionMode::Auto, &env, &host_files)
    });
    let mut args = conversation_args(&[&format!("--resume={RESUMED}")], "auto");
    args.extend(texts(&[
        "--model=sonnet",
        "--effort",
        "max",
        "--add-dir",
        "/x",
    ]));
    assert_eq!(launched.args, args);

    let host = host_settings(br#"{"apiKeyHelper":"/bin/h"}"#);
    let launched = launch(&LaunchInput {
        instructions: Some(InstructionsMode::Append),
        harness_args: &harness_args,
        ..new_session(PermissionMode::Auto, &env, &host)
    });
    let mut args = fixed_args("auto");
    args.extend([
        text("--append-system-prompt-file"),
        instructions_file(),
        text("--settings"),
        LaunchArg::Path(RoleRef {
            role: FileRole::Run,
            path: "settings.json".to_owned(),
        }),
        text("--add-dir"),
        text("/x"),
    ]);
    assert_eq!(launched.args, args, "the harness arguments come last");
}

/// A schema using every draft-07 validation keyword and every annotation keyword once.
fn draft07_schema() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "https://example.invalid/answer",
        "$comment": "every keyword once",
        "title": "answer",
        "description": "an answer",
        "default": {},
        "examples": [{}],
        "readOnly": false,
        "writeOnly": false,
        "definitions": {"s": {"type": "string", "minLength": 1, "maxLength": 3, "pattern": "^a"}},
        "$defs": {"n": {"type": "number", "minimum": 0, "maximum": 9, "exclusiveMinimum": 0, "exclusiveMaximum": 9, "multipleOf": 1}},
        "type": "object",
        "properties": {
            "s": {"$ref": "#/definitions/s"},
            "n": {"$ref": "#/$defs/n"},
            "e": {"enum": ["x"]},
            "c": {"const": "k"},
            "arr": {"type": "array", "items": {"type": "string"}, "minItems": 0, "maxItems": 2, "uniqueItems": true, "contains": {"type": "string"}},
            "tup": {"type": "array", "items": [{"type": "integer"}], "additionalItems": false},
        },
        "patternProperties": {"^p": {"type": "boolean"}},
        "additionalProperties": false,
        "required": ["s"],
        "minProperties": 1,
        "maxProperties": 9,
        "dependencies": {"s": ["n"], "n": {"required": ["e"]}},
        "propertyNames": {"pattern": "^[a-z]+$"},
        "if": {"required": ["s"]},
        "then": {"required": ["n"]},
        "else": {"not": {"required": ["c"]}},
        "allOf": [true],
        "anyOf": [{"type": "object"}],
        "oneOf": [{"type": "object"}, false],
    })
}

/// The keywords Claude Code does not enforce are named, wherever they are in the schema, each
/// once and sorted; data under `enum`, `const`, `default`, and `examples` holds no keywords.
#[test]
fn output_schema_keywords() {
    let adapter = ClaudeCode::new();
    let rows: [(&str, Value, &[&str]); 7] = [
        (
            "format",
            json!({"type": "object", "properties": {"e": {"type": "string", "format": "email"}}}),
            &["format"],
        ),
        (
            "a keyword of a later draft",
            json!({"type": "object", "properties": {"t": {"type": "array", "prefixItems": [{"type": "integer"}]}}}),
            &["prefixItems"],
        ),
        (
            "a custom keyword",
            json!({"type": "object", "properties": {"a": {"type": "string", "x-custom": 1}}}),
            &["x-custom"],
        ),
        (
            "the content keywords, once each and sorted",
            json!({"type": "object", "properties": {
                "a": {"type": "string", "contentEncoding": "base64", "contentMediaType": "image/png"},
                "b": {"type": "string", "format": "uri", "contentEncoding": "base64"},
            }}),
            &["contentEncoding", "contentMediaType", "format"],
        ),
        (
            "deep in subschemas of every kind",
            json!({
                "type": "object",
                "allOf": [{"properties": {"a": {"items": [{"not": {"format": "date"}}]}}}],
                "patternProperties": {"^x": {"additionalProperties": {"anyOf": [{"$defs": {"d": {"contentMediaType": "text/plain"}}}]}}},
                "dependencies": {"a": {"if": {"then": {"prefixItems": []}}}},
            }),
            &["contentMediaType", "format", "prefixItems"],
        ),
        (
            "data under enum, const, default, and examples",
            json!({"type": "object", "properties": {"a": {
                "enum": [{"format": "x"}],
                "const": {"prefixItems": 1},
                "default": {"x-custom": true},
                "examples": [{"contentEncoding": "b"}],
            }}}),
            &[],
        ),
        ("draft-07 keywords and annotations", draft07_schema(), &[]),
    ];
    for (name, schema, want) in rows {
        assert_eq!(adapter.check_output_schema(&schema), want, "{name}");
    }
}

#[test]
fn preparation_layout() {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "skills": ["review"],
    }))
    .expect("manifest");
    let files = [
        ("agent.json", manifest),
        ("instructions.md", b"Review the change.\n".to_vec()),
        (
            "skills/review/SKILL.md",
            b"---\nname: review\ndescription: d\n---\nbody\n".to_vec(),
        ),
    ];
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    let package = Package::from_tree(tree).expect("package");
    let skills = prepare_skills(&package).expect("skills");
    // Differs from the package's file: the adapter writes the text it is given.
    let given = b"Be brief.\n\nReview the change.\n";

    let prepared = ClaudeCode::new()
        .prepare(&PrepareInput {
            instructions: Some(Instructions {
                text: Cow::Borrowed(given),
                mode: InstructionsMode::Append,
            }),
            ..PrepareInput::test(&package, &skills)
        })
        .expect("prepared");

    assert!(prepared.settings.is_empty(), "{:?}", prepared.settings);
    let generation: Vec<(&str, Option<&[u8]>)> = prepared
        .generation
        .iter()
        .map(|(path, node)| {
            let contents = match node {
                Node::File(file) => Some(file.contents()),
                Node::Directory => None,
            };
            (path.as_str(), contents)
        })
        .collect();
    assert_eq!(
        generation,
        [
            ("instructions.md", Some(&given[..])),
            ("skills", None),
            ("skills/review", None),
            (
                "skills/review/SKILL.md",
                Some(&b"---\nname: review\ndescription: d\n---\nbody\n"[..])
            ),
        ]
    );
    assert_eq!(
        prepared.home,
        [
            HomeEntry::File {
                path: "settings.json".to_owned(),
                contents: br#"{"autoMemoryEnabled":false,"cleanupPeriodDays":99999,"syncClaudeAiSkills":false}"#.to_vec(),
                mode: 0o644,
            },
            HomeEntry::Link {
                path: "skills/review".to_owned(),
                target: RoleRef {
                    role: FileRole::Generation,
                    path: "skills/review".to_owned(),
                },
            },
        ]
    );
}

#[test]
fn preparation_layout_with_namespaces() {
    // `plugin-x` is a skill and `x` a namespace: their home paths differ in `-` and `_`.
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "namespaces": {"superpowers": ["brainstorming"], "x": ["commit"]},
        "skills": ["brainstorming", "commit", "plugin-x", "review"],
    }))
    .expect("manifest");
    let skill_md = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n").into_bytes();
    let files = [
        ("agent.json", manifest),
        ("skills/brainstorming/SKILL.md", skill_md("brainstorming")),
        ("skills/commit/SKILL.md", skill_md("commit")),
        ("skills/plugin-x/SKILL.md", skill_md("plugin-x")),
        ("skills/review/SKILL.md", skill_md("review")),
    ];
    let mut tree = Tree::new();
    for (path, contents) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    let package = Package::from_tree(tree).expect("package");
    let mut skills = prepare_skills(&package).expect("skills");
    // A run adds Pandra's own skill; it is in no manifest.
    skills
        .add(
            "pandra".parse().expect("a skill name"),
            &[("SKILL.md", &skill_md("pandra"))],
        )
        .expect("added");

    let prepared = ClaudeCode::new()
        .prepare(&PrepareInput::test(&package, &skills))
        .expect("prepared");

    let link = |path: &str, target: &str| HomeEntry::Link {
        path: path.to_owned(),
        target: RoleRef {
            role: FileRole::Generation,
            path: target.to_owned(),
        },
    };
    assert_eq!(
        prepared.home,
        [
            HomeEntry::File {
                path: "settings.json".to_owned(),
                contents: br#"{"autoMemoryEnabled":false,"cleanupPeriodDays":99999,"syncClaudeAiSkills":false}"#.to_vec(),
                mode: 0o644,
            },
            // `PreparedSkills.names`: the manifest's skills without a namespace, then the
            // added one.
            link("skills/plugin-x", "skills/plugin-x"),
            link("skills/review", "skills/review"),
            link("skills/pandra", "skills/pandra"),
            link("skills/plugin_superpowers", "plugins/superpowers"),
            link("skills/plugin_x", "plugins/x"),
        ]
    );
    // Each link leads to a directory of the generation; the layout is `prepare.rs`'s to pin.
    for target in [
        "skills/plugin-x",
        "skills/review",
        "skills/pandra",
        "plugins/superpowers",
        "plugins/x",
    ] {
        assert!(
            matches!(prepared.generation.get(target), Some(Node::Directory)),
            "{target} is not a directory of the generation"
        );
    }
}

#[test]
fn capabilities_by_version() {
    let adapter = ClaudeCode::new();

    let supported = adapter
        .parse_version(b"2.1.285 (Claude Code)\n")
        .expect("version");
    assert_eq!(adapter.version_policy().check(&supported), Ok(()));
    assert_eq!(
        adapter.capabilities(&supported),
        Capabilities {
            bypass_as_root: RootRule::RefusedUnless {
                variable: "IS_SANDBOX",
                value: "1",
            },
            owned_args: OWNED_ARGS,
            providers: &["anthropic"],
            structured_answers: StructuredAnswers::Native,
            // The oldest supported version runs the TUI too: its hooks block a turn by exiting
            // 2, and `onFailure`, which 2.1.295 added, only adds a block when one times out.
            interactions: &[
                InteractionMode::Headless,
                InteractionMode::Tui,
                InteractionMode::Acp,
            ],
            other_providers: false,
        }
    );

    let old = adapter
        .parse_version(b"2.1.284 (Claude Code)\n")
        .expect("version");
    let Err(VersionProblem::TooOld { lower_bound }) = adapter.version_policy().check(&old) else {
        panic!("2.1.284 is refused as too old");
    };
    assert_eq!(lower_bound.as_str(), "2.1.285");
}

#[test]
fn launch_flags_are_owned() {
    // A user's harness arguments may not repeat a flag the adapter passes, which the check
    // finds only in OWNED_ARGS.
    let env = env(&[]);
    let no_host_files = BTreeMap::new();
    let host = host_settings(br#"{"apiKeyHelper":"/bin/h"}"#);
    let launches = [
        launch(&LaunchInput {
            instructions: Some(InstructionsMode::Append),
            ..new_session(PermissionMode::Auto, &env, &no_host_files)
        }),
        launch(&LaunchInput {
            instructions: Some(InstructionsMode::Replace),
            ..new_session(PermissionMode::Bypass, &env, &host)
        }),
    ];
    for launched in launches {
        for arg in &launched.args {
            let LaunchArg::Text(arg) = arg else { continue };
            let arg = arg.to_str().expect("UTF-8 argument");
            let owned = if let Some(long) = arg.strip_prefix("--") {
                OWNED_ARGS
                    .iter()
                    .any(|owned| owned.long.strip_prefix("--") == Some(long))
            } else if let Some(short) = arg.strip_prefix('-') {
                OWNED_ARGS
                    .iter()
                    .any(|owned| owned.short.is_some_and(|c| short == c.to_string()))
            } else {
                continue;
            };
            assert!(owned, "{arg} is passed but not owned");
        }
    }
}

#[test]
fn the_model_list_is_the_aliases() {
    let ModelList::Fixed(models) = ClaudeCode::new().models(Path::new("/tmp/models")) else {
        panic!("Claude Code's list is fixed");
    };
    let names: Vec<&str> = models.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "best",
            "fable",
            "opus",
            "sonnet",
            "haiku",
            "sonnet[1m]",
            "opus[1m]",
            "opusplan"
        ]
    );
}
