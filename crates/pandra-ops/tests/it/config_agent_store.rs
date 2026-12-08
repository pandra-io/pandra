//! A write through `--agent` names an agent the store holds, and a removal takes any identity:
//! `pandra config set`, `config target use`, `config add`, `config unset`, and `config remove`.

use std::fs;
use std::path::PathBuf;

use pandra_ops::{
    Context, ContextOptions, ListRequest, McpUnuseRequest, OpError, Scope, TargetUnuseRequest,
    TargetUseRequest, config_add, config_mcp_unuse, config_remove, config_target_unuse,
    config_target_use, selected_package_digest,
};
use pandra_package::Digest;
use pandra_protocol::{ErrorCode, Identity, WriteAction};
use pandra_state::FetchHolder;
use serde_json::{Value, json};

use crate::config_common::{EXAMPLE, Setup, block_on};
use crate::config_set::{Writer, notifier, notifier_identity, set, unset};

/// A write through `--agent` refuses an identity the store holds no package under, with the step
/// that stores one, and leaves the file as it was.
#[test]
fn a_write_refuses_an_agent_the_store_lacks() {
    let use_target = |cx: &Context, agent: &str| {
        block_on(config_target_use(
            cx,
            TargetUseRequest {
                name: "claude".to_owned(),
                agent: Some(agent.to_owned()),
            },
        ))
        .map(drop)
    };
    let set_env =
        |cx: &Context, agent: &str| set(cx, Scope::Agent(agent.to_owned()), "env.X", "1").map(drop);
    let add_source =
        |cx: &Context, agent: &str| block_on(config_add(cx, sources_request(agent))).map(drop);
    // A local name cannot be pulled, so its message names the commands that store one.
    let stores: &[&str] = &["`pandra build`", "`pandra agent load`"];
    let rows: Vec<(&str, Writer, &str, &[&str])> = vec![
        (
            "set, a local name",
            Box::new(move |cx| set_env(cx, "foobar")),
            "pandra agent list",
            stores,
        ),
        (
            "target use, a local name",
            Box::new(move |cx| use_target(cx, "foobar")),
            "pandra agent list",
            stores,
        ),
        (
            "set, an OCI identity",
            Box::new(move |cx| set_env(cx, "ghcr.io/acme/nothere")),
            "pandra pull ghcr.io/acme/nothere:TAG",
            &[],
        ),
        (
            "target use, an OCI identity",
            Box::new(move |cx| use_target(cx, "ghcr.io/acme/nothere")),
            "pandra pull ghcr.io/acme/nothere:TAG",
            &[],
        ),
        (
            "add, an OCI identity",
            Box::new(move |cx| add_source(cx, "ghcr.io/acme/nothere")),
            "pandra pull ghcr.io/acme/nothere:TAG",
            &[],
        ),
        (
            "set, a tagged OCI reference",
            Box::new(move |cx| set_env(cx, "ghcr.io/acme/nothere:2.0.0")),
            "pandra pull ghcr.io/acme/nothere:2.0.0",
            &[],
        ),
        (
            "set, a Git identity",
            Box::new(move |cx| set_env(cx, "github.com/acme/agents/x")),
            "pandra pull github.com/acme/agents/x",
            &[],
        ),
    ];
    for (row, write, step, names) in rows {
        let setup = Setup::new(EXAMPLE);
        // Another agent in the store, so a check that the store holds anything at all passes.
        setup.hold(&[notifier_identity()]);

        let error = write(&setup.cx()).expect_err(row);

        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::AgentNotFound, "{row}");
        let commands: Vec<Option<&str>> = object
            .remediation
            .iter()
            .map(|step| step.command.as_deref())
            .collect();
        assert_eq!(commands, [Some(step)], "{row}");
        for name in names {
            assert!(object.message.contains(name), "{row}: {}", object.message);
        }
        assert_eq!(setup.text(), EXAMPLE, "{row}");
    }
}

