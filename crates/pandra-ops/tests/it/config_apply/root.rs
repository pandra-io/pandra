//! The root's changes a frontend saves for `[defaults]`, such as the console's Settings panel:
//! each command its check shows, run through the binary as printed, writes what the save writes.

use pandra_ops::{ConfigChange, Scope, SetRequest, SetValue, TargetUseRequest, UnsetRequest};

use super::Fixture;

/// The target `work`.
const WORK: &str = "[targets.work]\nharness = \"claude-code\"\n";

/// `config set KEY VALUE` from the root.
fn set(key: &str, value: &str) -> ConfigChange {
    ConfigChange::Set(SetRequest {
        scope: Scope::Root,
        key: key.to_owned(),
        value: SetValue::Text(value.to_owned()),
    })
}

#[tokio::test]
async fn a_root_change_runs_as_its_command() {
    struct Row {
        name: &'static str,
        before: String,
        change: fn() -> ConfigChange,
        /// The command's words after `pandra --config-file FILE`.
        words: &'static [&'static str],
        /// How the command ends as a shell reads it.
        shown: &'static str,
        after: String,
    }
    let rows = [
        Row {
            name: "a quoted list",
            before: String::new(),
            change: || set("defaults.instruction-sources", "[\"pandra\", \"home\"]"),
            words: &[
                "config",
                "set",
                "defaults.instruction-sources",
                "[\"pandra\", \"home\"]",
            ],
            shown: " config set defaults.instruction-sources '[\"pandra\", \"home\"]'",
            after: "[defaults]\ninstruction-sources = [\"pandra\", \"home\"]\n".to_owned(),
        },
        Row {
            name: "an empty value",
            before: String::new(),
            change: || set("defaults.env.EMPTY", ""),
            words: &["config", "set", "defaults.env.EMPTY", ""],
            shown: " config set defaults.env.EMPTY ''",
            after: "[defaults.env]\nEMPTY = \"\"\n".to_owned(),
        },
        Row {
            name: "a value that reads as an option",
            before: String::new(),
            change: || set("defaults.env.NEW", "--secret"),
            words: &["config", "set", "defaults.env.NEW", "--", "--secret"],
            shown: " config set defaults.env.NEW -- --secret",
            after: "[defaults.env]\nNEW = \"--secret\"\n".to_owned(),
        },
        Row {
            name: "an unset",
            before: "[defaults]\nbackend = \"vm\"\nhooks = false\n".to_owned(),
            change: || {
                ConfigChange::Unset(UnsetRequest {
                    scope: Scope::Root,
                    key: "defaults.backend".to_owned(),
                })
            },
            words: &["config", "unset", "defaults.backend"],
            shown: " config unset defaults.backend",
            after: "[defaults]\nhooks = false\n".to_owned(),
        },
        Row {
            name: "the default target",
            before: WORK.to_owned(),
            change: || {
                ConfigChange::TargetUse(TargetUseRequest {
                    name: "work".to_owned(),
                    agent: None,
                })
            },
            words: &["config", "target", "use", "work"],
            shown: " config target use work",
            after: format!("[defaults]\ntarget = \"work\"\n\n{WORK}"),
        },
    ];
    for row in rows {
        let f = Fixture::new(&row.before).await;
        let commands = f.check(vec![(row.change)()]).await.commands;
        let (by_commands, saved) = f.commands_and_save(|| vec![(row.change)()]).await;

        assert_eq!(by_commands, saved, "{}", row.name);
        assert_eq!(f.text(), row.after, "{}", row.name);
        let file = f.file().display().to_string();
        let expected: Vec<String> = ["pandra", "--config-file", file.as_str()]
            .into_iter()
            .chain(row.words.iter().copied())
            .map(str::to_owned)
            .collect();
        let [command] = commands.as_slice() else {
            panic!("{}: one command: {commands:?}", row.name);
        };
        assert_eq!(command.args(), expected, "{}", row.name);
        assert!(
            command.render().ends_with(row.shown),
            "{}: {}",
            row.name,
            command.render()
        );
    }
}
