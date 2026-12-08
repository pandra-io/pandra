//! `pandra config show`: the values the file writes, in file order with their lines, then the
//! defaults of the keys it leaves out.

use std::fs;
use std::path::Path;

use crate::common::config::ConfigFixture;
use crate::config_common::{EXAMPLE, block_on};
use pandra_ops::{Context, ContextOptions, Scope, config_show};
use pandra_protocol::{ValueOrigin, ValueOriginKind};
use serde_json::json;

fn context(base: &ConfigFixture, options: ContextOptions) -> Context {
    base.cx_in(base.path(), options, &[], None)
}

fn origin(file: &Path, line: u32) -> ValueOrigin {
    ValueOrigin {
        kind: ValueOriginKind::File,
        key: None,
        file: Some(file.to_string_lossy().into_owned()),
        line: Some(line),
    }
}

fn default_origin() -> ValueOrigin {
    ValueOrigin {
        kind: ValueOriginKind::Default,
        key: None,
        file: None,
        line: None,
    }
}

#[test]
fn shows_written_values_and_defaults() {
    let base = ConfigFixture::new("work");
    base.write_config(EXAMPLE);
    let file = base.file();

    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");

    assert_eq!(document.file, Some(file.to_string_lossy().into_owned()));
    let first = &document.values[0];
    assert_eq!(
        (first.key.as_str(), &first.value, &first.text, &first.origin),
        (
            "defaults.target",
            &json!("claude"),
            &"\"claude\"".to_owned(),
            &origin(&file, 2)
        )
    );
    let token = document
        .values
        .iter()
        .find(|value| value.key == "targets.claude-work.env.CLAUDE_CODE_OAUTH_TOKEN")
        .expect("the token");
    assert_eq!(token.value, json!({"secret": "claude-work-token"}));
    assert_eq!(token.origin, origin(&file, 13));

    let defaults: Vec<(&str, &serde_json::Value)> = document
        .values
        .iter()
        .skip_while(|value| value.origin.kind == ValueOriginKind::File)
        .map(|value| {
            assert_eq!(value.origin, default_origin(), "{}", value.key);
            (value.key.as_str(), &value.value)
        })
        .collect();
    assert_eq!(
        defaults,
        [
            ("defaults.permission-mode", &json!("auto")),
            ("defaults.hooks", &json!(true)),
            ("defaults.backend", &json!("host")),
            ("defaults.instruction-sources", &json!([])),
            ("defaults.skill-sources", &json!([])),
            ("defaults.preload-skills", &json!([])),
            ("nested.max-depth", &json!(1)),
            ("harnesses.downloads", &json!("automatic")),
            ("console.mouse", &json!(true)),
            ("harnesses.claude-code.secret-proxy", &json!(true)),
            ("harnesses.codex.secret-proxy", &json!(true)),
        ]
    );
    assert_eq!(document.values.len(), 27 + 11);

    // A setting inside an inline table is written: it is the one value shown, with no default.
    fs::write(
        &file,
        "defaults = { permission-mode = \"bypass\", instruction-sources = [\"pandra\"] }\nnested = { max-depth = 0 }\n",
    )
    .expect("write");
    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");
    let keys: Vec<(&str, ValueOriginKind)> = document
        .values
        .iter()
        .map(|value| (value.key.as_str(), value.origin.kind))
        .collect();
    assert_eq!(
        keys,
        [
            ("defaults", ValueOriginKind::File),
            ("nested", ValueOriginKind::File),
            ("defaults.hooks", ValueOriginKind::Default),
            ("defaults.backend", ValueOriginKind::Default),
            ("defaults.skill-sources", ValueOriginKind::Default),
            ("defaults.preload-skills", ValueOriginKind::Default),
            ("harnesses.downloads", ValueOriginKind::Default),
            ("console.mouse", ValueOriginKind::Default),
        ]
    );

    // A written `console.mouse` is its one row, with no default beside it.
    base.write_config("[console]\nmouse = false\n");
    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");
    let mouse: Vec<(&str, &serde_json::Value, &ValueOrigin)> = document
        .values
        .iter()
        .filter(|value| value.key.starts_with("console"))
        .map(|value| (value.key.as_str(), &value.value, &value.origin))
        .collect();
    assert_eq!(mouse, [("console.mouse", &json!(false), &origin(&file, 2))]);

    // What `config set` writes is shown once, with its line, in place of the default.
    base.write_config("");
    let cx = context(&base, ContextOptions::default());
    crate::config_set::set(&cx, Scope::Root, "defaults.hooks", "false").expect("set");
    let document = block_on(config_show(&cx)).expect("show");
    let hooks: Vec<(&serde_json::Value, &ValueOrigin)> = document
        .values
        .iter()
        .filter(|value| value.key == "defaults.hooks")
        .map(|value| (&value.value, &value.origin))
        .collect();
    assert_eq!(hooks, [(&json!(false), &origin(&file, 2))]);
}