/// A refusal reads the store without creating it, for every kind of reference it looks up.
#[test]
fn a_refused_write_leaves_the_data_directory_absent() {
    let digest = format!("sha256:{}", "a".repeat(64));
    for agent in ["foobar", "ghcr.io/acme/nothere", digest.as_str()] {
        let setup = Setup::new(EXAMPLE);
        let cx = setup.cx();

        let error = set(&cx, Scope::Agent(agent.to_owned()), "env.X", "1").expect_err(agent);

        assert_eq!(error.code(), ErrorCode::AgentNotFound, "{agent}");
        assert!(
            !cx.dirs().data_dir().exists(),
            "{agent} created {}",
            cx.dirs().data_dir().display()
        );
    }
}

/// The settings of an agent the store no longer holds can still be removed.
#[test]
fn unset_takes_an_agent_the_store_lacks() {
    let setup = Setup::new(EXAMPLE);

    let document = unset(&setup.cx(), notifier(), "env.SLACK_CHANNEL").expect("unset");

    assert_eq!(document.action, WriteAction::Unset);
    assert!(!setup.text().contains("SLACK_CHANNEL"), "{}", setup.text());
}

/// A value of an agent's list the store no longer holds can still be removed.
#[test]
fn remove_takes_an_agent_the_store_lacks() {
    let before = EXAMPLE.replacen(
        "env.SLACK_CHANNEL = \"alerts\"\n",
        "env.SLACK_CHANNEL = \"alerts\"\nskill-sources = [\"pandra\", \"home\"]\n",
        1,
    );
    let setup = Setup::new(&before);

    let document = block_on(config_remove(
        &setup.cx(),
        sources_request("ghcr.io/acme/notifier"),
    ))
    .expect("remove");

    assert_eq!(document.action, WriteAction::Set);
    assert!(
        setup.text().contains("skill-sources = [\"home\"]\n"),
        "{}",
        setup.text()
    );
}

/// `pandra` added to or removed from the skill sources of `agent`.
fn sources_request(agent: &str) -> ListRequest {
    ListRequest {
        scope: Scope::Agent(agent.to_owned()),
        key: "skill-sources".to_owned(),
        values: vec!["pandra".to_owned()],
    }
}

/// A removal of [`a_removal_takes_a_deleted_projects_path`], given the absolute text of the path
/// that names the agent.
type Removal = Box<dyn Fn(&Setup, &str) -> Result<(), OpError>>;

/// The file a row of [`a_removal_takes_a_deleted_projects_path`] leaves, or the error it gives.
type Expected = Result<&'static str, ErrorCode>;

fn unset_x(setup: &Setup, agent: &str) -> Result<(), OpError> {
    unset(&setup.cx(), Scope::Agent(agent.to_owned()), "env.X").map(drop)
}

