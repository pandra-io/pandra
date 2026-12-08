//! Bare names and remote references that the store has not installed: a bare name resolves to a
//! local name, then to the one installed agent with that short name; pins and sessions never make
//! a name or a reference resolve.

use std::path::Path;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, ContextOptions, Force, InspectForm,
    InspectRequest, Interaction, LoadRequest, LockfileMode, OpError, PullRequest, ResolvedAgent,
    SaveRequest, SyncRequest, TrustRequest, agent_inspect, agent_load, agent_ls, agent_rm,
    agent_save, agent_trust, build, config_setup, config_show_agent, pull, resolve_agent, sync,
};
use pandra_package::Digest;
use pandra_protocol::{ErrorCode, Identity, IssueCode};
use pandra_state::{FetchHolder, RemoteRef, Store};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

use crate::common::{record_held, record_session, steps};
use crate::config_common::block_on;
use crate::remote::{Home, Registry, simple};

fn pull_in(home: &Home, reference: &str) {
    block_on(pull(
        &home.context(),
        PullRequest {
            reference: reference.to_owned(),
        },
    ))
    .unwrap_or_else(|error| panic!("pull {reference}: {error:?}"));
}

/// Removes the installed `reference` with `--force`.
fn uninstall(home: &Home, reference: &str) {
    block_on(agent_rm(
        &home.context(),
        AgentRemoveRequest {
            references: vec![reference.to_owned()],
            force: Force::Yes,
        },
    ))
    .unwrap_or_else(|error| panic!("remove {reference}: {error:?}"));
}

/// Builds a project named `reviewer` into the store as `--name reviewer`, which an installed
/// agent's short name does not stop.
fn build_local_reviewer(home: &Home) {
    let dir = TempDir::new();
    build_reviewer(home, dir.path(), named("reviewer"));
}

/// The digest the installed reference of `identity` holds.
fn installed(home: &Home, identity: &Identity) -> Option<(String, Digest)> {
    Store::open(home.context().dirs())
        .expect("store")
        .reference_record(identity)
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| (held.key, held.digest))
}

/// What a resolution gives, as text a row compares: the identity it reached, or the error's code
/// and `details`.
fn outcome(result: Result<ResolvedAgent, OpError>) -> (String, Value) {
    match result {
        Ok(ResolvedAgent::Stored(agent)) => (agent.identity.to_string(), Value::Null),
        Ok(other) => panic!("not a stored agent: {other:?}"),
        Err(error) => {
            let object = error.to_error_object();
            (
                format!("{:?}", object.code),
                object.details.unwrap_or(Value::Null),
            )
        }
    }
}

/// A row's setup of the store.
type Setup<'a> = Box<dyn Fn(&Home) + 'a>;

/// A row's command.
type Command<'a> = Box<dyn Fn() -> Result<(), OpError> + 'a>;

/// Two registries, each with its own `acme/reviewer`, and two packages named `reviewer`.
struct Fixture {
    one: Registry,
    two: Registry,
    a: pandra_package::OciArtifact,
}

impl Fixture {
    fn new() -> Self {
        let a = block_on(simple("A\n"));
        let b = block_on(simple("B\n"));
        let (one, two) = (Registry::new(), Registry::new());
        one.registry.put_package("acme/reviewer", Some("1.0.0"), &a);
        one.registry.put_package("acme/reviewer", Some("2.0.0"), &b);
        one.registry.put_package("acme/other", Some("1.0.0"), &a);
        two.registry.put_package("acme/reviewer", Some("1.0.0"), &b);
        Self { one, two, a }
    }

    fn one(&self) -> String {
        format!("{}/acme/reviewer", self.one.host())
    }

    fn two(&self) -> String {
        format!("{}/acme/reviewer", self.two.host())
    }
}