#[test]
fn backend_default() {
    let base = ConfigFixture::new("work");
    let file = base.file();
    let shown = |document: &pandra_protocol::ConfigShowDocument| {
        document
            .values
            .iter()
            .filter(|value| value.key == "defaults.backend")
            .map(|value| (value.value.clone(), value.origin.clone()))
            .collect::<Vec<_>>()
    };

    base.write_config("[defaults]\npermission-mode = \"auto\"\n");
    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");
    assert_eq!(shown(&document), [(json!("host"), default_origin())]);

    base.write_config("[defaults]\npermission-mode = \"auto\"\nbackend = \"vm\"\n");
    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");
    assert_eq!(shown(&document), [(json!("vm"), origin(&file, 3))]);
}

#[test]
fn no_file_is_an_empty_document() {
    let base = ConfigFixture::new("work");
    let document = block_on(config_show(&context(&base, ContextOptions::default()))).expect("show");
    assert_eq!(
        document.file,
        Some(base.file().to_string_lossy().into_owned())
    );
    let keys: Vec<&str> = document
        .values
        .iter()
        .map(|value| value.key.as_str())
        .collect();
    assert_eq!(
        keys,
        [
            "defaults.permission-mode",
            "defaults.hooks",
            "defaults.backend",
            "defaults.instruction-sources",
            "defaults.skill-sources",
            "defaults.preload-skills",
            "nested.max-depth",
            "harnesses.downloads",
            "console.mouse"
        ]
    );
    assert_eq!(document.values[1].text, "true");
    assert_eq!(document.values[2].text, "\"host\"");
    assert_eq!(document.values[3].text, "[]");
    assert_eq!(document.values[6].text, "1");

    let options = ContextOptions {
        no_config: true,
        ..ContextOptions::default()
    };
    let document = block_on(config_show(&context(&base, options))).expect("show");
    assert_eq!(document.file, None);
    assert_eq!(document.values.len(), 9);
}

/// A credential written as text is refused with remediation steps naming the selected file.
#[test]
fn a_literal_credential_s_steps_name_the_selected_file() {
    let base = ConfigFixture::new("work");
    let file = base.path().join("work.toml");
    fs::write(
        &file,
        "[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"dummy-secret\"\n",
    )
    .expect("write the file");
    let options = ContextOptions {
        config_file: Some(file.clone()),
        ..ContextOptions::default()
    };

    let error = block_on(config_show(&context(&base, options)))
        .expect_err("a literal credential")
        .to_error_object();

    let flag = format!("pandra --config-file {} config ", file.display());
    let steps: Vec<(&str, bool, &str)> = error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.as_deref().unwrap_or_default(),
                step.needs_user,
                step.description.as_str(),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            (
                format!("{flag}secret set w-key --keychain").as_str(),
                true,
                "store it"
            ),
            (
                format!("{flag}target set w --login api-key --secret w-key").as_str(),
                false,
                "use it"
            ),
        ]
    );
}

/// A credential written as text is refused and never shown: no form of `config show` prints a secret.
#[test]
fn a_literal_credential_is_refused_unshown() {
    let forms = [
        (
            "a header",
            "[targets.w]\nharness = \"claude-code\"\n\n[targets.w.env]\nANTHROPIC_API_KEY = \"dummy-secret\"\n",
        ),
        (
            "inline",
            "[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"dummy-secret\"\n",
        ),
    ];
    for (form, text) in forms {
        let base = ConfigFixture::new("work");
        base.write_config(text);
        let error = block_on(config_show(&context(&base, ContextOptions::default())))
            .expect_err(form)
            .to_error_object();
        assert_eq!(
            error.code,
            pandra_protocol::ErrorCode::ConfigurationInvalid,
            "{form}"
        );
        let shown = serde_json::to_string(&error).expect("an error object");
        assert!(!shown.contains("dummy-secret"), "{form}: {shown}");
        assert!(
            error.remediation.iter().any(|step| step
                .command
                .as_deref()
                .unwrap_or_default()
                .contains("config target set w --login api-key")),
            "{form}: {shown}"
        );
    }
}