/// The commands that only remove settings take an absolute path that names nothing as the
/// identity as written; a relative path and every write still need the path to exist.
#[test]
fn a_removal_takes_a_deleted_projects_path() {
    let table = "[agents.\"GONE\"]\nenv.X = \"1\"\nskill-sources = [\"pandra\", \"home\"]\n";
    let without_x = "[agents.\"GONE\"]\nskill-sources = [\"pandra\", \"home\"]\n";
    let rows: Vec<(&str, &str, &str, Removal, Expected)> = vec![
        ("unset", table, "gone", Box::new(unset_x), Ok(without_x)),
        (
            "remove",
            table,
            "gone",
            Box::new(|setup, agent| {
                block_on(config_remove(&setup.cx(), sources_request(agent))).map(drop)
            }),
            Ok("[agents.\"GONE\"]\nenv.X = \"1\"\nskill-sources = [\"home\"]\n"),
        ),
        (
            "a relative path still needs to exist",
            table,
            "gone",
            Box::new(|setup, _| {
                let cx = setup.cx_in(setup.temp.path(), &[], ContextOptions::default());
                unset(&cx, Scope::Agent("./gone".to_owned()), "env.X").map(drop)
            }),
            Err(ErrorCode::AgentNotFound),
        ),
        (
            "a parent that is now a file",
            table,
            "file/proj",
            Box::new(unset_x),
            Ok(without_x),
        ),
        (
            "target unuse",
            "[targets.claude]\nharness = \"claude-code\"\n\n[agents.\"GONE\"]\ntarget = \"claude\"\n",
            "gone",
            Box::new(|setup, agent| {
                let request = TargetUnuseRequest {
                    agent: Some(agent.to_owned()),
                };
                let document = block_on(config_target_unuse(&setup.cx(), request))?;
                assert_eq!(document.removed.as_deref(), Some("claude"));
                Ok(())
            }),
            Ok("[targets.claude]\nharness = \"claude-code\"\n"),
        ),
        (
            "mcp unuse",
            "[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n\n[agents.\"GONE\"]\nmcp.slack = \"slack-work\"\n",
            "gone",
            Box::new(|setup, agent| {
                let request = McpUnuseRequest {
                    agent: agent.to_owned(),
                    server: "slack".to_owned(),
                };
                let document = block_on(config_mcp_unuse(&setup.cx(), request))?;
                assert_eq!(document.removed.as_deref(), Some("slack-work"));
                Ok(())
            }),
            Ok("[mcp.slack-work]\ninputs.tenant-id = \"T1\"\n"),
        ),
        (
            "a write still needs the path",
            table,
            "gone",
            Box::new(|setup, agent| {
                set(&setup.cx(), Scope::Agent(agent.to_owned()), "env.Y", "2").map(drop)
            }),
            Err(ErrorCode::AgentNotFound),
        ),
    ];
    for (row, text, path, remove, expected) in rows {
        let setup = Setup::new("");
        fs::write(setup.temp.path().join("file"), "").expect("write");
        let gone = setup.temp.path().join(path);
        let gone = gone.to_str().expect("UTF-8");
        let before = text.replace("GONE", gone);
        fs::write(setup.file(), &before).expect("write");

        let result = remove(&setup, gone);

        match expected {
            Ok(after) => {
                result.unwrap_or_else(|error| panic!("{row}: {error}"));
                assert_eq!(setup.text(), after.replace("GONE", gone), "{row}");
            }
            Err(code) => {
                assert_eq!(result.expect_err(row).code(), code, "{row}");
                assert_eq!(setup.text(), before, "{row}");
            }
        }
    }
}

/// A row of [`an_unuse_takes_an_absolute_path_as_written`]: its name, the file, the removal,
/// the name it removes, and the file it leaves, with `OLD` and `NEW` standing for the two paths.
type KeyedRow = (
    &'static str,
    &'static str,
    Box<dyn Fn(&Setup, &str) -> Result<Option<String>, OpError>>,
    &'static str,
    &'static str,
);

