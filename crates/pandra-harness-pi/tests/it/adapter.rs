//! The Pi adapter: its version rule, and how it launches Pi.

mod answer_tool;
mod hooks;
mod tui;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::Instructions as GivenInstructions;
use pandra_harness::{
    Adapter, ConversationStart, CredentialMethod, EnvValue, FileRole, HarnessVersion, HeaderValue,
    HomeEntry, HomeUpdate, LaunchArg, LaunchDescription, LaunchError, LaunchInput, LaunchPlace,
    LinkTarget, McpLaunchServer, McpLaunchTransport, PrepareInput, RemoteKind, RoleRef,
    VersionProblem, prepare_skills,
};
use pandra_harness_pi::Pi;
use pandra_package::{FileMode, Hook, Package, PackagePath, ServerName, Tree, to_canonical_vec};
use pandra_protocol::{
    DefaultModel, DefaultOrigin, Effort, HarnessKind, InstructionsMode, InteractionMode,
    PermissionMode, SessionId,
};
use serde_json::{Value, json};

#[test]
fn parses_pi_versions() {
    let pi = Pi::new();
    assert_eq!(
        pi.parse_version(b"1.5.2\n").expect("a bare version"),
        HarnessVersion::new(1, 5, 2)
    );
    assert_eq!(
        pi.parse_version(b" 1.5.3 \n1.5.4\n")
            .expect("the first line, trimmed"),
        HarnessVersion::new(1, 5, 3)
    );
    assert!(
        pi.parse_version(b"pi 1.5.2\n").is_err(),
        "a prefixed version"
    );
    let old = pi.parse_version(b"1.5.0\n").expect("a bare version");
    assert_eq!(
        pi.version_policy().check(&old),
        Err(VersionProblem::TooOld {
            lower_bound: HarnessVersion::new(1, 5, 1)
        })
    );
}

#[test]
fn conversation_file_takes_one_segment() {
    let pi = Pi::new();
    let session = |native: &str| {
        Some(RoleRef {
            role: FileRole::Home,
            path: format!("sessions/{native}.jsonl"),
        })
    };
    let rows = [
        (
            "0f8e7c3a-1111-4222-8333-444455556666",
            session("0f8e7c3a-1111-4222-8333-444455556666"),
        ),
        (
            "2026-11-12T22-30-16-306Z_01a1d1e1-6416-730e-9454-16084d4f6b83",
            session("2026-11-12T22-30-16-306Z_01a1d1e1-6416-730e-9454-16084d4f6b83"),
        ),
        ("a..b", session("a..b")),
        ("a/b", None),
        ("..", None),
        (".x", None),
        ("x.", None),
        ("", None),
    ];
    for (native, want) in rows {
        assert_eq!(pi.conversation_file(native), want, "{native:?}");
    }
}

/// The session every launch here starts, and its ID in UUID form.
fn session() -> SessionId {
    SessionId::from_random_bytes([0x11; 16])
}
const SESSION_FILE: &str = "sessions/11111111-1111-4111-9111-111111111111.jsonl";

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

fn role(role: FileRole, path: &str) -> LaunchArg {
    LaunchArg::Path(RoleRef {
        role,
        path: path.to_owned(),
    })
}

/// What a launch varies by in these tests.
#[derive(Default)]
struct Ask<'a> {
    features: &'a [String],
    /// The run gets the user's skills (`skill-sources` holds `home`).
    home_skills: bool,
    provider: Option<&'a str>,
    model: Option<&'a str>,
    credential: Option<&'static CredentialMethod>,
    host_files: BTreeMap<&'static str, Vec<u8>>,
    conversation: Option<ConversationStart>,
    mcp: &'a [McpLaunchServer],
    answer_server: Option<&'a ServerName>,
    instructions: Instructions,
    effort: Option<Effort>,
    /// The run's permission mode, `bypass` when `None`.
    permission: Option<PermissionMode>,
    harness_args: &'a [OsString],
    place: LaunchPlace,
    hooks: &'a [Hook],
}

