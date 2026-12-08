//! What `config set` does with a key: its kind, and how VALUE is read for that kind.

use pandra_config::{KeyKind, KeyPath, KeyRule, ListKind, check_list_value, parse_value, rule_for};
use toml_edit::{Array, Value};

fn key(text: &str) -> KeyPath {
    KeyPath::parse(text).expect("a key path")
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn rule_rows() {
    let rows = [
        ("allowed-servers.\"x\".s.url", KeyRule::AllowedServers),
        ("allowed-servers", KeyRule::AllowedServers),
        (
            "targets.work.args",
            KeyRule::Settable(KeyKind::List(ListKind::Args)),
        ),
        (
            "targets.work.harness-features",
            KeyRule::Settable(KeyKind::List(ListKind::HarnessFeatures)),
        ),
        (
            "defaults.instruction-sources",
            KeyRule::Settable(KeyKind::List(ListKind::InstructionSources)),
        ),
        (
            "defaults.skill-sources",
            KeyRule::Settable(KeyKind::List(ListKind::SkillSources)),
        ),
        (
            "agents.\"a\".instruction-sources",
            KeyRule::Settable(KeyKind::List(ListKind::InstructionSources)),
        ),
        (
            "agents.\"a\".skill-sources",
            KeyRule::Settable(KeyKind::List(ListKind::SkillSources)),
        ),
        (
            "harnesses.claude-code.settings.permissions.allow",
            KeyRule::Settable(KeyKind::HarnessSetting),
        ),
        ("targets.work.model", KeyRule::Settable(KeyKind::Str)),
        (
            "targets.work.harness",
            KeyRule::Settable(KeyKind::Enum(&[
                "claude-code",
                "codex",
                "pi",
                "antigravity",
            ])),
        ),
        ("nested.max-depth", KeyRule::Settable(KeyKind::Integer)),
        ("console.mouse", KeyRule::Settable(KeyKind::Bool)),
        // `harnesses.*.secret-proxy` comes before the generic string rows.
        (
            "harnesses.codex.secret-proxy",
            KeyRule::Settable(KeyKind::Bool),
        ),
        (
            "harnesses.pi.permission-mode",
            KeyRule::Settable(KeyKind::Enum(&["auto", "bypass", "read-only"])),
        ),
        ("defaults.permission", KeyRule::Unknown),
        ("defaults.hooks", KeyRule::Settable(KeyKind::Bool)),
        ("agents.\"a\".hooks", KeyRule::Settable(KeyKind::Bool)),
        (
            "agents.\"a\".env.X",
            KeyRule::Settable(KeyKind::SecretRefOrStr),
        ),
        (
            "agents.\"a\".instructions-mode",
            KeyRule::Settable(KeyKind::Enum(&["append", "replace"])),
        ),
        (
            "defaults.backend",
            KeyRule::Settable(KeyKind::Enum(&["host", "vm"])),
        ),
        (
            "agents.\"a\".backend",
            KeyRule::Settable(KeyKind::Enum(&["host", "vm"])),
        ),
        ("vm.cpus", KeyRule::Settable(KeyKind::Integer)),
        ("agents.\"a\".vm.cpus", KeyRule::Settable(KeyKind::Integer)),
        ("vm.image", KeyRule::Settable(KeyKind::Str)),
        ("vm.memory", KeyRule::Settable(KeyKind::Str)),
        ("vm.kernel", KeyRule::Settable(KeyKind::Str)),
        ("vm.guest", KeyRule::Settable(KeyKind::Str)),
        ("agents.\"a\".vm.image", KeyRule::Settable(KeyKind::Str)),
        ("agents.\"a\".vm.memory", KeyRule::Settable(KeyKind::Str)),
        ("agents.\"a\".vm.kernel", KeyRule::Unknown),
        (
            "vm.ports",
            KeyRule::Settable(KeyKind::List(ListKind::Ports)),
        ),
        (
            "agents.\"x\".vm.ports",
            KeyRule::Settable(KeyKind::List(ListKind::Ports)),
        ),
        (
            "vm.tokens.github.hosts",
            KeyRule::Settable(KeyKind::List(ListKind::TokenHosts)),
        ),
        (
            "agents.\"x\".vm.tokens.github.hosts",
            KeyRule::Settable(KeyKind::List(ListKind::TokenHosts)),
        ),
        ("vm.tokens.github.secret", KeyRule::Settable(KeyKind::Str)),
        ("vm.tokens.github.env", KeyRule::Settable(KeyKind::Str)),
        (
            "agents.\"x\".vm.tokens.github.secret",
            KeyRule::Settable(KeyKind::Str),
        ),
        (
            "agents.\"x\".vm.tokens.github.env",
            KeyRule::Settable(KeyKind::Str),
        ),
        ("vm.tokens.github.port", KeyRule::Unknown),
        ("vm.tokens.github", KeyRule::Settable(KeyKind::Token)),
        (
            "agents.\"x\".vm.tokens.github",
            KeyRule::Settable(KeyKind::Token),
        ),
        (
            "policy.allow-hosts",
            KeyRule::Settable(KeyKind::List(ListKind::Destinations)),
        ),
        (
            "policy.network-preset",
            KeyRule::Settable(KeyKind::Enum(&["strict", "minimal", "balanced", "open"])),
        ),
        (
            "agents.\"x\".policy.network-preset",
            KeyRule::Settable(KeyKind::Enum(&["strict", "minimal", "balanced", "open"])),
        ),
        ("vm.policy.network-preset", KeyRule::Unknown),
        (
            "agents.\"x\".preload-skills",
            KeyRule::Settable(KeyKind::List(ListKind::PreloadSkills)),
        ),
        (
            "agents.\"x\".policy.allow-hosts",
            KeyRule::Settable(KeyKind::List(ListKind::Destinations)),
        ),
        ("defaults.instructions-mode", KeyRule::Unknown),
        ("defaults.permision", KeyRule::Unknown),
        ("git.client", KeyRule::Unknown),
    ];
    for (text, expected) in rows {
        assert_eq!(rule_for(&key(text)), expected, "{text}");
    }
}

#[test]
fn parse_value_rows() {
    let enum_kind = KeyKind::Enum(&["auto", "bypass", "read-only"]);
    let modes = KeyKind::Enum(&["append", "replace"]);
    let harness_setting =
        "a TOML value, or text that neither begins nor ends with a quote, a bracket, or a brace";
    let list = "a TOML list of strings, such as '[\"a\", \"b\"]'";
    let token = "a TOML inline table, such as '{ secret = \"gh\", hosts = [\"github.com\"] }'";
    let rows: [(KeyKind, &str, Result<Value, &str>); 35] = [
        (KeyKind::Bool, "true", Ok(Value::from(true))),
        (KeyKind::Bool, "yes", Err("true or false")),
        (KeyKind::Integer, "2", Ok(Value::from(2))),
        (KeyKind::Integer, "-1", Err("a whole number from 0 to 1000")),
        (
            KeyKind::Integer,
            "1001",
            Err("a whole number from 0 to 1000"),
        ),
        (KeyKind::Integer, "x", Err("a whole number from 0 to 1000")),
        (enum_kind, "bypass", Ok(Value::from("bypass"))),
        (enum_kind, "root", Err("one of auto, bypass, read-only")),
        (modes, "replace", Ok(Value::from("replace"))),
        (modes, "both", Err("one of append, replace")),
        (KeyKind::Str, "true", Ok(Value::from("true"))),
        (KeyKind::HarnessSetting, "true", Ok(Value::from(true))),
        (KeyKind::HarnessSetting, "7", Ok(Value::from(7))),
        (KeyKind::HarnessSetting, "7.5", Ok(Value::from(7.5))),
        (KeyKind::HarnessSetting, "abc", Ok(Value::from("abc"))),
        (
            KeyKind::HarnessSetting,
            "Bash(npm test)",
            Ok(Value::from("Bash(npm test)")),
        ),
        (KeyKind::HarnessSetting, "\"30\"", Ok(Value::from("30"))),
        (
            KeyKind::HarnessSetting,
            "[\"Bash(npm test)\", \"Read\"]",
            Ok(Value::from_iter(["Bash(npm test)", "Read"])),
        ),
        (
            KeyKind::HarnessSetting,
            "{ enabled = false }",
            Ok("{ enabled = false }".parse().unwrap()),
        ),
        (KeyKind::HarnessSetting, "[\"Bash", Err(harness_setting)),
        (KeyKind::HarnessSetting, "Read]", Err(harness_setting)),
        (KeyKind::HarnessSetting, "'dark", Err(harness_setting)),
        // Kept in the order given, with a repeated flag and a comma inside a value.
        (
            KeyKind::List(ListKind::Destinations),
            "[\"--add-dir\", \"/srv/b\", \"-v\", \"--add-dir\", \"/srv/a,c\"]",
            Ok(Value::from_iter([
                "--add-dir",
                "/srv/b",
                "-v",
                "--add-dir",
                "/srv/a,c",
            ])),
        ),
        (
            KeyKind::List(ListKind::Destinations),
            "[]",
            Ok(Value::Array(Array::new())),
        ),
        // The separators are the writer's, not the user's spacing.
        (
            KeyKind::List(ListKind::Destinations),
            "[ \"a\" ,\"b\" ]",
            Ok("[\"a\", \"b\"]".parse().unwrap()),
        ),
        // A single value is not a list of one.
        (KeyKind::List(ListKind::Destinations), "pandra", Err(list)),
        (
            KeyKind::List(ListKind::Destinations),
            "\"pandra\"",
            Err(list),
        ),
        (KeyKind::List(ListKind::Destinations), "7", Err(list)),
        (
            KeyKind::List(ListKind::Destinations),
            "[\"a\", 1]",
            Err(list),
        ),
        (KeyKind::List(ListKind::Destinations), "[\"a\"", Err(list)),
        // The separators are the writer's; the keys are checked with the whole file.
        (
            KeyKind::Token,
            "{secret=\"gh\",hosts=[\"a.test\"],port=1}",
            Ok("{ secret = \"gh\", hosts = [\"a.test\"], port = 1 }"
                .parse()
                .unwrap()),
        ),
        (KeyKind::Token, "gh", Err(token)),
        (KeyKind::Token, "\"gh\"", Err(token)),
        (KeyKind::Token, "[\"a.test\"]", Err(token)),
        (KeyKind::Token, "{ secret = \"gh\"", Err(token)),
    ];
    for (kind, text, expected) in rows {
        // `Value` has no equality; its TOML text stands in for it.
        let found = parse_value(kind, text).map(|value| value.to_string());
        let expected = expected
            .map(|value| value.to_string())
            .map_err(str::to_owned);
        assert_eq!(found, expected, "{kind:?} {text}");
    }
}

/// Each list's rule for one value: one accepted and one refused value per kind, the harness's
/// own lists checked by the rules they are given.
#[test]
fn list_value_rows() {
    // Claude Code's rules as the reader's tests give them: `other-sessions` and `--model`.
    let claude = crate::read::rules::RULES;
    let rows: [(&str, ListKind, &str, bool); 16] = [
        ("a token's host", ListKind::TokenHosts, "github.com", true),
        (
            "a token's host with a port",
            ListKind::TokenHosts,
            "github.com:443",
            false,
        ),
        ("a destination", ListKind::Destinations, "a.test:8443", true),
        ("a broad wildcard", ListKind::Destinations, "*.com", false),
        ("a port", ListKind::Ports, "8080:3000", true),
        ("port 0", ListKind::Ports, "0", false),
        ("a source", ListKind::InstructionSources, "repo", true),
        (
            "a misspelled source",
            ListKind::InstructionSources,
            "pandras",
            false,
        ),
        ("a skill source", ListKind::SkillSources, "home", true),
        (
            "repo as a skill source",
            ListKind::SkillSources,
            "repo",
            false,
        ),
        ("a skill", ListKind::PreloadSkills, "acme:review", true),
        ("two namespaces", ListKind::PreloadSkills, "a:b:c", false),
        (
            "a feature the harness has",
            ListKind::HarnessFeatures,
            "other-sessions",
            true,
        ),
        (
            "a feature it lacks",
            ListKind::HarnessFeatures,
            "telepathy",
            false,
        ),
        (
            "an argument of the user's",
            ListKind::Args,
            "--add-dir",
            true,
        ),
        (
            "an argument the adapter owns",
            ListKind::Args,
            "--model",
            false,
        ),
    ];
    for (name, kind, value, accepted) in rows {
        assert_eq!(
            check_list_value(kind, value, Some(&claude)).is_ok(),
            accepted,
            "{name}"
        );
    }
}
