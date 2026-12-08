//! Prune drops the pins whose lockfile is gone or no longer names their package, keeps those of a
//! lockfile it cannot read, and reads lockfiles only up to its budget.

use std::path::{Path, PathBuf};

use pandra_ops::OperationLimits;
use pandra_protocol::{ErrorCode, IssueCode};
use pandra_state::FetchHolder;

use super::*;

/// The identity every pin of these tests holds a package of.
pub(super) const IDENTITY: &str = "ghcr.io/acme/x";

impl Fixture {
    /// Pins `digest` of [`IDENTITY`] by `lockfile`.
    pub(super) fn pin(&self, lockfile: &Path, digest: Digest) {
        self.store
            .record_fetch(
                &self.lock(),
                &RecordedFetch {
                    name: Some("reviewer".parse().expect("a name")),
                    holder: FetchHolder::Pin {
                        lockfile: lockfile.to_owned(),
                    },
                    identity: Identity::Oci(IDENTITY.to_owned()),
                    reference: RemoteRef::Tag("1.0".to_owned()),
                    digest,
                    commit: None,
                    now: NOW.parse().expect("a timestamp"),
                    registry_names: BTreeMap::new(),
                },
                &NoPackageUsers,
            )
            .expect("pin");
    }

    /// The lockfiles that still pin a package, in path order.
    fn pinned_by(&self) -> Vec<PathBuf> {
        self.store
            .lockfile_pins()
            .expect("the pins")
            .into_keys()
            .collect()
    }
}

/// A `pandra-guild.lock` whose one member pins `digest` of [`IDENTITY`].
fn guild_lock(digest: &Digest) -> String {
    format!(
        "version = 1\n\n[[member]]\nname = \"reviewer\"\noci = \"{IDENTITY}:1.0\"\ndigest = \"{digest}\"\n"
    )
}

/// A `pandra.lock` whose base pins `digest` of [`IDENTITY`].
fn project_lock(digest: &Digest) -> String {
    format!("version = 1\n\n[base]\noci = \"{IDENTITY}:1.0\"\ndigest = \"{digest}\"\n")
}

/// The warnings of a lockfile prune could not read, each as the path its message names.
fn unread(document: &SystemPruneDocument) -> Vec<String> {
    document
        .warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::LockfileInvalid)
        .map(|issue| {
            let path = issue
                .message
                .strip_prefix("cannot read ")
                .and_then(|rest| rest.split_once(", so its pins stay: "))
                .unwrap_or_else(|| panic!("a lockfile's warning: {}", issue.message));
            path.0.to_owned()
        })
        .collect()
}

/// What a row puts at the path of its lockfile.
type Put = fn(&Path, &Digest, &Digest);

/// A row: its name, the lockfiles' file name, what goes at `a` and at `b`, the directories whose
/// pins stay, and those a warning names.
type Row = (
    &'static str,
    &'static str,
    Put,
    Put,
    &'static [&'static str],
    &'static [&'static str],
);

fn nothing(_: &Path, _: &Digest, _: &Digest) {}

/// The lockfile names `pinned`, the package its pin holds.
fn names_its_pin(path: &Path, pinned: &Digest, _: &Digest) {
    let text = if path.ends_with("pandra.lock") {
        project_lock(pinned)
    } else {
        guild_lock(pinned)
    };
    fs::write(path, text).expect("the lockfile");
}

/// The lockfile names `other`, a package its pin does not hold.
fn names_another(path: &Path, _: &Digest, other: &Digest) {
    fs::write(path, guild_lock(other)).expect("the lockfile");
}

/// A lockfile that names `other` behind a comment that takes it one byte past 4 MiB, the most a
/// project file may hold, so a prune that read it whole would drop the pin.
fn too_large(path: &Path, _: &Digest, other: &Digest) {
    let text = guild_lock(other);
    let padding = 4 * 1024 * 1024 + 1 - text.len() - 2;
    fs::write(path, format!("{text}#{}\n", " ".repeat(padding))).expect("the lockfile");
}

fn not_a_lockfile(path: &Path, _: &Digest, _: &Digest) {
    fs::write(path, "not a lockfile\n").expect("the lockfile");
}

fn unreadable(path: &Path, pinned: &Digest, other: &Digest) {
    use std::os::unix::fs::PermissionsExt as _;
    names_its_pin(path, pinned, other);
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("the mode");
}

fn fifo(path: &Path, _: &Digest, _: &Digest) {
    // rustix has no FIFO call on macOS.
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("the FIFO");
}