#[test]
fn bare_names_resolve_in_order() {
    let fixture = Fixture::new();
    let (one, two) = (fixture.one(), fixture.two());
    let other = format!("{}/acme/other", fixture.one.host());
    let a = fixture.a.digest();
    let lockfile = TempDir::new();
    let pinned_by = lockfile.path().join("pandra-guild.lock");
    let rows: Vec<(&str, Setup<'_>, (String, Value))> = vec![
        (
            "a_local_name_wins",
            Box::new(|home| {
                pull_in(home, &format!("{one}:1.0.0"));
                build_local_reviewer(home);
            }),
            ("reviewer".to_owned(), Value::Null),
        ),
        (
            "one_installed_agent_runs",
            Box::new(|home| pull_in(home, &format!("{one}:1.0.0"))),
            (one.clone(), Value::Null),
        ),
        (
            "several_agents_are_ambiguous",
            Box::new(|home| {
                pull_in(home, &format!("{one}:1.0.0"));
                pull_in(home, &format!("{two}:1.0.0"));
            }),
            (
                "AgentAmbiguous".to_owned(),
                json!({"references": sorted([format!("{one}:1.0.0"), format!("{two}:1.0.0")])}),
            ),
        ),
        (
            "one_package_under_two_identities_is_ambiguous",
            Box::new(|home| {
                pull_in(home, &format!("{one}:1.0.0"));
                pull_in(home, &format!("{other}:1.0.0"));
            }),
            (
                "AgentAmbiguous".to_owned(),
                json!({"references": sorted([format!("{one}:1.0.0"), format!("{other}:1.0.0")])}),
            ),
        ),
        (
            "pins_only_give_not_found_with_pins",
            Box::new(|home| {
                pull_in(home, &format!("{one}:1.0.0"));
                pin(home, &one, a, &pinned_by);
                uninstall(home, &format!("{one}:1.0.0"));
            }),
            (
                "AgentNotFound".to_owned(),
                json!({"pins": [{
                    "reference": format!("{one}@{a}"),
                    "lockfile": pinned_by.to_str().expect("UTF-8"),
                }]}),
            ),
        ),
        (
            "sessions_never_resolve",
            Box::new(|home| {
                pull_in(home, &format!("{one}:1.0.0"));
                record_session(&home.context(), &Identity::Oci(one.clone()), a);
                uninstall(home, &format!("{one}:1.0.0"));
            }),
            ("AgentNotFound".to_owned(), Value::Null),
        ),
    ];
    for (row, setup, expected) in rows {
        let home = Home::new();
        setup(&home);

        let resolved = block_on(resolve_agent(&home.context(), "reviewer"));

        assert_eq!(outcome(resolved), expected, "{row}");
    }
}

fn sorted<const N: usize>(mut references: [String; N]) -> [String; N] {
    references.sort();
    references
}

/// Pins `digest` of the remote `identity` under its tag `1.0.0` by `lockfile`.
fn pin(home: &Home, identity: &str, digest: Digest, lockfile: &Path) {
    record_held(
        &home.context(),
        (
            &Identity::Oci(identity.to_owned()),
            RemoteRef::Tag("1.0.0".to_owned()),
        ),
        digest,
        None,
        FetchHolder::Pin {
            lockfile: lockfile.to_owned(),
        },
    );
}

/// A bare name that only a pin holds gives the command with the pinned reference, then the pull
/// that installs it.
#[test]
fn a_pinned_only_agent_gives_its_pin_steps() {
    let fixture = Fixture::new();
    let one = fixture.one();
    let a = fixture.a.digest();
    let home = Home::new();
    pull_in(&home, &format!("{one}:1.0.0"));
    pin(&home, &one, a, &home.path().join("w/pandra-guild.lock"));
    uninstall(&home, &format!("{one}:1.0.0"));

    let error = block_on(agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: "reviewer".to_owned(),
        },
    ))
    .expect_err("only a pin holds it");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert_eq!(
        steps(&error.to_error_object()),
        [
            (Some(format!("pandra agent inspect {one}@{a}")), false),
            (Some(format!("pandra pull {one}@{a}")), false),
        ]
    );
}