/// The `unuse` commands take an absolute path as written, though the path is now a link to another
/// project's directory, so the step a refused `remove` gives for it removes that table's setting
/// and spares the other project's, also when the same step runs again after the table is gone.
#[test]
fn an_unuse_takes_an_absolute_path_as_written() {
    let rows: Vec<KeyedRow> = vec![
        (
            "target unuse",
            "[targets.a]\nharness = \"claude-code\"\n\n[targets.b]\nharness = \"claude-code\"\n\n\
             [agents.\"OLD\"]\ntarget = \"a\"\n\n[agents.\"NEW\"]\ntarget = \"b\"\n",
            Box::new(|setup, agent| {
                let request = TargetUnuseRequest {
                    agent: Some(agent.to_owned()),
                };
                block_on(config_target_unuse(&setup.cx(), request)).map(|document| document.removed)
            }),
            "a",
            "[targets.a]\nharness = \"claude-code\"\n\n[targets.b]\nharness = \"claude-code\"\n\n\
             [agents.\"NEW\"]\ntarget = \"b\"\n",
        ),
        (
            "mcp unuse",
            "[mcp.s1]\ninputs.tenant-id = \"T1\"\n\n[mcp.s2]\ninputs.tenant-id = \"T2\"\n\n\
             [agents.\"OLD\"]\nmcp.slack = \"s1\"\n\n[agents.\"NEW\"]\nmcp.slack = \"s2\"\n",
            Box::new(|setup, agent| {
                let request = McpUnuseRequest {
                    agent: agent.to_owned(),
                    server: "slack".to_owned(),
                };
                block_on(config_mcp_unuse(&setup.cx(), request)).map(|document| document.removed)
            }),
            "s1",
            "[mcp.s1]\ninputs.tenant-id = \"T1\"\n\n[mcp.s2]\ninputs.tenant-id = \"T2\"\n\n\
             [agents.\"NEW\"]\nmcp.slack = \"s2\"\n",
        ),
        (
            "a file that breaks a rule through the old path's key",
            "[targets.b]\nharness = \"claude-code\"\n\n\
             [agents.\"OLD\"]\ntarget = \"a\"\n\n[agents.\"NEW\"]\ntarget = \"b\"\n",
            Box::new(|setup, agent| {
                let request = TargetUnuseRequest {
                    agent: Some(agent.to_owned()),
                };
                block_on(config_target_unuse(&setup.cx(), request)).map(|document| document.removed)
            }),
            "a",
            "[targets.b]\nharness = \"claude-code\"\n\n[agents.\"NEW\"]\ntarget = \"b\"\n",
        ),
    ];
    for (row, before, remove, removed, after) in rows {
        let setup = Setup::new("");
        // Canonical, so the link resolves to the very key the other table has.
        let root = fs::canonicalize(setup.temp.path()).expect("canonicalize");
        let new = root.join("new");
        fs::create_dir(&new).expect("mkdir");
        let old = root.join("old");
        std::os::unix::fs::symlink(&new, &old).expect("link");
        let (old, new) = (old.to_str().expect("UTF-8"), new.to_str().expect("UTF-8"));
        let paths = |text: &str| text.replace("OLD", old).replace("NEW", new);
        fs::write(setup.file(), paths(before)).expect("write");

        let first = remove(&setup, old).unwrap_or_else(|error| panic!("{row}: {error}"));
        let again = remove(&setup, old).unwrap_or_else(|error| panic!("{row}, again: {error}"));

        assert_eq!(
            (first.as_deref(), again.as_deref()),
            (Some(removed), None),
            "{row}"
        );
        assert_eq!(setup.text(), paths(after), "{row}");
    }
}

/// A bare name that is an installed agent's short name names that agent's identity, for a write
/// and for a removal.
#[test]
fn a_short_name_names_its_identity() {
    let setup = Setup::new("[targets.claude]\nharness = \"claude-code\"\n");
    // `hold` records a package named `held`.
    setup.hold(&[pandra_protocol::Identity::Oci(
        "ghcr.io/acme/reviewer".to_owned(),
    )]);

    block_on(config_target_use(
        &setup.cx(),
        TargetUseRequest {
            name: "claude".to_owned(),
            agent: Some("held".to_owned()),
        },
    ))
    .expect("use the target");
    let used = setup.text();
    unset(&setup.cx(), Scope::Agent("held".to_owned()), "target").expect("unset");

    assert_eq!(
        used,
        "[targets.claude]\nharness = \"claude-code\"\n\n[agents.\"ghcr.io/acme/reviewer\"]\ntarget = \"claude\"\n"
    );
    assert!(!setup.text().contains("target = "), "{}", setup.text());
}

/// What a selection or a write through `--agent` gave: the selected digest, or the error's code
/// and details.
fn selection_outcome(result: Result<Option<Digest>, OpError>) -> (String, Value) {
    match result {
        Ok(digest) => (format!("{digest:?}"), Value::Null),
        Err(error) => {
            let object = error.to_error_object();
            (
                format!("{:?}", object.code),
                object.details.unwrap_or(Value::Null),
            )
        }
    }
}

