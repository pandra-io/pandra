//! What `agent list` shows of each package's holders, and what `agent remove` removes of them: the
//! installed reference and local names, never a lockfile's pin.

use std::fs;
use std::path::PathBuf;

use pandra_ops::{
    AgentRemoveRequest, Force, ListScope, LoadRequest, PullRequest, TrustRequest, agent_load,
    agent_ls, agent_rm, agent_trust, pull,
};
use pandra_package::{Digest, write_package_file};
use pandra_protocol::{ErrorCode, HeldByKind, Identity};
use pandra_state::{ApprovalSubject, Approvals, FetchHolder, RemoteRef, Store};
use serde_json::{Value, json};

use crate::common::{record_held, record_session};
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

/// Loads `package` into the store under the local name `name`.
fn load_as(home: &Home, package: &pandra_package::OciArtifact, name: &str) {
    let file = home.path().join(format!("{name}.agent.tar"));
    fs::write(&file, write_package_file(package, None).expect("file")).expect("file");
    block_on(agent_load(
        &home.context(),
        LoadRequest {
            file,
            name: Some(name.parse().expect("a name")),
        },
    ))
    .expect("loaded");
}

/// One listed holder: its `reference`, `label`, `held_by`, and `lockfile`.
type Holder = (String, String, HeldByKind, Option<String>);

/// `acme/r` at `1.0.0` (A), `2.0.0` (B), and `3.0.0` (C), and D under the local name `a`: a session
/// holds A, whose fetch entry the record keeps, a guild's lockfile pins C, and B is installed.
struct Fixture {
    home: Home,
    _registry: Registry,
    r: String,
    digests: [pandra_package::Digest; 4],
    lockfile: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let packages = ["A\n", "B\n", "C\n", "D\n"].map(|text| block_on(simple(text)));
        let registry = Registry::new();
        for (tag, package) in ["1.0.0", "2.0.0", "3.0.0"].iter().zip(&packages) {
            registry.registry.put_package("acme/r", Some(tag), package);
        }
        let home = Home::new();
        let r = format!("{}/acme/r", registry.host());
        let identity = Identity::Oci(r.clone());
        pull_in(&home, &format!("{r}:1.0.0"));
        record_session(&home.context(), &identity, packages[0].digest());
        pull_in(&home, &format!("{r}:3.0.0"));
        let lockfile = home.path().join("guild/pandra-guild.lock");
        record_held(
            &home.context(),
            (&identity, RemoteRef::Tag("3.0.0".to_owned())),
            packages[2].digest(),
            None,
            FetchHolder::Pin {
                lockfile: lockfile.clone(),
            },
        );
        pull_in(&home, &format!("{r}:2.0.0"));
        load_as(&home, &packages[3], "a");
        Self {
            home,
            _registry: registry,
            r,
            digests: packages.map(|package| package.digest()),
            lockfile,
        }
    }
}

#[test]
fn agent_list_scopes() {
    let fixture = Fixture::new();
    let (r, [_, b, c, d]) = (&fixture.r, fixture.digests);
    let installed = (
        r.clone(),
        "reviewer".to_owned(),
        b,
        vec![(
            format!("{r}:2.0.0"),
            "2.0.0".to_owned(),
            HeldByKind::Installed,
            None,
        )],
    );
    let local = (
        "a".to_owned(),
        "a".to_owned(),
        d,
        vec![("a".to_owned(), "-".to_owned(), HeldByKind::LocalName, None)],
    );
    let pinned = (
        r.clone(),
        "reviewer".to_owned(),
        c,
        vec![(
            format!("{r}@{c}"),
            "3.0.0".to_owned(),
            HeldByKind::Pin,
            Some(fixture.lockfile.to_string_lossy().into_owned()),
        )],
    );
    let rows = [
        (
            "held_lists_installed_and_local_names",
            ListScope::Held,
            vec![installed.clone(), local.clone()],
        ),
        (
            "all_adds_pins_only",
            ListScope::All,
            vec![installed, pinned, local],
        ),
    ];
    // The order is not what this checks: the fixture's pin has a fetch time of its own clock.
    for (row, scope, mut expected) in rows {
        let agents = block_on(agent_ls(&fixture.home.context(), scope))
            .expect("listed")
            .agents;

        let mut listed: Vec<(String, String, pandra_package::Digest, Vec<Holder>)> = agents
            .into_iter()
            .map(|entry| {
                let holders = entry
                    .references
                    .into_iter()
                    .map(|held| (held.reference, held.label, held.held_by, held.lockfile))
                    .collect();
                (entry.agent, entry.name, entry.package_digest, holders)
            })
            .collect();
        listed.sort_by_key(|entry| entry.2);
        expected.sort_by_key(|entry| entry.2);
        assert_eq!(listed, expected, "{row}");
    }
}