#[tokio::test]
async fn prune_drops_stale_pins() {
    // Each row's lockfile `a` pins one package and `b` another; a row keeps one of them, so a
    // prune that treats both alike fails it.
    let rows: [Row; 7] = [
        (
            "a_missing_lockfile_drops_its_pins",
            "pandra-guild.lock",
            nothing,
            names_its_pin,
            &["b"],
            &[],
        ),
        (
            "a_lockfile_that_moved_on_drops_the_old_pin",
            "pandra-guild.lock",
            names_another,
            names_its_pin,
            &["b"],
            &[],
        ),
        (
            "an_unreadable_lockfile_keeps_its_pins",
            "pandra-guild.lock",
            unreadable,
            nothing,
            &["a"],
            &["a"],
        ),
        (
            "a_fifo_lockfile_keeps_its_pins",
            "pandra-guild.lock",
            fifo,
            nothing,
            &["a"],
            &["a"],
        ),
        (
            "a_lockfile_past_the_size_limit_keeps_its_pins",
            "pandra-guild.lock",
            too_large,
            nothing,
            &["a"],
            &["a"],
        ),
        (
            "an_invalid_lockfile_keeps_its_pins",
            "pandra-guild.lock",
            not_a_lockfile,
            nothing,
            &["a"],
            &["a"],
        ),
        (
            "a_lockfile_that_still_pins_keeps_it",
            "pandra.lock",
            names_its_pin,
            nothing,
            &["a"],
            &[],
        ),
    ];
    for (row, file, put_a, put_b, kept, warned) in rows {
        // A mode of 000 refuses nobody to root.
        if row == "an_unreadable_lockfile_keeps_its_pins" && rustix::process::geteuid().is_root() {
            continue;
        }
        let fixture = Fixture::new();
        let dirs = TempDir::new();
        let lockfile = |dir: &str| dirs.path().join(dir).join(file);
        let packages = [package("A"), package("B"), package("C")];
        let [one, two, other] = packages.map(|package| fixture.publish(&package));
        for (dir, digest, put) in [("a", one, put_a), ("b", two, put_b)] {
            fs::create_dir(dirs.path().join(dir)).expect("the directory");
            fixture.pin(&lockfile(dir), digest);
            put(&lockfile(dir), &digest, &other);
        }

        let document = fixture.prune_document().await;

        let expected: Vec<PathBuf> = kept.iter().map(|dir| lockfile(dir)).collect();
        assert_eq!(fixture.pinned_by(), expected, "{row}");
        let kept_packages: Vec<bool> = [one, two]
            .iter()
            .map(|digest| package_dir(fixture.data(), digest).exists())
            .collect();
        assert_eq!(
            kept_packages,
            [kept.contains(&"a"), kept.contains(&"b")],
            "{row}"
        );
        let warned: Vec<String> = warned
            .iter()
            .map(|dir| lockfile(dir).display().to_string())
            .collect();
        assert_eq!(unread(&document), warned, "{row}");
        // Every row drops the pin of one of its two lockfiles.
        assert_eq!(document.removed.pins, 1, "{row}");
    }
}

#[tokio::test]
async fn prune_stops_reading_lockfiles_at_its_budget() {
    let dirs = TempDir::new();
    let lockfile = |dir: &str| dirs.path().join(dir).join("pandra-guild.lock");
    let probe = Fixture::new();
    let other = probe.publish(&package("other"));
    let text = guild_lock(&other);
    let size = u64::try_from(text.len()).expect("a size");
    // `a` and one byte, then half of `b`: `b`'s charge crosses what is left.
    let fixture = Fixture::with(
        ContextOptions {
            confirmations: pandra_ops::Confirmations::AssumeYes,
            limits: OperationLimits {
                prune_lockfile_bytes: size + 1 + size / 2,
                ..OperationLimits::default()
            },
            ..ContextOptions::default()
        },
        None,
    );
    for (dir, description) in [("a", "A"), ("b", "B"), ("c", "C")] {
        let digest = fixture.publish(&package(description));
        fs::create_dir(dirs.path().join(dir)).expect("the directory");
        fixture.pin(&lockfile(dir), digest);
        fs::write(lockfile(dir), &text).expect("a lockfile that moved on");
    }

    let document = fixture.prune_document().await;

    assert_eq!(fixture.pinned_by(), [lockfile("b"), lockfile("c")]);
    assert_eq!(document.removed.pins, 1);
    assert_eq!(
        unread(&document),
        [
            lockfile("b").display().to_string(),
            lockfile("c").display().to_string()
        ]
    );
}

/// A pin whose record prune wrote counts in the report of a prune that then fails to move the
/// package out of the store.
#[tokio::test]
async fn a_dropped_pin_counts_when_its_package_stays() {
    use std::os::unix::fs::PermissionsExt as _;
    // A mode of 555 refuses nobody to root.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    let dirs = TempDir::new();
    let digest = fixture.publish(&package("A"));
    fixture.pin(&dirs.path().join("pandra-guild.lock"), digest);
    let packages = fixture.data().join("store/packages/sha256");
    fs::set_permissions(&packages, fs::Permissions::from_mode(0o555)).expect("the mode");

    let error = system_prune_in(
        &fixture.cx,
        PruneRequest::default(),
        fixture.fallback_root.path(),
    )
    .await
    .expect_err("the package cannot be moved")
    .to_error_object();

    fs::set_permissions(&packages, fs::Permissions::from_mode(0o700)).expect("the mode");
    assert_eq!(error.code, ErrorCode::RemovalIncomplete);
    let details = error.details.expect("details");
    assert_eq!(details["document"]["removed"]["pins"], 1, "{details}");
    assert_eq!(fixture.pinned_by(), Vec::<PathBuf>::new());
    assert!(package_dir(fixture.data(), &digest).exists());
}