/// A row of `agent_selection_reads_the_guild_pins`: whether the store has `1.3.0` installed
/// beside the guild's pin of `1.2.0`, where the command runs, the tag `--agent` names after the
/// identity, if any, whether it writes settings rather than reads the selected package, and what
/// it gives.
struct SelectionRow {
    name: &'static str,
    installed: bool,
    tag: Option<&'static str>,
    place: Place,
    writes: bool,
    expect: Expect,
}

/// Where a row of `agent_selection_reads_the_guild_pins` runs.
#[derive(Clone, Copy)]
enum Place {
    /// The directory of the guild that pins the agent.
    Guild,
    /// A directory outside any guild.
    Elsewhere,
    /// A directory whose `pandra-guild.toml` is a directory.
    BrokenGuild,
}

/// What a row of `agent_selection_reads_the_guild_pins` gives.
enum Expect {
    /// The guild's pinned package.
    Pinned,
    /// `agent_ambiguous` listing the pinned and the installed package.
    Ambiguous,
    /// `agent_not_found` listing the guild's pin.
    PinsListed,
    /// `guild_invalid`, with no details.
    GuildInvalid,
}

/// The rows of `agent_selection_reads_the_guild_pins`.
const SELECTION_ROWS: [SelectionRow; 7] = [
    SelectionRow {
        name: "a_guild_pin_selects_where_the_guild_is",
        installed: false,
        tag: None,
        place: Place::Guild,
        writes: false,
        expect: Expect::Pinned,
    },
    SelectionRow {
        name: "outside_the_guild_no_pin_selects",
        installed: false,
        tag: None,
        place: Place::Elsewhere,
        writes: false,
        expect: Expect::PinsListed,
    },
    SelectionRow {
        name: "an_installed_version_and_a_pin_are_ambiguous",
        installed: true,
        tag: None,
        place: Place::Guild,
        writes: false,
        expect: Expect::Ambiguous,
    },
    SelectionRow {
        name: "a_write_outside_the_guild_is_refused",
        installed: false,
        tag: None,
        place: Place::Elsewhere,
        writes: true,
        expect: Expect::PinsListed,
    },
    SelectionRow {
        name: "a_tag_beside_another_installed_version_is_refused",
        installed: true,
        tag: Some("2.0.0"),
        place: Place::Elsewhere,
        writes: true,
        expect: Expect::PinsListed,
    },
    SelectionRow {
        name: "a_tag_the_guild_does_not_pin_is_refused_in_the_guild",
        installed: false,
        tag: Some("2.0.0"),
        place: Place::Guild,
        writes: true,
        expect: Expect::PinsListed,
    },
    SelectionRow {
        name: "a_write_under_a_broken_guild_file_is_refused",
        installed: false,
        tag: None,
        place: Place::BrokenGuild,
        writes: true,
        expect: Expect::GuildInvalid,
    },
];