/// Removes `input` without `--force`: the references it removed, or the refused error's code,
/// `details` without `removed`, and its steps.
fn removal(home: &Home, input: &str) -> Result<Vec<String>, (ErrorCode, Value, usize)> {
    block_on(agent_rm(
        &home.context(),
        AgentRemoveRequest {
            references: vec![input.to_owned()],
            force: Force::No,
        },
    ))
    .map(|document| {
        document
            .removed
            .into_iter()
            .map(|removed| removed.reference)
            .collect()
    })
    .map_err(|error| {
        let object = error.to_error_object();
        let mut details = object.details.unwrap_or(Value::Null);
        if let Some(details) = details.as_object_mut() {
            details.remove("removed");
        }
        (object.code, details, object.remediation.len())
    })
}

/// One identity's record after a removal: the identity, its installed key, and its number of pins.
type Recorded = (String, Option<String>, usize);

/// What the store holds after a removal: its local names, and each record in identity order.
fn holdings(home: &Home) -> (Vec<String>, Vec<Recorded>) {
    let store = Store::read_only(home.context().dirs());
    let names = store
        .names()
        .expect("the names")
        .iter()
        .map(|(name, _)| name.to_string())
        .collect();
    let mut records: Vec<Recorded> = store
        .reference_records()
        .expect("the records")
        .into_iter()
        .map(|record| {
            (
                record.identity.to_string(),
                record.installed.map(|held| held.key),
                record.pins.len(),
            )
        })
        .collect();
    records.sort();
    (names, records)
}

/// Pins `digest` of `identity` under its tag `1.0.0` by the lockfile [`LOCKFILE`].
fn pin(home: &Home, identity: &str, digest: Digest) {
    record_held(
        &home.context(),
        (
            &Identity::Oci(identity.to_owned()),
            RemoteRef::Tag("1.0.0".to_owned()),
        ),
        digest,
        None,
        FetchHolder::Pin {
            lockfile: PathBuf::from(LOCKFILE),
        },
    );
}

/// The lockfile the removal tests' pins name.
const LOCKFILE: &str = "/w/pandra-guild.lock";

/// `references` in the order a refusal lists them; the registries' ports decide it.
fn sorted<const N: usize>(mut references: [String; N]) -> [String; N] {
    references.sort();
    references
}

/// What a removal row expects: the outcome, then the local names and the records after it.
type Expected = (
    Result<Vec<String>, (ErrorCode, Value, usize)>,
    (Vec<String>, Vec<Recorded>),
);

/// A removal row's setup of the store.
type Setup<'a> = Box<dyn Fn(&Home) + 'a>;

/// `acme/r` of the registry `one` at `1.0.0` (the package `first`) and of the registry `two` at
/// `1.0.0`, both named `reviewer`, and a package `local` for a local name.
struct Removal {
    _registries: (Registry, Registry),
    one: String,
    two: String,
    first: Digest,
    local: pandra_package::OciArtifact,
}

impl Removal {
    fn new() -> Self {
        let [first, second, local] = ["A\n", "B\n", "C\n"].map(|text| block_on(simple(text)));
        let registries = (Registry::new(), Registry::new());
        registries
            .0
            .registry
            .put_package("acme/r", Some("1.0.0"), &first);
        registries
            .1
            .registry
            .put_package("acme/r", Some("1.0.0"), &second);
        Self {
            one: format!("{}/acme/r", registries.0.host()),
            two: format!("{}/acme/r", registries.1.host()),
            _registries: registries,
            first: first.digest(),
            local,
        }
    }