/// A tag the store has not installed is refused with the installed reference, which the step
/// names in its place.
#[test]
fn a_tag_that_is_not_installed_names_the_installed_one() {
    let fixture = Fixture::new();
    let one = fixture.one();
    let home = Home::new();
    pull_in(&home, &format!("{one}:2.0.0"));

    let error = block_on(agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: format!("{one}:1.0.0"),
        },
    ))
    .expect_err("1.0.0 is not installed");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert!(
        error.to_string().contains(&format!("{one}:2.0.0")),
        "{error}"
    );
    assert_eq!(
        error.to_error_object().details,
        Some(json!({ "installed": format!("{one}:2.0.0") }))
    );
    assert_eq!(
        steps(&error.to_error_object()),
        [(Some(format!("pandra agent inspect {one}:2.0.0")), false)]
    );
}

/// The steps that name what the store holds in place of a reference it has not installed come
/// with every command that refuses it: `agent trust`'s need the user, since approving is the
/// user's act, and `config show --agent` names the installed reference.
#[test]
fn a_reference_the_store_has_not_installed_gives_the_held_ones_steps() {
    type Setup = fn(&Home, &str, Digest);
    type Refused = fn(&Home, &str) -> OpError;
    type Steps = Vec<(Option<String>, bool)>;
    let installed: Setup = |home, one, _| pull_in(home, &format!("{one}:2.0.0"));
    let pinned: Setup = |home, one, a| {
        pull_in(home, &format!("{one}:1.0.0"));
        pin(home, one, a, &home.path().join("w/pandra-guild.lock"));
        uninstall(home, &format!("{one}:1.0.0"));
    };
    let fixture = Fixture::new();
    let one = fixture.one();
    let a = fixture.a.digest();
    let rows: [(&str, Setup, Refused, String, Steps); 5] = [
        (
            "trust_of_a_tag_not_installed",
            installed,
            refused_trust,
            format!("{one}:1.0.0"),
            vec![(Some(format!("pandra agent trust {one}:2.0.0")), true)],
        ),
        (
            "trust_of_a_name_only_a_pin_holds",
            pinned,
            refused_trust,
            "reviewer".to_owned(),
            vec![
                (Some(format!("pandra agent trust {one}@{a}")), true),
                (Some(format!("pandra pull {one}@{a}")), false),
            ],
        ),
        (
            "config_show_of_a_tag_not_installed",
            installed,
            refused_show,
            format!("{one}:1.0.0"),
            vec![(
                Some(format!("pandra config show --agent {one}:2.0.0")),
                false,
            )],
        ),
        (
            "config_setup_of_a_tag_not_installed",
            installed,
            refused_setup,
            format!("{one}:1.0.0"),
            vec![(Some(format!("pandra config setup {one}:2.0.0")), true)],
        ),
        (
            "config_show_without_a_configuration",
            installed,
            refused_show_without_config,
            format!("{one}:1.0.0"),
            vec![(
                Some(format!(
                    "pandra --no-config config show --agent {one}:2.0.0"
                )),
                false,
            )],
        ),
    ];
    for (row, setup, refused, reference, expected) in rows {
        let home = Home::new();
        setup(&home, &one, a);

        let error = refused(&home, &reference);

        assert_eq!(error.code(), ErrorCode::AgentNotFound, "{row}");
        assert_eq!(steps(&error.to_error_object()), expected, "{row}");
    }
}

fn refused_trust(home: &Home, reference: &str) -> OpError {
    block_on(agent_trust(
        &home.context(),
        TrustRequest {
            reference: reference.to_owned(),
        },
    ))
    .expect_err("not installed")
}

fn refused_show(home: &Home, reference: &str) -> OpError {
    block_on(config_show_agent(&home.context(), reference.to_owned())).expect_err("not installed")
}

