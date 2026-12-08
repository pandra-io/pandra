//! Reading the whole model: the specification's example and every section and source form.

use std::path::PathBuf;

use pandra_config::{
    AgentSettings, AllowedDestination, HarnessDownloads, LogicalSecret, ValueSpec, WrittenValue,
};
use pandra_package::MethodId;
use pandra_protocol::{Effort, HarnessKind, InstructionsMode, PermissionMode};
use pandra_secrets::{AwsSecret, StoreKind, ValueSource};
use serde_json::json;

use super::{EXAMPLE, NOTIFIER, configuration, secret};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one example file, checked value by value"
)]
fn spec_example_parses_with_origins() {
    let (written, config) = configuration(EXAMPLE);
    let defaults_target = config.defaults.target.as_ref().expect("defaults.target");
    assert_eq!(
        (defaults_target.value.as_str(), defaults_target.at.line),
        ("claude", 2)
    );
    assert_eq!(&*defaults_target.at.file, written.file.as_path());
    let work = &config.target("claude-work").expect("claude-work").value;
    let model = work.model.as_ref().expect("model");
    assert_eq!(
        (model.value.as_str(), model.at.line),
        ("claude-opus-5-5", 12)
    );
    let token = &work.env["CLAUDE_CODE_OAUTH_TOKEN"];
    assert_eq!(
        (&token.value, token.at.line),
        (
            &ValueSpec::Secret {
                name: secret("claude-work-token"),
                format: None
            },
            13
        )
    );

    let claude = config
        .harness_settings(HarnessKind::ClaudeCode)
        .expect("claude-code settings");
    let telemetry = &claude.env["DISABLE_TELEMETRY"];
    assert_eq!((telemetry.value.as_str(), telemetry.at.line), ("1", 16));
    let codex = config
        .harness_settings(HarnessKind::Codex)
        .expect("codex settings");
    let version = codex.version.as_ref().expect("version");
    assert_eq!((version.value.as_str(), version.at.line), ("0.167.0", 19));
    assert_eq!(
        codex.settings["analytics"].value,
        json!({ "enabled": false })
    );
    assert_eq!(
        codex.settings["feedback"].value,
        json!({ "enabled": false })
    );

    assert_eq!(
        config
            .secret(&secret("slack-token"))
            .expect("slack-token")
            .value
            .source,
        ValueSource::OnePassword {
            reference: "op://Work/Slack/token".into(),
            account: None
        }
    );
    assert_eq!(
        config
            .secret(&secret("claude-work-token"))
            .expect("claude-work-token")
            .value
            .source,
        ValueSource::Keychain {
            service: "pandra".into(),
            account: "claude-work-token".into()
        }
    );

    let notifier = config.agent(NOTIFIER).expect("notifier");
    let target = notifier.value.target.as_ref().expect("target");
    assert_eq!((target.value.as_str(), target.at.line), ("claude-work", 42));
    assert_eq!(
        notifier.value.env["SLACK_CHANNEL"].value,
        ValueSpec::Literal("alerts".into())
    );
    assert_eq!(notifier.value.mcp["slack"].value, "slack-work");

    let record = |identity: &str| {
        let located = &config.allowed_servers[identity]["slack"];
        (located.value.destination.clone(), located.at.line)
    };
    assert_eq!(
        record(NOTIFIER),
        (
            AllowedDestination::Url("https://mcp.slack.com/mcp".into()),
            50
        )
    );
    assert_eq!(
        record("ghcr.io/acme/reporter"),
        (
            AllowedDestination::Method {
                id: MethodId::from("npm:@acme/slack-mcp"),
                arguments: Vec::new(),
            },
            54
        )
    );

    assert_eq!(
        config.values[0],
        WrittenValue {
            key: "defaults.target".into(),
            value: json!("claude"),
            text: "\"claude\"".into(),
            line: 2,
        }
    );
    assert_eq!(
        config.values[5],
        WrittenValue {
            key: "targets.claude-work.env.CLAUDE_CODE_OAUTH_TOKEN".into(),
            value: json!({ "secret": "claude-work-token" }),
            text: "{ secret = \"claude-work-token\" }".into(),
            line: 13,
        }
    );
    // One entry per written leaf: an inline table counts once.
    assert_eq!(config.values.len(), 27);
    let lines: Vec<u32> = config.values.iter().map(|value| value.line).collect();
    assert!(lines.is_sorted(), "values in file order: {lines:?}");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one file with every section and source form"
)]
fn every_section_and_source_form() {
    let (written, config) = configuration(
        r#"[defaults]
permission-mode = "bypass"
[defaults.env]
HTTPS_PROXY = "http://p:1"
[targets.t]
harness = "claude-code"
provider = "anthropic"
model = "m"
effort = "high"
args = ["--add-dir", "/x"]
harness-features = ["other-sessions"]
env.ANTHROPIC_API_KEY = { secret = "k" }
env.ANTHROPIC_BASE_URL = "https://g.example"
env.TOK = { secret = "k" }
[harnesses]
downloads = "manual"
[harnesses.claude-code]
path = "bin/claude"
secret-proxy = false
[runners]
npx = "/opt/npx"
[nested]
max-depth = 2
[fnox]
path = "~/fnox"
[secrets.k]
keychain = { service = "pandra", account = "a" }
[secrets.b]
bitwarden = "Deploy/token"
[secrets.a]
aws-secrets-manager = { name = "prod/api", region = "ap-northeast-1" }
profile = "p"
json-key = "pw"
[secrets.a2]
aws-secrets-manager = "arn:aws:secretsmanager:eu-west-1:123456789012:secret:x-AbC"
profile = "p2"
json-key = "token"
[secrets.e]
env = "CI_TOKEN"
[secrets.f]
file = "secrets/key"
[secrets.c]
command = "gh auth token"
[secrets.o]
1password = { reference = "op://V/I/f", account = "acme.1password.com" }
[agents."a"]
permission-mode = "auto"
instructions-mode = "replace"
env.X = { secret = "k" }
"#,
    );
    let dir = written.dir.path();
    assert_eq!(
        config.defaults.permission.as_ref().map(|p| p.value),
        Some(PermissionMode::Bypass)
    );
    assert_eq!(config.defaults.env["HTTPS_PROXY"].value, "http://p:1");

    let target = &config.target("t").expect("t").value;
    assert_eq!(target.harness.value, HarnessKind::ClaudeCode);
    assert_eq!(
        target.provider.as_ref().map(|p| p.value.as_str()),
        Some("anthropic")
    );
    assert_eq!(target.model.as_ref().map(|m| m.value.as_str()), Some("m"));
    assert_eq!(target.effort.as_ref().map(|e| e.value), Some(Effort::High));
    assert_eq!(
        target.args.as_ref().map(|a| a.value.clone()),
        Some(vec!["--add-dir".to_owned(), "/x".to_owned()])
    );
    assert_eq!(
        target.harness_features.as_ref().map(|f| f.value.clone()),
        Some(vec!["other-sessions".to_owned()])
    );
    assert_eq!(
        target.env["ANTHROPIC_API_KEY"].value,
        ValueSpec::Secret {
            name: secret("k"),
            format: None
        }
    );
    assert_eq!(
        target.env["ANTHROPIC_BASE_URL"].value,
        ValueSpec::Literal("https://g.example".into())
    );
    assert_eq!(
        target.env["TOK"].value,
        ValueSpec::Secret {
            name: secret("k"),
            format: None
        }
    );

    assert_eq!(config.harness_downloads(), HarnessDownloads::Manual);
    let claude = config
        .harness_settings(HarnessKind::ClaudeCode)
        .expect("claude-code");
    assert_eq!(
        claude.path.as_ref().map(|p| p.value.clone()),
        Some(PathBuf::from("bin/claude"))
    );
    assert_eq!(claude.secret_proxy.as_ref().map(|s| s.value), Some(false));
    assert_eq!(config.runners["npx"].value, PathBuf::from("/opt/npx"));
    assert_eq!(config.nested.max_depth.as_ref().map(|d| d.value), Some(2));
    assert_eq!(
        config.fnox.path.as_ref().map(|p| p.value.clone()),
        Some(PathBuf::from("/home/user/fnox"))
    );

    let source = |name: &str| {
        config
            .secret(&secret(name))
            .expect(name)
            .value
            .source
            .clone()
    };
    assert_eq!(
        source("k"),
        ValueSource::Keychain {
            service: "pandra".into(),
            account: "a".into()
        }
    );
    assert_eq!(
        source("b"),
        ValueSource::Bitwarden {
            item: "Deploy".into(),
            field: Some("token".into())
        }
    );
    assert_eq!(
        source("a"),
        ValueSource::AwsSecretsManager {
            secret: AwsSecret::Named {
                name: "prod/api".into(),
                region: "ap-northeast-1".into()
            },
            json_key: Some("pw".into()),
            profile: Some("p".into()),
        }
    );
    assert_eq!(
        source("a2"),
        ValueSource::AwsSecretsManager {
            secret: AwsSecret::Arn(
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:x-AbC".into()
            ),
            json_key: Some("token".into()),
            profile: Some("p2".into()),
        }
    );
    assert_eq!(
        config.secret(&secret("e")).expect("e").value,
        LogicalSecret {
            name: secret("e"),
            source: ValueSource::Env {
                var: "CI_TOKEN".into()
            },
            env: Some("CI_TOKEN".into()),
        }
    );
    assert_eq!(
        source("f"),
        ValueSource::File {
            path: dir.join("secrets/key")
        }
    );
    assert_eq!(
        source("c"),
        ValueSource::Command {
            command: "gh auth token".into()
        }
    );
    assert_eq!(
        source("o"),
        ValueSource::OnePassword {
            reference: "op://V/I/f".into(),
            account: Some("acme.1password.com".into())
        }
    );
    let agent: &AgentSettings = &config.agent("a").expect("agent a").value;
    assert_eq!(
        agent.permission.as_ref().map(|p| p.value),
        Some(PermissionMode::Auto)
    );
    assert_eq!(
        agent
            .instructions_mode
            .as_ref()
            .map(|mode| (mode.value, mode.at.line)),
        Some((InstructionsMode::Replace, 48))
    );
    let (_without, other) = configuration("[agents.\"b\"]\npermission-mode = \"auto\"\n");
    assert_eq!(
        other.agent("b").expect("agent b").value.instructions_mode,
        None
    );
    assert_eq!(
        agent.env["X"].value,
        ValueSpec::Secret {
            name: secret("k"),
            format: None
        }
    );
    assert_eq!(
        config.store_kinds().into_iter().collect::<Vec<_>>(),
        [
            StoreKind::Keychain,
            StoreKind::Env,
            StoreKind::File,
            StoreKind::Command,
            StoreKind::OnePassword,
            StoreKind::Bitwarden,
            StoreKind::AwsSecretsManager,
        ]
    );
}

#[test]
fn earlier_readers_still_answer() {
    let (_written, config) = configuration(EXAMPLE);
    assert!(config.uses_name(NOTIFIER));
    assert!(config.uses_name("ghcr.io/acme/reporter"));
    assert!(!config.uses_name("ghcr.io/acme/other"));
    assert_eq!(
        config.settings_for(NOTIFIER),
        [
            "allowed-servers.slack",
            "env.SLACK_CHANNEL",
            "mcp.slack",
            "target"
        ]
    );
    let (_written, config) =
        configuration("[agents.\"reviewer\"]\ninstructions-mode = \"replace\"\n");
    assert_eq!(config.settings_for("reviewer"), ["instructions-mode"]);
    let (_written, config) = configuration(
        "[agents.\"vm\"]\nbackend = \"vm\"\nvm = { cpus = 4, memory = \"2GiB\", image = \"r.test/a:1\" }\n",
    );
    assert_eq!(
        config.settings_for("vm"),
        ["backend", "vm.cpus", "vm.image", "vm.memory"]
    );
}