    /// `one`'s `1.0.0`, which a lockfile pins and nothing installed holds.
    fn pinned_only(&self, home: &Home) {
        let pinned = format!("{}@{}", self.one, self.first);
        pull_in(home, &pinned);
        pin(home, &self.one, self.first);
        assert_eq!(
            removal(home, &pinned),
            Ok(vec![pinned.clone()]),
            "the pinned reference uninstalls"
        );
    }

    /// The refusal of an agent only the pin of [`Removal::pinned_only`] holds, and what stays.
    fn pinned_only_refused(&self) -> Expected {
        let pins = json!({ "pins": [{
            "reference": format!("{}@{}", self.one, self.first),
            "lockfile": LOCKFILE,
        }] });
        (
            Err((ErrorCode::AgentNotFound, pins, 0)),
            (Vec::new(), vec![(self.one.clone(), None, 1)]),
        )
    }
}

/// A removal row: its name, its setup, the AGENT it removes, and what it expects.
type RemovalRow<'a> = (&'static str, Setup<'a>, String, Expected);

/// `identity` at `1.0.0`, the tag of [`Removal`]'s packages.
fn tagged(identity: &str) -> String {
    format!("{identity}:1.0.0")
}

/// The rows of [`removal_resolves_names_and_spares_pins`] whose AGENT is a bare name.
fn bare_name_rows(fixture: &Removal) -> Vec<RemovalRow<'_>> {
    let (one, two) = (&fixture.one, &fixture.two);
    let installed = |identity: &str, key: Option<&str>, pins: usize| {
        (identity.to_owned(), key.map(str::to_owned), pins)
    };
    vec![
        (
            "a_local_name_wins",
            Box::new(move |home| {
                pull_in(home, &tagged(one));
                load_as(home, &fixture.local, "reviewer");
            }),
            "reviewer".to_owned(),
            (
                Ok(vec!["reviewer".to_owned()]),
                (Vec::new(), vec![installed(one, Some("tag:1.0.0"), 0)]),
            ),
        ),
        (
            "a_short_name_removes_the_installed_reference",
            Box::new(move |home| pull_in(home, &tagged(one))),
            "reviewer".to_owned(),
            (
                Ok(vec![tagged(one)]),
                (Vec::new(), vec![installed(one, None, 0)]),
            ),
        ),
        (
            "a_short_name_whose_package_is_gone_removes_the_installed_reference",
            Box::new(move |home| {
                pull_in(home, &tagged(one));
                let package = home.data().join("store/packages/sha256");
                pandra_fs::remove_tree(&package.join(fixture.first.hex()))
                    .expect("the package removed");
            }),
            "reviewer".to_owned(),
            (Ok(vec![tagged(one)]), (Vec::new(), Vec::new())),
        ),
        (
            "an_ambiguous_short_name_is_refused",
            Box::new(move |home| {
                pull_in(home, &tagged(one));
                pull_in(home, &tagged(two));
            }),
            "reviewer".to_owned(),
            (
                Err((
                    ErrorCode::AgentAmbiguous,
                    json!({ "references": sorted([tagged(one), tagged(two)]) }),
                    1,
                )),
                (
                    Vec::new(),
                    vec![
                        installed(one, Some("tag:1.0.0"), 0),
                        installed(two, Some("tag:1.0.0"), 0),
                    ],
                ),
            ),
        ),
        (
            "an_agent_only_pins_hold_is_not_found",
            Box::new(move |home| fixture.pinned_only(home)),
            "reviewer".to_owned(),
            fixture.pinned_only_refused(),
        ),
    ]
}