fn refused_setup(home: &Home, reference: &str) -> OpError {
    let terminal = ContextOptions {
        interaction: Interaction::Terminal,
        ..ContextOptions::default()
    };
    block_on(config_setup(
        &home.context_with(terminal, &[]),
        reference.to_owned(),
    ))
    .expect_err("not installed")
}

fn without_config(home: &Home) -> Context {
    let options = ContextOptions {
        no_config: true,
        ..ContextOptions::default()
    };
    home.context_with(options, &[])
}

fn refused_show_without_config(home: &Home, reference: &str) -> OpError {
    block_on(config_show_agent(
        &without_config(home),
        reference.to_owned(),
    ))
    .expect_err("not installed")
}

/// An identity whose record keeps only a session's fetch entry holds no reference to remove, so
/// its removal is refused as that of an identity the store never recorded, without an empty list
/// of references.
#[test]
fn removing_an_identity_only_a_session_holds_lists_no_references() {
    let fixture = Fixture::new();
    let one = fixture.one();
    let home = Home::new();
    pull_in(&home, &format!("{one}:1.0.0"));
    record_session(
        &home.context(),
        &Identity::Oci(one.clone()),
        fixture.a.digest(),
    );
    uninstall(&home, &format!("{one}:1.0.0"));

    let error = block_on(agent_rm(
        &home.context(),
        AgentRemoveRequest {
            references: vec![one.clone()],
            force: Force::No,
        },
    ))
    .expect_err("nothing to remove")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::ReferenceWithoutTag);
    assert_eq!(
        error.message,
        format!("{one} names no tag or digest; add one, for example {one}:1.2.0")
    );
}