/// The package's instructions and their mode.
#[derive(Debug, Default, Clone, Copy)]
enum Instructions {
    #[default]
    Appended,
    Replacing,
    Absent,
}

fn launch(ask: &Ask<'_>, snapshot: &EnvVars) -> Result<LaunchDescription, LaunchError> {
    let input = LaunchInput {
        instructions: match ask.instructions {
            Instructions::Appended => Some(InstructionsMode::Append),
            Instructions::Replacing => Some(InstructionsMode::Replace),
            Instructions::Absent => None,
        },
        model: ask.model,
        effort: ask.effort,
        provider: ask.provider,
        harness_args: ask.harness_args,
        credential: ask.credential,
        features: ask.features,
        mcp: ask.mcp,
        answer_server: ask.answer_server,
        home_skills: ask.home_skills,
        place: ask.place,
        hooks: ask.hooks,
        ..LaunchInput::new(
            ask.conversation
                .clone()
                .unwrap_or(ConversationStart::New { session: session() }),
            InteractionMode::Headless,
            ask.permission.unwrap_or(PermissionMode::Bypass),
            snapshot,
            &ask.host_files,
        )
    };
    Pi::new()
        .launch(&input)
        .map(|launch| launch.into_driven().expect("a driven launch").0)
}

/// The hooks of a package, as its manifest holds them.
fn package_hooks(hooks: Value) -> Vec<Hook> {
    serde_json::from_value(hooks).expect("hooks")
}

/// The home's `mcp.json`, a link to the run's file, which every launch makes.
fn mcp_link() -> HomeUpdate {
    HomeUpdate::Link {
        path: "mcp.json".to_owned(),
        target: LinkTarget::Role(RoleRef {
            role: FileRole::Run,
            path: "mcp.json".to_owned(),
        }),
    }
}