/// The rows of [`removal_resolves_names_and_spares_pins`] whose AGENT is a reference or a digest.
fn reference_rows(fixture: &Removal) -> Vec<RemovalRow<'_>> {
    let one = &fixture.one;
    let installed = |identity: &str, key: Option<&str>, pins: usize| {
        (identity.to_owned(), key.map(str::to_owned), pins)
    };
    vec![
        (
            "a_bare_identity_only_pins_hold_is_not_found",
            Box::new(move |home| fixture.pinned_only(home)),
            one.clone(),
            fixture.pinned_only_refused(),
        ),
        (
            "a_digest_only_pins_hold_is_not_found",
            Box::new(move |home| fixture.pinned_only(home)),
            fixture.first.to_string(),
            fixture.pinned_only_refused(),
        ),
        (
            "a_pinned_reference_only_pins_hold_is_not_found",
            Box::new(move |home| fixture.pinned_only(home)),
            format!("{one}@{}", fixture.first),
            fixture.pinned_only_refused(),
        ),
        (
            "a_tag_only_pins_hold_is_not_found",
            Box::new(move |home| fixture.pinned_only(home)),
            format!("{one}:2.0.0"),
            fixture.pinned_only_refused(),
        ),
        (
            "a_tag_not_installed_names_the_installed_reference",
            Box::new(move |home| pull_in(home, &tagged(one))),
            format!("{one}:2.0.0"),
            (
                Err((
                    ErrorCode::AgentNotFound,
                    json!({ "installed": tagged(one) }),
                    1,
                )),
                (Vec::new(), vec![installed(one, Some("tag:1.0.0"), 0)]),
            ),
        ),
        (
            "a_pinned_digest_removes_the_installed_reference_only",
            Box::new(move |home| {
                pull_in(home, &tagged(one));
                pin(home, one, fixture.first);
            }),
            format!("{one}@{}", fixture.first),
            (
                Ok(vec![tagged(one)]),
                (Vec::new(), vec![installed(one, None, 1)]),
            ),
        ),
    ]
}

#[test]
fn removal_resolves_names_and_spares_pins() {
    let fixture = Removal::new();
    let rows = bare_name_rows(&fixture)
        .into_iter()
        .chain(reference_rows(&fixture));
    for (row, setup, input, (outcome, (names, mut records))) in rows {
        // Records are compared in identity order, which the registries' ports decide.
        records.sort();
        let home = Home::new();
        setup(&home);

        assert_eq!(removal(&home, &input), outcome, "{row}");
        assert_eq!(holdings(&home), (names, records), "{row}");
    }
}

/// A bare name that names nothing is refused from the records, before the store is opened, so a
/// fresh data directory gets no store.
#[test]
fn an_unknown_bare_name_creates_no_store() {
    let home = Home::new();

    let refused = removal(&home, "reviewer").map_err(|(code, _, steps)| (code, steps));

    assert_eq!(refused, Err((ErrorCode::AgentNotFound, 1)));
    assert!(!home.data().join("store").exists());
}

/// The approval of a source stays while a lockfile pins the source, so the guild's run of it is
/// not asked again once the installed reference goes.
#[test]
fn a_source_approval_stays_while_a_pin_stays() {
    let package = block_on(simple("A\n"));
    let registry = Registry::new();
    registry
        .registry
        .put_package("acme/r", Some("1.0.0"), &package);
    let source = format!("{}/acme/r", registry.host());
    let tagged = format!("{source}:1.0.0");
    let home = Home::new();
    pull_in(&home, &tagged);
    block_on(agent_trust(
        &home.context(),
        TrustRequest {
            reference: tagged.clone(),
        },
    ))
    .expect("trusted");
    pin(&home, &source, package.digest());

    let removed = block_on(agent_rm(
        &home.context(),
        AgentRemoveRequest {
            references: vec![tagged],
            force: Force::No,
        },
    ))
    .expect("removed")
    .removed;

    assert_eq!(removed[0].approval_removed, None);
    let approval = Approvals::read_only(home.context().dirs())
        .get(&ApprovalSubject::Source(Identity::Oci(source)))
        .expect("read the approval")
        .map(|record| record.approved_digest);
    assert_eq!(approval, Some(package.digest()));
}