/// A package that only a session holds, whose fetch entry the record keeps, is no agent of its
/// identity for any command but `pull` and `run`.
#[test]
fn a_session_only_package_is_not_found() {
    let fixture = Fixture::new();
    let one = fixture.one();
    let identity = Identity::Oci(one.clone());
    let a = fixture.a.digest();
    let home = Home::new();
    pull_in(&home, &format!("{one}:1.0.0"));
    record_session(&home.context(), &identity, a);
    pull_in(&home, &format!("{one}:2.0.0"));
    let pinned = format!("{one}@{a}");
    let saved = home.path().join("saved.tar");
    let rows: Vec<(&str, Command<'_>)> = vec![
        (
            "agent_save",
            Box::new(|| {
                block_on(agent_save(
                    &home.context(),
                    SaveRequest {
                        reference: pinned.clone(),
                        output: saved.clone(),
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "sync",
            Box::new(|| {
                block_on(sync(
                    &home.context(),
                    SyncRequest {
                        reference: Some(pinned.clone()),
                        harness: None,
                        lockfile: LockfileMode::Frozen,
                        no_install_project: false,
                        member_preload: None,
                        backend: None,
                    },
                ))
                .map(drop)
            }),
        ),
        (
            "agent_inspect",
            Box::new(|| {
                block_on(agent_inspect(
                    &home.context(),
                    InspectRequest {
                        form: InspectForm::Json,
                        reference: pinned.clone(),
                    },
                ))
                .map(drop)
            }),
        ),
    ];
    for (row, command) in rows {
        let error = command().expect_err(row);

        assert_eq!(error.code(), ErrorCode::AgentNotFound, "{row}: {error}");
        assert!(
            error.to_string().contains(&format!("{one}:2.0.0")),
            "{row}: {error}"
        );
        assert!(!saved.exists(), "{row}");
        assert_eq!(
            installed(&home, &identity).map(|(key, _)| key).as_deref(),
            Some("tag:2.0.0"),
            "{row}"
        );
    }
}

/// Builds the project `reviewer` with `output`, as `pandra build` does in its directory.
fn build_reviewer(home: &Home, dir: &Path, output: BuildOutput) -> pandra_protocol::BuildDocument {
    let project = dir.join("reviewer");
    if !project.exists() {
        crate::remote::project(dir, Some("0.1.0"), "Read", "Local.\n", "");
    }
    let cx = ContextBuilder::new(&project)
        .vars(home.vars())
        .var("GIT_CEILING_DIRECTORIES", dir)
        .build()
        .expect("HOME is set");
    block_on(build(
        &cx,
        BuildRequest {
            project: None,
            output,
            lockfile: LockfileMode::Update,
        },
    ))
    .expect("build")
}

fn named(name: &str) -> BuildOutput {
    BuildOutput::Store {
        name: Some(name.parse().expect("a name")),
    }
}

#[test]
fn build_json_gives_the_previous_name() {
    let home = Home::new();
    let dir = TempDir::new();
    let first = build_reviewer(&home, dir.path(), named("a"))
        .package
        .package_digest;

    let renamed = build_reviewer(&home, dir.path(), named("b"));

    assert_eq!(renamed.package.previous_name.as_deref(), Some("a"));
    assert_eq!(renamed.package.package_digest, first);
    assert_eq!(listed(&home), ["b"]);
}

/// A build that renames its agent and changes its package names the package the old name held,
/// which goes with it, also when the new name was free.
#[test]
fn a_rename_of_a_changed_build_gives_the_previous_package() {
    let home = Home::new();
    let dir = TempDir::new();
    let first = build_reviewer(&home, dir.path(), named("a"))
        .package
        .package_digest;
    std::fs::write(dir.path().join("reviewer/instructions.md"), "Changed.\n")
        .expect("change the instructions");

    let renamed = build_reviewer(&home, dir.path(), named("b"));

    assert_eq!(renamed.package.previous_name.as_deref(), Some("a"));
    assert_eq!(renamed.package.previous_digest, Some(first));
    assert!(renamed.package.previous_deleted);
}

#[test]
fn an_explicit_name_shared_with_an_installed_agent_warns() {
    type Stores = fn(&Home, &Path) -> Vec<pandra_protocol::Issue>;
    let fixture = Fixture::new();
    let one = fixture.one();
    let rows: [(&str, Stores); 2] = [
        ("build", |home, dir| {
            build_reviewer(home, dir, named("reviewer")).warnings
        }),
        ("load", |home, dir| {
            let file = dir.join("reviewer.agent.tar");
            build_reviewer(home, dir, BuildOutput::File(file.clone()));
            block_on(agent_load(
                &home.context(),
                LoadRequest {
                    file,
                    name: Some("reviewer".parse().expect("a name")),
                },
            ))
            .expect("load")
            .warnings
        }),
    ];
    for (row, store) in rows {
        let home = Home::new();
        let dir = TempDir::new();
        pull_in(&home, &format!("{one}:1.0.0"));

        let warnings = store(&home, dir.path());

        let shared: Vec<Option<Value>> = warnings
            .into_iter()
            .filter(|issue| issue.code == IssueCode::NameShared)
            .map(|issue| issue.details)
            .collect();
        assert_eq!(
            shared,
            [Some(json!({"references": [format!("{one}:1.0.0")]}))],
            "{row}"
        );
    }
}

fn listed(home: &Home) -> Vec<String> {
    block_on(agent_ls(&home.context(), pandra_ops::ListScope::Held))
        .expect("list")
        .agents
        .into_iter()
        .map(|entry| entry.agent)
        .collect()
}

/// Without `--name`, a rebuild keeps the directory's name until the manifest's `name` changes.
#[test]
fn a_rebuild_keeps_its_name_until_the_manifest_name_changes() {
    let home = Home::new();
    let dir = TempDir::new();
    build_reviewer(&home, dir.path(), named("other"));

    build_reviewer(&home, dir.path(), BuildOutput::Store { name: None });
    assert_eq!(listed(&home), ["other"], "the same manifest name");

    let definition = dir.path().join("reviewer/pandra.toml");
    let text = std::fs::read_to_string(&definition).expect("read pandra.toml");
    let renamed = text.replace("name = \"reviewer\"", "name = \"writer\"");
    assert_ne!(renamed, text, "the manifest name is written as expected");
    std::fs::write(&definition, renamed).expect("write pandra.toml");
    build_reviewer(&home, dir.path(), BuildOutput::Store { name: None });
    assert_eq!(listed(&home), ["writer"], "a changed manifest name");
}

/// A local name recorded without its manifest `name`, as an earlier Pandra wrote it, is not kept by
/// a rebuild without `--name`, which takes the manifest `name`.
#[test]
fn a_name_without_its_manifest_name_gives_way_to_the_manifest_name() {
    let home = Home::new();
    let dir = TempDir::new();
    build_reviewer(&home, dir.path(), named("custom"));
    let names = home.data().join("store/names.json");
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(&names).expect("read the names")).expect("JSON");
    let removed = value["names"]["custom"]
        .as_object_mut()
        .expect("the entry of custom")
        .remove("manifest_name");
    assert!(removed.is_some(), "{value}");
    std::fs::write(&names, serde_json::to_vec(&value).expect("JSON")).expect("write the names");

    build_reviewer(&home, dir.path(), BuildOutput::Store { name: None });

    assert_eq!(listed(&home), ["reviewer"]);
}

/// Without `--name`, a load keeps the name its digest has.
#[test]
fn a_load_keeps_the_digests_name() {
    let home = Home::new();
    let dir = TempDir::new();
    let file = dir.path().join("reviewer.agent.tar");
    build_reviewer(&home, dir.path(), BuildOutput::File(file.clone()));
    for name in [Some("copy"), None] {
        block_on(agent_load(
            &home.context(),
            LoadRequest {
                file: file.clone(),
                name: name.map(|name| name.parse().expect("a name")),
            },
        ))
        .expect("load");
    }

    assert_eq!(listed(&home), ["copy"]);
}

/// A pull whose short name another installed agent or a local name has warns, naming them.
#[test]
fn a_pull_names_a_shared_name() {
    type Setup = fn(&Home, &str);
    type Expected = fn(&str) -> Vec<String>;
    let fixture = Fixture::new();
    let (one, two) = (fixture.one(), fixture.two());
    let rows: [(&str, Setup, Expected); 2] = [
        (
            "another_registrys_agent",
            |home, two| pull_in(home, &format!("{two}:1.0.0")),
            |two| vec![format!("{two}:1.0.0")],
        ),
        (
            "a_local_name",
            |home, _| build_local_reviewer(home),
            |_| vec!["reviewer".to_owned()],
        ),
    ];
    for (row, setup, expected) in rows {
        let home = Home::new();
        setup(&home, &two);

        let pulled = block_on(pull(
            &home.context(),
            PullRequest {
                reference: format!("{one}:1.0.0"),
            },
        ))
        .expect("pull");

        let shared: Vec<Option<Value>> = pulled
            .warnings
            .into_iter()
            .filter(|issue| issue.code == IssueCode::NameShared)
            .map(|issue| issue.details)
            .collect();
        assert_eq!(
            shared,
            [Some(json!({ "references": expected(&two) }))],
            "{row}"
        );
    }
}

/// A record that the shared-name warning cannot read refuses a pull before the pull installs
/// anything.
#[test]
fn an_unreadable_record_refuses_a_pull_before_it_installs() {
    let fixture = Fixture::new();
    let (one, two) = (fixture.one(), fixture.two());
    let home = Home::new();
    pull_in(&home, &format!("{one}:1.0.0"));
    let references = home.context().dirs().data_dir().join("store/references");
    let records = |references: &Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(references)
            .expect("the reference records")
            .map(|entry| entry.expect("a record").path())
            .collect()
    };
    let damaged = records(&references);
    for record in &damaged {
        std::fs::write(record, "not JSON").expect("damage the record");
    }

    let error = block_on(pull(
        &home.context(),
        PullRequest {
            reference: format!("{two}:1.0.0"),
        },
    ))
    .expect_err("a record cannot be read");

    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    assert_eq!(records(&references), damaged, "nothing was installed");
}