fn link(file: &str, target: &str) -> HomeUpdate {
    HomeUpdate::Link {
        path: file.to_owned(),
        target: LinkTarget::Host(PathBuf::from(target)),
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one row per launch the table names")]
fn launch_arguments() {
    let snapshot = env(&[("HOME", "/home/u"), ("PI_CODING_AGENT_DIR", "/pi")]);
    let pi = Pi::new();
    let ids: Vec<&'static str> = pi
        .host_files(&snapshot, Path::new("/home/u"))
        .iter()
        .map(|file| file.id)
        .collect();
    let [settings, auth, models] = ids.as_slice() else {
        panic!("three host files: {ids:?}");
    };
    let logins: BTreeMap<&'static str, Vec<u8>> =
        [(*auth, Vec::new()), (*models, Vec::new())].into();
    let defaults: BTreeMap<&'static str, Vec<u8>> = [(
        *settings,
        br#"{"defaultProvider":"openai","defaultModel":"gpt-5"}"#.to_vec(),
    )]
    .into();
    let openai = pi
        .rules()
        .credential_methods
        .iter()
        .find(|method| method.variable == "OPENAI_API_KEY")
        .expect("Pi takes an OpenAI key");
    let model_catalog = ["model-catalog".to_owned()];
    let both_links = vec![
        link("auth.json", "/pi/auth.json"),
        link("models.json", "/pi/models.json"),
    ];
    // Neither file exists: `auth.json` is linked all the same, so a first sign-in inside the run
    // writes the user's file, and `models.json` is not.
    let auth_only = vec![link("auth.json", "/pi/auth.json")];
    let rows: Vec<(&str, Ask<'_>, Vec<LaunchArg>, Vec<HomeUpdate>)> = vec![
        (
            "no features",
            Ask::default(),
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only.clone(),
        ),
        (
            "model-catalog",
            Ask {
                features: &model_catalog,
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
            ],
            auth_only.clone(),
        ),
        (
            "the user's skills",
            Ask {
                home_skills: true,
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only.clone(),
        ),
        (
            "a credential with a model and no provider",
            Ask {
                model: Some("gpt-5"),
                credential: Some(openai),
                host_files: logins.clone(),
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--provider"),
                text("openai"),
                text("--model"),
                text("gpt-5"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            Vec::new(),
        ),
        (
            "another provider with a host login",
            Ask {
                provider: Some("openai-codex"),
                model: Some("gpt-6.1-sol"),
                host_files: logins.clone(),
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--provider"),
                text("openai-codex"),
                text("--model"),
                text("gpt-6.1-sol"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            both_links,
        ),
        (
            "instructions in place of Pi's",
            Ask {
                instructions: Instructions::Replacing,
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only.clone(),
        ),
        (
            "no instructions",
            Ask {
                instructions: Instructions::Absent,
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only.clone(),
        ),
        (
            "an effort",
            Ask {
                effort: Some(Effort::High),
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--thinking"),
                text("high"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only.clone(),
        ),
        (
            "host defaults are not read by the launch",
            Ask {
                host_files: defaults,
                ..Ask::default()
            },
            vec![
                text("--mode"),
                text("rpc"),
                text("-nc"),
                text("-na"),
                text("-ns"),
                text("-np"),
                text("--session-dir"),
                role(FileRole::Home, "sessions"),
                text("--session"),
                role(FileRole::Home, SESSION_FILE),
                text("--append-system-prompt"),
                role(FileRole::Generation, "instructions.md"),
                text("--skill"),
                role(FileRole::Generation, "skills"),
                text("--skill"),
                role(FileRole::Generation, "plugins"),
                text("--offline"),
            ],
            auth_only,
        ),
    ];
    for (name, ask, want_args, want_links) in rows {
        let description = launch(&ask, &snapshot).expect(name);
        assert_eq!(description.args, want_args, "{name}");
        let mut links = vec![mcp_link()];
        links.extend(want_links);
        assert_eq!(description.home_updates, links, "{name}");
        assert_eq!(
            description.env,
            [
                (
                    OsString::from("PI_CODING_AGENT_DIR"),
                    role(FileRole::Home, "")
                ),
                (OsString::from("PI_SKIP_VERSION_CHECK"), text("1")),
            ],
            "{name}"
        );
    }
}

/// A launch for a guest turns Pi's telemetry off, whatever the user's own value; a launch on the
/// host sets nothing, so the user's value passes.
#[test]
fn a_guest_launch_turns_telemetry_off() {
    let snapshot = env(&[("HOME", "/home/u"), ("PI_TELEMETRY", "1")]);
    let host = vec![
        ("PI_CODING_AGENT_DIR".into(), role(FileRole::Home, "")),
        ("PI_SKIP_VERSION_CHECK".into(), text("1")),
    ];
    let mut guest = host.clone();
    guest.push(("PI_TELEMETRY".into(), text("0")));

    for (place, expected) in [(LaunchPlace::Host, host), (LaunchPlace::Guest, guest)] {
        let launched = launch(
            &Ask {
                place,
                ..Ask::default()
            },
            &snapshot,
        )
        .expect("launched");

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
    assert_eq!(Pi::new().guest_env(), ["PI_TELEMETRY"]);
}

#[test]
fn resume_arguments() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let resume = |native: &str| Ask {
        conversation: Some(ConversationStart::Resume {
            session: session(),
            native: native.to_owned(),
        }),
        ..Ask::default()
    };
    let native = "2026-11-12T22-30-16-306Z_01a1d1e1-6416-730e-9454-16084d4f6b83";
    let description = launch(&resume(native), &snapshot).expect("a resume");
    assert_eq!(
        description.args,
        vec![
            text("--mode"),
            text("rpc"),
            text("-nc"),
            text("-na"),
            text("-ns"),
            text("-np"),
            text("--session-dir"),
            role(FileRole::Home, "sessions"),
            text("--session"),
            role(
                FileRole::Home,
                "sessions/2026-11-12T22-30-16-306Z_01a1d1e1-6416-730e-9454-16084d4f6b83.jsonl"
            ),
            text("--append-system-prompt"),
            role(FileRole::Generation, "instructions.md"),
            text("--skill"),
            role(FileRole::Generation, "skills"),
            text("--skill"),
            role(FileRole::Generation, "plugins"),
            text("--offline"),
        ]
    );
    for native in ["a/b", ".."] {
        assert_eq!(
            launch(&resume(native), &snapshot),
            Err(LaunchError::InvalidConversation {
                native: native.to_owned()
            }),
            "{native}"
        );
    }
}

#[test]
fn preparation_layout() {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "namespaces": {"superpowers": ["brainstorming"]},
        "skills": ["brainstorming", "review"],
    }))
    .expect("manifest");
    let files = [
        ("agent.json", manifest),
        ("instructions.md", b"Review the change.\n".to_vec()),
        (
            "skills/review/SKILL.md",
            b"---\nname: review\ndescription: d\n---\nbody\n".to_vec(),
        ),
        (
            "skills/brainstorming/SKILL.md",
            b"---\nname: brainstorming\ndescription: d\n---\n".to_vec(),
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
    let prepare = |settings: &BTreeMap<String, Value>| {
        Pi::new()
            .prepare(&PrepareInput {
                harness_settings: settings,
                instructions: Some(GivenInstructions {
                    text: Cow::Borrowed(given),
                    mode: InstructionsMode::Append,
                }),
                ..PrepareInput::test(&package, &skills)
            })
            .expect("prepared")
    };
    let prepared = prepare(&BTreeMap::new());
    let instructions = prepared
        .generation
        .file("instructions.md")
        .expect("the instructions");
    assert_eq!(instructions.contents(), given);
    let generation: Vec<&str> = prepared
        .generation
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        generation,
        [
            "instructions.md",
            // The directory the launch passes to the second `--skill`.
            "plugins",
            "plugins/superpowers",
            "plugins/superpowers/.claude-plugin",
            "plugins/superpowers/.claude-plugin/plugin.json",
            "plugins/superpowers/skills",
            "plugins/superpowers/skills/brainstorming",
            "plugins/superpowers/skills/brainstorming/SKILL.md",
            "skills",
            "skills/review",
            "skills/review/SKILL.md"
        ]
    );
    assert_eq!(prepared.home, []);
    let settings: BTreeMap<String, Value> = [
        ("theme".to_owned(), json!("dark")),
        ("sessionDir".to_owned(), json!("/elsewhere")),
    ]
    .into();
    assert_eq!(
        prepare(&settings).home,
        [HomeEntry::File {
            path: "settings.json".to_owned(),
            contents: br#"{"sessionDir":"/elsewhere","theme":"dark"}"#.to_vec(),
            mode: 0o600,
        }]
    );
}

#[test]
fn a_package_without_skills_still_gets_both_directories() {
    // A package without skills, as at the maximum depth, where Pandra adds none of its own: Pi
    // is still given both directories, and they exist.
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        manifest,
        FileMode::Regular,
    )
    .expect("insert");
    let bare = Package::from_tree(tree).expect("package");
    let bare_skills = prepare_skills(&bare).expect("skills");
    let prepared = Pi::new()
        .prepare(&PrepareInput::test(&bare, &bare_skills))
        .expect("prepared");
    let generation: Vec<&str> = prepared
        .generation
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(generation, ["plugins", "skills"]);
}

#[test]
fn mcp_file_escapes_values() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let name = |name: &str| name.parse::<ServerName>().expect("a server name");
    let servers = [
        McpLaunchServer {
            name: name("local"),
            transport: McpLaunchTransport::Stdio {
                program: "/usr/bin/runner".to_owned(),
                args: vec!["a~b".to_owned(), "$HOME".to_owned()],
                env: vec![
                    ("CMD".to_owned(), EnvValue::Text("!echo x".to_owned())),
                    ("HOME_TEXT".to_owned(), EnvValue::Text("$HOME".to_owned())),
                    ("BRACES".to_owned(), EnvValue::Text("a${A}b".to_owned())),
                    (
                        "TOKEN".to_owned(),
                        EnvValue::Reference {
                            variable: "PANDRA_MCP_S1".to_owned(),
                        },
                    ),
                ],
            },
        },
        McpLaunchServer {
            name: name("remote"),
            transport: McpLaunchTransport::Remote {
                kind: RemoteKind::StreamableHttp,
                url: "https://mcp.example/x?a=$b".to_owned(),
                headers: vec![
                    ("X-Text".to_owned(), HeaderValue::Text("!x $y".to_owned())),
                    (
                        "Authorization".to_owned(),
                        HeaderValue::EnvReference {
                            variable: "PANDRA_MCP_S2".to_owned(),
                        },
                    ),
                ],
            },
        },
    ];
    let ask = Ask {
        mcp: &servers,
        ..Ask::default()
    };
    let description = launch(&ask, &snapshot).expect("a launch");
    let [file] = description.files.as_slice() else {
        panic!("one file: {:?}", description.files);
    };
    assert_eq!((file.path.as_str(), file.mode), ("mcp.json", 0o600));
    let document: Value = serde_json::from_slice(&file.contents).expect("JSON");
    assert_eq!(
        document,
        json!({"mcpServers": {
            "local": {
                "command": "/usr/bin/runner",
                "args": ["a~b", "$HOME"],
                "env": {
                    "CMD": "$!echo x",
                    "HOME_TEXT": "$$HOME",
                    "BRACES": "a$${A}b",
                    "TOKEN": "${PANDRA_MCP_S1}",
                },
            },
            "remote": {
                "type": "http",
                "url": "https://mcp.example/x?a=$b",
                "headers": {"X-Text": "$!x $$y", "Authorization": "${PANDRA_MCP_S2}"},
            },
        }})
    );
    assert_eq!(
        description.home_updates,
        [mcp_link(), link("auth.json", "/home/u/.pi/agent/auth.json")]
    );
}

#[test]
fn default_model_is_one_pair() {
    let snapshot = env(&[("HOME", "/home/u"), ("PI_CODING_AGENT_DIR", "/pi")]);
    let pi = Pi::new();
    let id = pi.host_files(&snapshot, Path::new("/home/u"))[0].id;
    let host =
        |text: &str| -> BTreeMap<&'static str, Vec<u8>> { [(id, text.as_bytes().to_vec())].into() };
    let settings = |pairs: &[(&str, &str)]| -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), json!(value)))
            .collect()
    };
    let both = r#"{"defaultProvider":"anthropic","defaultModel":"claude-x","theme":"dark"}"#;
    let pair = |provider: &str, model: &str, origin: DefaultOrigin| {
        Some(DefaultModel {
            kind: HarnessKind::Pi,
            provider: provider.to_owned(),
            model: model.to_owned(),
            origin,
        })
    };
    let rows = [
        (
            "the configuration's pair beside other host values",
            settings(&[
                ("defaultProvider", "openai"),
                ("defaultModel", "gpt-5"),
                ("theme", "x"),
            ]),
            host(both),
            pair("openai", "gpt-5", DefaultOrigin::Configuration),
        ),
        (
            "only defaultModel in the configuration, over a complete host pair",
            settings(&[("defaultModel", "gpt-5")]),
            host(both),
            None,
        ),
        (
            "only defaultProvider in the host file",
            BTreeMap::new(),
            host(r#"{"defaultProvider":"anthropic"}"#),
            None,
        ),
        (
            "the host file's pair",
            BTreeMap::new(),
            host(both),
            pair(
                "anthropic",
                "claude-x",
                DefaultOrigin::HostSettings(PathBuf::from("/pi/settings.json")),
            ),
        ),
        (
            "the host file's pair after a byte order mark, which Pi drops",
            BTreeMap::new(),
            host(&format!("\u{feff}{both}")),
            pair(
                "anthropic",
                "claude-x",
                DefaultOrigin::HostSettings(PathBuf::from("/pi/settings.json")),
            ),
        ),
    ];
    for (name, configured, files, want) in rows {
        assert_eq!(
            pi.default_model(&configured, &snapshot, Path::new("/home/u"), &files),
            want,
            "{name}"
        );
    }
}

#[test]
fn read_only_runs_with_only_the_tools_that_read() {
    let snapshot = env(&[("HOME", "/home/u")]);
    let user = [OsString::from("--verbose")];
    let args = |permission| {
        let ask = Ask {
            permission: Some(permission),
            harness_args: &user,
            ..Ask::default()
        };
        launch(&ask, &snapshot).map(|description| description.args)
    };
    let read_only = args(PermissionMode::ReadOnly).expect("read-only launches");
    let tools = read_only
        .iter()
        .position(|arg| *arg == text("--tools"))
        .expect("--tools in read-only");
    assert_eq!(read_only[tools + 1], text("read,grep,find,ls"));
    assert_eq!(
        read_only.last(),
        Some(&text("--verbose")),
        "the user's arguments come last"
    );
    let bypass = args(PermissionMode::Bypass).expect("bypass launches");
    assert!(!bypass.contains(&text("--tools")), "{bypass:?}");
    let error = args(PermissionMode::Auto).expect_err("Pi has no checks");
    assert!(
        matches!(error, LaunchError::Unsupported { .. }),
        "{error:?}"
    );
}

#[test]
fn host_files_are_where_pi_finds_them() {
    let rows = [
        ("set", Some("/pi"), "/pi/settings.json"),
        ("under the home", Some("~/pi"), "/home/u/pi/settings.json"),
        (
            "empty, which Pi reads as unset",
            Some(""),
            "/home/u/.pi/agent/settings.json",
        ),
        ("unset", None, "/home/u/.pi/agent/settings.json"),
    ];
    for (name, dir, want) in rows {
        let mut pairs = vec![("HOME", "/home/u")];
        pairs.extend(dir.map(|dir| ("PI_CODING_AGENT_DIR", dir)));
        let files = Pi::new().host_files(&env(&pairs), Path::new("/home/u"));
        assert_eq!(files[0].path, PathBuf::from(want), "{name}");
    }
}

/// The adapter reports both directories the launch passes to `--skill`, which `launch_arguments`
/// pins, so a read below either is titled by its skill.
#[test]
fn the_skill_dirs_are_the_generation_s_skills_and_plugins() {
    let generation = |path: &str| RoleRef {
        role: FileRole::Generation,
        path: path.to_owned(),
    };

    assert_eq!(
        Pi::new().skill_dirs(),
        [generation("skills"), generation("plugins")]
    );
}

/// A launch in a guest without a target credential links none of the host's login files: the
/// guest's own `auth.json` holds a placeholder instead.
#[test]
fn a_guest_launch_links_no_host_login() {
    let snapshot = env(&[("HOME", "/home/u"), ("PI_CODING_AGENT_DIR", "/pi")]);
    let ids: Vec<&'static str> = Pi::new()
        .host_files(&snapshot, Path::new("/home/u"))
        .iter()
        .map(|file| file.id)
        .collect();
    let logins: BTreeMap<&'static str, Vec<u8>> =
        [(ids[1], Vec::new()), (ids[2], Vec::new())].into();
    let both_links = vec![
        mcp_link(),
        link("auth.json", "/pi/auth.json"),
        link("models.json", "/pi/models.json"),
    ];

    for (place, links) in [
        (LaunchPlace::Host, both_links),
        (LaunchPlace::Guest, vec![mcp_link()]),
    ] {
        let launched = launch(
            &Ask {
                place,
                host_files: logins.clone(),
                ..Ask::default()
            },
            &snapshot,
        )
        .expect("launched");

        assert_eq!(launched.home_updates, links, "{place:?}");
    }
}
