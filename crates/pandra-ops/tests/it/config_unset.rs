//! `pandra config unset`: what it removes with a key, and the refusals of a whole part's removal,
//! in use or not defined.

use crate::config_common;
use crate::config_set::{set, unset};

use config_common::{EXAMPLE, Setup, block_on, example_with, force_step, steps};
use pandra_ops::{
    Context, Force, OpError, Scope, TargetRemoveRequest, config_mcp_rm, config_secret_rm,
    config_target_rm,
};
use pandra_protocol::{ErrorCode, SecretName, WriteAction};

#[test]
fn unset_of_a_part_still_used_is_refused_as_its_rm() {
    // The reference sits below the part, so a line of the edited document would be off by the
    // removed lines.
    // Each row: the file, the key, the error's code and message, its issues, and its step.
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        ErrorCode,
        &'static str,
        &'static [&'static str],
        &'static str,
    );
    let rows: [Row; 3] = [
        (
            "a secret",
            "[secrets.k]\nenv = \"K\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"k\" }\n",
            "secrets.k",
            ErrorCode::ConfigurationInvalid,
            "secret \"k\" is still used, so it was not removed",
            &["config.toml:6: \"targets.w.env.ANTHROPIC_API_KEY\" names secret \"k\""],
            "pandra config secret remove k --force",
        ),
        (
            "a target",
            "[targets.w]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"w\"\n",
            "targets.w",
            ErrorCode::ConfigurationInvalid,
            "target \"w\" is still used, so it was not removed",
            &["config.toml:5: \"defaults.target\" names target \"w\""],
            "pandra config target remove w --force",
        ),
        (
            "an MCP configuration",
            "[mcp.m]\n\n[agents.notifier]\nmcp.s = \"m\"\n",
            "mcp.m",
            ErrorCode::McpConfigurationInUse,
            "MCP configuration \"m\" is used by notifier:s; unassign it first",
            &[],
            "pandra config mcp remove m --force",
        ),
    ];
    for (row, before, key, code, message, issues, step) in rows {
        let setup = Setup::new(before);

        let error = unset(&setup.cx(), Scope::Root, key)
            .expect_err(row)
            .to_error_object();

        assert_eq!(error.code, code, "{row}");
        assert_eq!(error.message, message, "{row}");
        let messages: Vec<&str> = error.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(messages, issues, "{row}");
        assert_eq!(steps(&error), force_step(step), "{row}");
        assert_eq!(setup.text(), before, "{row}");
    }

    // A part that is itself broken is still removed: the result is what gets validated.
    let setup = Setup::new("[targets.w]\nharness = \"bogus\"\n");
    let document = unset(&setup.cx(), Scope::Root, "targets.w").expect("removed");
    assert_eq!(document.action, WriteAction::Unset);
    assert_eq!(setup.text(), "");
}

#[test]
fn removing_an_undefined_part_is_refused() {
    type Remove = fn(&Context, Force) -> Result<(), OpError>;
    let secret: Remove = |cx, force| {
        let name = SecretName::try_new("nope").expect("a name");
        block_on(config_secret_rm(cx, name, force)).map(drop)
    };
    let target: Remove = |cx, force| {
        let request = TargetRemoveRequest {
            name: "nope".to_owned(),
            force,
        };
        block_on(config_target_rm(cx, request)).map(drop)
    };
    let mcp: Remove = |cx, force| block_on(config_mcp_rm(cx, "nope".to_owned(), force)).map(drop);
    // Each row: the removal, the error's code and message, and its step.
    let rows: [(&str, Remove, ErrorCode, &str, &[&str]); 3] = [
        (
            "a secret",
            secret,
            ErrorCode::UsageError,
            "no secret \"nope\" is defined",
            &[],
        ),
        (
            "a target",
            target,
            ErrorCode::TargetNotFound,
            "target \"nope\" is not defined",
            &["pandra config target list"],
        ),
        (
            "an MCP configuration",
            mcp,
            ErrorCode::UsageError,
            "MCP configuration \"nope\" is not defined",
            &["pandra config mcp list"],
        ),
    ];
    for (row, remove, code, message, step) in rows {
        for force in [Force::No, Force::Yes] {
            let setup = Setup::new(EXAMPLE);

            let error = remove(&setup.cx(), force).expect_err(row).to_error_object();

            assert_eq!(error.code, code, "{row} {force:?}");
            assert_eq!(error.message, message, "{row} {force:?}");
            let commands: Vec<String> = steps(&error).into_iter().map(|(c, _, _)| c).collect();
            assert_eq!(commands, step, "{row} {force:?}");
            assert_eq!(setup.text(), EXAMPLE, "{row} {force:?}");
        }
    }
}