/// `--agent` with a bare identity selects from the installed package and the pins of the guild
/// found from the current directory, and a write needs one of them.
#[test]
fn agent_selection_reads_the_guild_pins() {
    let reviewer = "ghcr.io/acme/reviewer";
    let identity = Identity::Oci(reviewer.to_owned());
    for row in SELECTION_ROWS {
        let setup = Setup::new("[targets.claude]\nharness = \"claude-code\"\n");
        let (guild, lockfile) = pinning_guild(&setup);
        let pinned = setup.hold_as(
            &identity,
            Some("1.2.0"),
            FetchHolder::Pin {
                lockfile: lockfile.clone(),
            },
        );
        let installed = row
            .installed
            .then(|| setup.hold_as(&identity, Some("1.3.0"), FetchHolder::Installed));
        let dir = match row.place {
            Place::Guild => guild,
            Place::Elsewhere => setup.temp.path().join("elsewhere"),
            Place::BrokenGuild => setup.temp.path().join("broken"),
        };
        fs::create_dir_all(&dir).expect("the row's directory");
        if let Place::BrokenGuild = row.place {
            fs::create_dir(dir.join("pandra-guild.toml")).expect("a directory as the guild file");
        }
        let cx = setup.cx_in(&dir, &[], ContextOptions::default());
        let before = setup.text();

        let agent = match row.tag {
            Some(tag) => format!("{reviewer}:{tag}"),
            None => reviewer.to_owned(),
        };
        let result = if row.writes {
            set(&cx, Scope::Agent(agent), "env.X", "1").map(|_| None)
        } else {
            selected_package_digest(&cx, &agent).map(Some)
        };

        let expected = match (row.expect, installed) {
            (Expect::Pinned, _) => (format!("{:?}", Some(pinned)), Value::Null),
            (Expect::Ambiguous, Some(installed)) => {
                let mut references =
                    [pinned, installed].map(|digest| format!("{reviewer}@{digest}"));
                references.sort();
                (
                    "AgentAmbiguous".to_owned(),
                    json!({ "references": references }),
                )
            }
            (Expect::Ambiguous, None) => panic!("{}: an ambiguous row installs", row.name),
            (Expect::PinsListed, _) => (
                "AgentNotFound".to_owned(),
                json!({"pins": [{
                    "reference": format!("{reviewer}@{pinned}"),
                    "lockfile": lockfile.to_str().expect("UTF-8"),
                }]}),
            ),
            (Expect::GuildInvalid, _) => ("GuildInvalid".to_owned(), Value::Null),
        };
        assert_eq!(selection_outcome(result), expected, "{}", row.name);
        assert_eq!(setup.text(), before, "{}: the file changed", row.name);
    }
}

/// A write through `--agent` takes a guild's pin as its selected package: a bare identity in the
/// guild's directory, and anywhere the reference pinned to the pin's digest, as `--agent` selects
/// a pinned reference.
#[test]
fn a_write_takes_a_pin_that_agent_selects() {
    let rows = [
        ("a_bare_identity_in_the_guild", true, false),
        ("a_pinned_reference_outside_the_guild", false, true),
    ];
    let identity = Identity::Oci("ghcr.io/acme/reviewer".to_owned());
    for (name, in_guild, pinned_reference) in rows {
        let setup = Setup::new("[targets.claude]\nharness = \"claude-code\"\n");
        let (guild, lockfile) = pinning_guild(&setup);
        let pinned = setup.hold_as(&identity, Some("1.2.0"), FetchHolder::Pin { lockfile });
        let elsewhere = setup.temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("another directory");
        let dir = if in_guild { &guild } else { &elsewhere };
        let agent = if pinned_reference {
            format!("ghcr.io/acme/reviewer@{pinned}")
        } else {
            "ghcr.io/acme/reviewer".to_owned()
        };
        let cx = setup.cx_in(dir, &[], ContextOptions::default());

        let written = set(&cx, Scope::Agent(agent), "env.X", "1").map(drop);

        assert_eq!(written, Ok(()), "{name}");
        assert_eq!(
            setup.text(),
            "[targets.claude]\nharness = \"claude-code\"\n\n[agents.\"ghcr.io/acme/reviewer\"]\nenv.X = \"1\"\n",
            "{name}"
        );
    }
}

/// A guild directory under the test's root, with an empty guild file, and the canonical path of
/// its lockfile, as a pin records it.
fn pinning_guild(setup: &Setup) -> (PathBuf, PathBuf) {
    let guild = setup.temp.path().join("guild");
    fs::create_dir_all(&guild).expect("the guild's directory");
    fs::write(guild.join("pandra-guild.toml"), "").expect("the guild file");
    let lockfile = fs::canonicalize(&guild)
        .expect("canonical")
        .join("pandra-guild.lock");
    (guild, lockfile)
}
