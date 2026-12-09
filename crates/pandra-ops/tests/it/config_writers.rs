//! The refusals every writing command shares: nested invocations and `--no-config` write
//! nothing.

use std::path::Path;

use pandra_ops::{
    ApplyMode, ApplyRequest, ConfigChange, ContextOptions, EditRequest, Force, ListRequest,
    McpSetRequest, McpUnuseRequest, McpUseRequest, NewTargetFor, Replace, Scope, SecretInput,
    SecretSetRequest, SetRequest, SetValue, StoreChoice, TargetRemoveRequest, TargetSetRequest,
    TargetUnuseRequest, TargetUseRequest, ask_new_target, config_add, config_apply, config_edit,
    config_mcp_rm, config_mcp_set, config_mcp_unuse, config_mcp_use, config_remove,
    config_secret_rm, config_secret_set, config_setup, config_target_rm, config_target_set,
    config_target_unuse, config_target_use,
};
use pandra_protocol::{ErrorCode, SecretName};
use pandra_test_support::TempDir;

use crate::config_common::{EXAMPLE, Setup, block_on};
use crate::config_set::{Writer, set, unset};

/// Every writing command, as one call each. `marker` is a file that a `command` source would
/// create, so a writer that runs it before refusing leaves it behind.
#[expect(clippy::too_many_lines, reason = "one list of the writing commands")]
fn writers(marker: &Path) -> Vec<(&'static str, Writer)> {
    let command = format!("touch {}; printf v", marker.display());
    let editor = format!("touch {}; true", marker.display());
    let mut writers: Vec<(&'static str, Writer)> = vec![
        (
            "config add",
            Box::new(|cx| {
                block_on(config_add(
                    cx,
                    ListRequest {
                        scope: Scope::Root,
                        key: "policy.allow-hosts".to_owned(),
                        values: vec!["a.test".to_owned()],
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config remove",
            Box::new(|cx| {
                block_on(config_remove(
                    cx,
                    ListRequest {
                        scope: Scope::Root,
                        key: "defaults.instruction-sources".to_owned(),
                        values: vec!["repo".to_owned()],
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config edit",
            Box::new(move |cx| {
                block_on(config_edit(
                    cx,
                    EditRequest {
                        editor: editor.clone().into(),
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config secret set",
            Box::new(move |cx| {
                block_on(config_secret_set(
                    cx,
                    SecretSetRequest {
                        name: SecretName::try_new("gh").expect("a name"),
                        store: Some(StoreChoice::Command {
                            command: command.clone(),
                        }),
                        replace: Replace::No,
                        input: SecretInput::Stdin(zeroize::Zeroizing::default()),
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config secret remove",
            Box::new(|cx| {
                block_on(config_secret_rm(
                    cx,
                    SecretName::try_new("slack-token").expect("a name"),
                    Force::No,
                ))
                .map(drop)
            }),
        ),
        (
            "config set",
            Box::new(|cx| set(cx, Scope::Root, "nested.max-depth", "5").map(drop)),
        ),
        (
            "config unset",
            Box::new(|cx| unset(cx, Scope::Root, "harnesses.codex.version").map(drop)),
        ),
        (
            "config target set",
            Box::new(|cx| {
                block_on(config_target_set(
                    cx,
                    TargetSetRequest {
                        name: "claude".to_owned(),
                        harness: None,
                        provider: None,
                        model: Some("m".to_owned()),
                        effort: None,
                        args: None,
                        harness_features: None,
                        login: None,
                        base_url: None,
                        secret: None,
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config target use",
            Box::new(|cx| {
                block_on(config_target_use(
                    cx,
                    TargetUseRequest {
                        name: "claude-work".to_owned(),
                        agent: None,
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config target unuse",
            Box::new(|cx| {
                block_on(config_target_unuse(cx, TargetUnuseRequest { agent: None })).map(drop)
            }),
        ),
        (
            "config target remove",
            Box::new(|cx| {
                block_on(config_target_rm(
                    cx,
                    TargetRemoveRequest {
                        name: "claude".to_owned(),
                        force: Force::No,
                    },
                ))
                .map(drop)
            }),
        ),
    ];
    writers.push(list_writer(format!("touch {}; printf v", marker.display())));
    writers.extend(mcp_writers());
    writers
}

/// `config_apply` of a list whose secret's `command` source runs `command`.
fn list_writer(command: String) -> (&'static str, Writer) {
    (
        "config apply",
        Box::new(move |cx| {
            let changes = vec![
                ConfigChange::SecretSet(SecretSetRequest {
                    name: SecretName::try_new("listed").expect("a name"),
                    store: Some(StoreChoice::Command {
                        command: command.clone(),
                    }),
                    replace: Replace::No,
                    input: SecretInput::Stdin(zeroize::Zeroizing::default()),
                }),
                ConfigChange::Set(SetRequest {
                    scope: Scope::Root,
                    key: "nested.max-depth".to_owned(),
                    value: SetValue::Text("5".to_owned()),
                }),
            ];
            block_on(config_apply(
                cx,
                ApplyRequest {
                    changes,
                    mode: ApplyMode::Save,
                    expected: None,
                },
            ))
            .map(drop)
        }),
    )
}

/// The writers of MCP configurations.
fn mcp_writers() -> Vec<(&'static str, Writer)> {
    vec![
        (
            "config mcp set",
            Box::new(|cx| {
                block_on(config_mcp_set(
                    cx,
                    McpSetRequest {
                        name: "slack-work".to_owned(),
                        agent: "ghcr.io/acme/notifier".to_owned(),
                        server: "slack".to_owned(),
                        secrets: Vec::new(),
                        formats: Vec::new(),
                        values: vec![("tenant-id".to_owned(), "T1".to_owned())],
                        change: None,
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config mcp use",
            Box::new(|cx| {
                block_on(config_mcp_use(
                    cx,
                    McpUseRequest {
                        name: "slack-work".to_owned(),
                        agent: "ghcr.io/acme/reporter".to_owned(),
                        server: "slack".to_owned(),
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config mcp unuse",
            Box::new(|cx| {
                block_on(config_mcp_unuse(
                    cx,
                    McpUnuseRequest {
                        agent: "ghcr.io/acme/notifier".to_owned(),
                        server: "slack".to_owned(),
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "config mcp remove",
            Box::new(|cx| {
                block_on(config_mcp_rm(cx, "corp-slack".to_owned(), Force::No)).map(drop)
            }),
        ),
        (
            "config setup",
            Box::new(|cx| block_on(config_setup(cx, "ghcr.io/acme/notifier".to_owned())).map(drop)),
        ),
        (
            "the console's new target",
            Box::new(|cx| block_on(ask_new_target(cx, NewTargetFor::Nothing)).map(drop)),
        ),
    ]
}

#[test]
fn nested_invocations_cannot_write() {
    let marker = TempDir::new();
    let marker = marker.path().join("ran");
    for (row, write) in writers(&marker) {
        let setup = Setup::new(EXAMPLE);
        let cx = setup.cx_with(&[("PANDRA_RUN_ID", "run-x")], ContextOptions::default());
        let error = write(&cx).expect_err(row).to_error_object();
        assert_eq!(error.code, ErrorCode::NestedRefused, "{row}");
        assert_eq!(
            error.message,
            "a nested run cannot change the configuration; ask the user to run this command"
        );
        assert_eq!(setup.text(), EXAMPLE, "{row}");
        assert!(!marker.exists(), "{row} ran a command");
    }
    // An empty parent ID is a top-level invocation.
    let setup = Setup::new(EXAMPLE);
    let cx = setup.cx_with(&[("PANDRA_RUN_ID", "")], ContextOptions::default());
    set(&cx, Scope::Root, "nested.max-depth", "5").expect("a top-level write");
}

#[test]
fn no_config_cannot_write() {
    let marker = TempDir::new();
    let marker = marker.path().join("ran");
    for (row, write) in writers(&marker) {
        let setup = Setup::new(EXAMPLE);
        let options = ContextOptions {
            no_config: true,
            ..ContextOptions::default()
        };
        let error = write(&setup.cx_with(&[], options))
            .expect_err(row)
            .to_error_object();
        assert_eq!(error.code, ErrorCode::UsageError, "{row}");
        assert_eq!(
            error.message,
            "--no-config cannot be combined with a command that writes the configuration"
        );
        assert_eq!(setup.text(), EXAMPLE, "{row}");
        assert!(!marker.exists(), "{row} ran a command");
    }
}