#[test]
fn unset_removes_an_allowance() {
    // Only Pandra writes an allowance, but removing one only makes the next run record it again.
    let setup = Setup::new(EXAMPLE);
    let document = unset(
        &setup.cx(),
        Scope::Root,
        "allowed-servers.\"ghcr.io/acme/notifier\".slack",
    )
    .expect("an allowance is removed");
    assert_eq!(document.action, WriteAction::Unset);
    assert!(
        !setup
            .text()
            .contains("[allowed-servers.\"ghcr.io/acme/notifier\".slack]"),
        "{}",
        setup.text()
    );
    assert!(
        setup
            .text()
            .contains("[allowed-servers.\"ghcr.io/acme/reporter\".slack]"),
        "the other allowance stays"
    );
}

#[test]
fn unset_removes_and_empties() {
    let setup = Setup::new(EXAMPLE);
    let cx = setup.cx();
    let target = Scope::Target("claude-work".to_owned());
    set(&cx, target.clone(), "env.X", "1").expect("set");
    let document = unset(&cx, target, "env.X").expect("unset");
    assert_eq!(document.action, WriteAction::Unset);
    assert_eq!(setup.text(), EXAMPLE);

    set(&cx, Scope::Root, "nested.max-depth", "2").expect("set");
    unset(&cx, Scope::Root, "nested.max-depth").expect("unset");
    assert_eq!(
        setup.text(),
        EXAMPLE,
        "[nested] is removed with its only key"
    );

    unset(
        &cx,
        Scope::Root,
        "agents.\"ghcr.io/acme/reporter\".mcp.slack",
    )
    .expect("unset");
    assert_eq!(
        setup.text(),
        example_with(
            "[agents.\"ghcr.io/acme/reporter\"]\nmcp.slack = \"corp-slack\"\n\n",
            ""
        )
        .replacen(
            "\n\n[allowed-servers.\"ghcr.io/acme/reporter\".slack]\ninputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = []\n",
            "\n",
            1
        ),
        "the assignment's record goes with it"
    );

    let absent = unset(&cx, Scope::Root, "nested.max-depth").expect("an absent key");
    assert_eq!(absent.action, WriteAction::Unchanged);
    let part = unset(&cx, Scope::Root, "targets.nosuch").expect("an absent part");
    assert_eq!(part.action, WriteAction::Unchanged);
    let before = setup.text();
    let typo = unset(&cx, Scope::Root, "defaults.permision")
        .expect_err("a key no rule knows")
        .to_error_object();
    assert_eq!(typo.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(typo.message, "unknown key \"defaults.permision\"");
    assert_eq!(setup.text(), before, "a refused unset changes nothing");

    // A whole part, which no rule names itself, is removed.
    let setup = Setup::new("[targets.w]\nharness = \"claude-code\"\n");
    let whole = unset(&setup.cx(), Scope::Root, "targets.w").expect("a whole target");
    assert_eq!(whole.action, WriteAction::Unset);
    assert_eq!(setup.text(), "");

    // A file whose only problem is the key `unset` removes is repaired.
    let setup = Setup::new("[defaults]\npermision = \"auto\"\npermission-mode = \"bypass\"\n");
    unset(&setup.cx(), Scope::Root, "defaults.permision").expect("repairs");
    assert_eq!(setup.text(), "[defaults]\npermission-mode = \"bypass\"\n");
}
