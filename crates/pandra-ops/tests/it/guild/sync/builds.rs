//! `guild sync` builds each project once for all its members, charges each read once, and reads
//! what changed again after a lockfile was written.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_ops::{
    GuildOptions, GuildSyncRequest, LockRequest, LockRequestMode, LockfileMode, OpError,
    OperationLimits, guild_sync, lock,
};
use pandra_package::Limits;
use pandra_project::LockMode;
use pandra_protocol::{ErrorCode, GuildDocument, HarnessKind, IssueCode, MemberOutcome};
use pandra_test_support::{FakeRegistry, GitFixture, PlainServer, RegistryScenario};

use crate::common::guild::{GuildFixture, member};
use crate::common::{Recorder, built_subjects, git_runs, logging_git, notes_entry};

use super::super::{guild_fixture, outcomes};
use super::big_members_approved;

/// Writes the project `name` at version 0.1.0 to `agents/<name>` of the guild's repository, with
/// `tables` after its instructions, and returns its directory.
fn project_at(fixture: &GuildFixture, name: &str, tables: &str) -> PathBuf {
    let dir = fixture.app().join("agents").join(name);
    fs::create_dir_all(&dir).expect("the project's directory");
    fs::write(
        dir.join("pandra.toml"),
        format!("name = \"{name}\"\nversion = \"0.1.0\"\n\n[[instructions]]\ntext = \"{name}.\"\n{tables}"),
    )
    .expect("pandra.toml");
    dir
}

/// The tables of a project on the local base `agents/base`.
const ON_BASE: &str = "\n[base]\npath = \"../base\"\n";

/// Writes the guild file with a `path` member for each `(name, directory)`.
fn path_members(fixture: &GuildFixture, members: &[(&str, &str)]) {
    let text: Vec<String> = members
        .iter()
        .map(|(name, dir)| member(name, &[("path", &format!("agents/{dir}"))]))
        .collect();
    fixture.write_guild_file(&text.join("\n"));
}

/// `guild sync` of every member for Claude Code, with `lockfile`.
async fn sync_with(
    cx: &pandra_ops::Context,
    lockfile: LockfileMode,
) -> Result<GuildDocument, OpError> {
    Box::pin(guild_sync(
        cx,
        GuildSyncRequest {
            names: Vec::new(),
            harness: Some(HarnessKind::ClaudeCode),
            lockfile,
            no_install_project: false,
            guild: GuildOptions::default(),
            backend: None,
        },
    ))
    .await
}

/// A context of `fixture` that records its events.
fn recorded(fixture: &GuildFixture) -> (pandra_ops::Context, Arc<Recorder>) {
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    (cx, events)
}

/// Writes `count` files of `size` bytes that do not compress, from a fixed seed, below `dir`.
fn incompressible(dir: &Path, count: usize, size: u64) {
    fs::create_dir_all(dir).expect("a directory");
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for index in 0..count {
        let bytes: Vec<u8> = (0..size)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect();
        fs::write(dir.join(format!("data-{index}.bin")), bytes).expect("a file");
    }
}

/// Writes a skill `name` with `SKILL.md` to `skills/<name>` of `project` and names it in its
/// definition.
fn add_skill(project: &Path, name: &str) -> PathBuf {
    let dir = project.join("skills").join(name);
    fs::create_dir_all(&dir).expect("the skill");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: S.\n---\n{name}\n"),
    )
    .expect("SKILL.md");
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("pandra.toml");
    write!(text, "\n[skills.{name}]\npath = \"skills/{name}\"\n").expect("write to a string");
    fs::write(definition, text).expect("pandra.toml");
    dir
}

/// Members that name one project, and two projects on one base, build each project once; each
/// member that takes a kept build gets the warnings its build gave.
#[tokio::test]
async fn sync_builds_each_project_once() {
    let fixture = GuildFixture::new().await.with_servers();
    project_at(&fixture, "base", "");
    let a = project_at(&fixture, "a", ON_BASE);
    project_at(&fixture, "b", ON_BASE);
    fs::write(fixture.root.path().join("elsewhere.txt"), "MIT\n").expect("a file");
    symlink(fixture.root.path().join("elsewhere.txt"), a.join("LICENSE")).expect("a link");
    path_members(&fixture, &[("a", "a"), ("b", "b"), ("a-again", "a")]);
    let (cx, events) = recorded(&fixture);

    let document = sync_with(&cx, LockfileMode::Frozen).await.expect("synced");

    assert_eq!(
        built_subjects(&events),
        ["base 0.1.0", "a 0.1.0", "b 0.1.0"]
    );
    assert_eq!(
        outcomes(&document),
        [
            ("a", MemberOutcome::Prepared),
            ("b", MemberOutcome::Prepared),
            ("a-again", MemberOutcome::Prepared),
        ]
    );
    let skipped: Vec<String> = document
        .warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::LicenseFileSkipped)
        .map(|issue| issue.details.as_ref().expect("details")["member"].to_string())
        .collect();
    assert_eq!(skipped, ["\"a\"", "\"a-again\""]);
}

/// A base that two members build on is charged to the command's budget once.
#[tokio::test]
async fn sync_charges_a_shared_base_once() {
    // The base's 100 KiB and the members' 10 KiB each fit the 212 KiB budget with the base
    // charged once, not twice; the base kept, its archive and its files, fits it too.
    let fixture = GuildFixture::new()
        .await
        .with_servers()
        .with_limits(OperationLimits {
            read: Limits {
                max_bytes: 212 << 10,
                ..Limits::default()
            },
            ..OperationLimits::default()
        });
    let base = project_at(&fixture, "base", "");
    let data = add_skill(&base, "data");
    fs::write(data.join("large.txt"), vec![b'x'; 100 << 10]).expect("a file");
    for name in ["a", "b"] {
        let own = add_skill(&project_at(&fixture, name, ON_BASE), "own");
        fs::write(own.join("notes.txt"), vec![b'x'; 10 << 10]).expect("a file");
    }
    path_members(&fixture, &[("a", "a"), ("b", "b")]);

    let document = sync_with(&fixture.context(), LockfileMode::Frozen)
        .await
        .expect("the base is charged once");

    assert_eq!(document.members.len(), 2);
}

/// After `--lock-update` writes a member's `pandra.lock`, its build reads `git status` again,
/// and with a current lockfile it reads the status the command read before.
#[tokio::test]
async fn a_written_lockfile_reads_the_work_tree_again() {
    let fixture = GuildFixture::new().await.with_servers();
    let served = &fixture.servers().repo;
    served.write(
        "skills/style/SKILL.md",
        b"---\nname: style\ndescription: S.\n---\nstyle\n",
    );
    served.commit_all("a skill");
    served.git(&["tag", "v0.4.0"]);
    let app = GitFixture::open(&fixture.app());
    app.set_config("remote.origin.url", "https://github.com/acme/app");
    project_at(&fixture, "p", "");
    project_at(
        &fixture,
        "q",
        &format!(
            "\n[skills.style]\ngit = \"{}\"\npath = \"skills/style\"\ntag = \"v0.4.0\"\n",
            fixture.git_url()
        ),
    );
    // A member after q names p again, whose build before the write is not taken after it.
    path_members(&fixture, &[("p", "p"), ("q", "q"), ("p-again", "p")]);
    app.commit_all("the guild and its members");
    let log = logging_git(&fixture.root.path().join("bin"));

    // (case, the status runs: one for p's build, and one for q's after its lockfile is written;
    // the builds of p)
    for (case, statuses, builds) in [
        ("q's lockfile written", 2, 2),
        ("q's lockfile current", 1, 1),
    ] {
        let (cx, events) = recorded(&fixture);

        sync_with(&cx, LockfileMode::Update)
            .await
            .unwrap_or_else(|error| panic!("{case}: {error:?}"));

        assert_eq!(
            git_runs(&log, "status --porcelain=v2"),
            statuses,
            "{case}: {}",
            fs::read_to_string(&log).unwrap_or_default()
        );
        let subjects = built_subjects(&events);
        assert_eq!(
            subjects
                .iter()
                .filter(|subject| *subject == "p 0.1.0")
                .count(),
            builds,
            "{case}: {subjects:?}"
        );
        app.commit_all("q's lockfile");
        fs::remove_file(&log).expect("clear the log");
    }
}

/// A member's fetch reports what it fetched, and a member that takes the kept build of the same
/// project reports what its own fetch found: an entry the store already holds is not reported
/// again, as two `guild sync` runs of one member each would report it.
#[tokio::test]
async fn a_fetch_warning_comes_from_each_fetch() {
    let fixture = GuildFixture::new().await.with_servers();
    let scenario = Arc::new(std::sync::Mutex::new(RegistryScenario {
        entries: vec![notes_entry("1.4.0", "active", &[])],
        ..RegistryScenario::default()
    }));
    let shared = Arc::clone(&scenario);
    let registry = PlainServer::start(move |request| {
        let scenario = shared.lock().expect("not poisoned").clone();
        FakeRegistry::new(scenario).handler()(request)
    });
    let notes = project_at(
        &fixture,
        "notes",
        &format!(
            "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\n",
            registry.url("")
        ),
    );
    lock(
        &fixture.context_in(&notes, pandra_ops::ContextOptions::default(), &[]),
        LockRequest {
            mode: LockRequestMode::Run(LockMode::Sync),
        },
    )
    .await
    .expect("locked");
    scenario.lock().expect("not poisoned").entries = vec![notes_entry("1.4.0", "deprecated", &[])];
    fs::remove_dir_all(fixture.data().join("sources")).expect("empty the source store");
    path_members(&fixture, &[("first", "notes"), ("second", "notes")]);

    let document = sync_with(&fixture.context(), LockfileMode::Frozen)
        .await
        .expect("synced");

    let deprecated: Vec<String> = document
        .warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::McpRegistryVersionDeprecated)
        .map(|issue| issue.details.as_ref().expect("details")["member"].to_string())
        .collect();
    assert_eq!(deprecated, ["\"first\""]);
}

/// The base lock resolution builds is charged to lock resolution's budget, and the build after it
/// charges the command's budget for it, so the two never share a charge.
#[tokio::test]
async fn lock_resolution_keeps_its_builds_apart() {
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    big_members_approved(&fixture, 160 << 10).await;
    // `big-a`'s 160 KiB and the 100 KiB of the path member's base exceed the 256 KiB budget; the
    // base kept, its archive and its files, would fit it.
    let base = project_at(&fixture, "base", "");
    let data = add_skill(&base, "data");
    fs::write(data.join("large.txt"), vec![b'x'; 100 << 10]).expect("a file");
    project_at(&fixture, "local", ON_BASE);
    fixture.write_guild_file(&format!(
        "{}\n{}",
        member(
            "big-a",
            &[(
                "oci",
                &format!("{}/acme/big-a:1.0.0", fixture.registry.host())
            )]
        ),
        member("local", &[("path", "agents/local")])
    ));
    fixture.lock().await;

    let error = sync_with(&fixture.context(), LockfileMode::Update)
        .await
        .expect_err("the base is charged to the command too");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
}

/// With `--lock-update`, each lock resolution builds the base in its own scope, and the members'
/// builds take the base the command keeps.
#[tokio::test]
async fn a_lock_update_reuses_the_base_the_command_keeps() {
    let fixture = GuildFixture::new().await.with_servers();
    project_at(&fixture, "base", "");
    project_at(&fixture, "a", ON_BASE);
    project_at(&fixture, "b", ON_BASE);
    path_members(&fixture, &[("a", "a"), ("b", "b")]);
    sync_with(&fixture.context(), LockfileMode::Update)
        .await
        .expect("the lockfiles written");
    let (cx, events) = recorded(&fixture);

    sync_with(&cx, LockfileMode::Update).await.expect("synced");

    // a's lock resolution, a's build, then b's lock resolution; b's build takes a's base.
    assert_eq!(
        built_subjects(&events),
        [
            "base 0.1.0",
            "base 0.1.0",
            "a 0.1.0",
            "base 0.1.0",
            "b 0.1.0"
        ]
    );
}

/// The data of a base whose bytes do not compress, so the archive takes as much as the files.
const SIZE: u64 = 16 << 10;
/// The empty files of a base, which cost paths and entries rather than bytes.
const FILES: usize = 100;

/// What the base's skill of data holds.
enum Data {
    /// `SIZE` bytes.
    Bytes,
    /// `FILES` empty files.
    Empty,
    /// Nothing.
    None,
}

/// What `a` of a [`BoundRow`] holds beyond its instructions and its base.
enum Extra {
    Nothing,
    /// License texts in `a`'s `LICENSES/` whose names the package format does not allow, each
    /// left out with a warning.
    SkippedLicenses(usize),
    /// A variable `a` declares, with a description of this many characters, which its
    /// `agent.json` holds, and so the config blob of its archive.
    Described(usize),
}

/// A row of [`a_build_past_the_bound_is_built_again`].
struct BoundRow {
    case: &'static str,
    limits: Limits,
    data: Data,
    /// Whether `a` leaves the base's skill of data out of its tree.
    exclude: bool,
    /// What `a` holds beyond its instructions and its base.
    extra: Extra,
    /// The `building` events of `a`.
    builds: usize,
}

/// `count` letters and digits that compress little, from a fixed seed.
fn alphanumeric(count: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(ALPHABET[usize::from(state.to_le_bytes()[0]) % ALPHABET.len()])
        })
        .collect()
}

/// The `building` events of `a` in a `guild sync` of `a` and `a-again`, which name one project
/// on a local base, set up as `row` says.
async fn builds_of_a(row: &BoundRow) -> (usize, Vec<String>) {
    let fixture = GuildFixture::new()
        .await
        .with_servers()
        .with_limits(OperationLimits {
            read: row.limits,
            ..OperationLimits::default()
        });
    let base = project_at(&fixture, "base", "");
    let data = add_skill(&base, "data");
    match row.data {
        Data::Bytes => incompressible(&data, 1, SIZE),
        Data::Empty => {
            for index in 0..FILES {
                fs::write(data.join(format!("empty-{index}")), "").expect("a file");
            }
        }
        Data::None => {}
    }
    add_skill(&base, "kept");
    let mut tables = if row.exclude {
        "\n[base]\npath = \"../base\"\nexclude-skills = [\"data\"]\n"
    } else {
        ON_BASE
    }
    .to_owned();
    if let Extra::Described(count) = row.extra {
        write!(
            tables,
            "\n[env.NOTES]\ndescription = \"{}\"\n",
            alphanumeric(count)
        )
        .expect("write to a string");
    }
    let a = project_at(&fixture, "a", &tables);
    if let Extra::SkippedLicenses(count) = row.extra {
        fs::create_dir(a.join("LICENSES")).expect("LICENSES");
        for index in 0..count {
            fs::write(a.join(format!("LICENSES/not-a-license-{index}.txt")), "")
                .expect("a license text");
        }
    }
    path_members(&fixture, &[("a", "a"), ("a-again", "a")]);
    let (cx, events) = recorded(&fixture);

    sync_with(&cx, LockfileMode::Frozen)
        .await
        .unwrap_or_else(|error| panic!("{}: {error:?}", row.case));

    let subjects = built_subjects(&events);
    let builds = subjects
        .iter()
        .filter(|subject| *subject == "a 0.1.0")
        .count();
    (builds, subjects)
}

/// What a scope keeps stays within the read budget: a build that would take it past the bound
/// is built again at its next use, whether by its bytes, its config blob, its entries, the paths
/// it was built from, or the warnings kept with it, and one that takes it exactly to the bound
/// is kept.
#[tokio::test]
async fn a_build_past_the_bound_is_built_again() {
    let rows = [
        BoundRow {
            case: "within the bound",
            limits: Limits {
                max_bytes: SIZE * 6,
                ..Limits::default()
            },
            data: Data::Bytes,
            exclude: false,
            extra: Extra::Nothing,
            builds: 1,
        },
        // The read fits, and so does the base kept, about twice its data; the base and `a`
        // kept together take about four times it.
        BoundRow {
            case: "past the bound by bytes",
            limits: Limits {
                max_bytes: SIZE * 3,
                ..Limits::default()
            },
            data: Data::Bytes,
            exclude: false,
            extra: Extra::Nothing,
            builds: 2,
        },
        // The base kept counts its files in its tree and in its paths, and `a` the same again.
        BoundRow {
            case: "past the bound by entries",
            limits: Limits {
                max_entries: FILES * 2 + 60,
                ..Limits::default()
            },
            data: Data::Empty,
            exclude: false,
            extra: Extra::Nothing,
            builds: 2,
        },
        // `a`'s tree leaves the files out, but the paths it was built from hold them.
        BoundRow {
            case: "past the bound by the paths built from",
            limits: Limits {
                max_entries: FILES * 2 + 60,
                ..Limits::default()
            },
            data: Data::Empty,
            exclude: true,
            extra: Extra::Nothing,
            builds: 2,
        },
        // The packages fit, but the warnings kept with `a`, one for each license text it left
        // out, do not.
        BoundRow {
            case: "past the bound by the warnings kept",
            limits: Limits {
                max_bytes: 24 << 10,
                ..Limits::default()
            },
            data: Data::None,
            exclude: false,
            extra: Extra::SkippedLicenses(200),
            builds: 2,
        },
        // The base kept takes 211 entries: 108 in its tree (its `FILES` files, `agent.json`,
        // `instructions.md`, `plugin.json`, `skills`, `skills/data`, `skills/kept`, and their
        // `SKILL.md` files) and 103 paths (its files, both `SKILL.md` files, and `pandra.toml`);
        // `a` takes the same tree and those paths with its own `pandra.toml`, 212.
        BoundRow {
            case: "at the bound by entries",
            limits: Limits {
                max_entries: 423,
                ..Limits::default()
            },
            data: Data::Empty,
            exclude: false,
            extra: Extra::Nothing,
            builds: 1,
        },
        BoundRow {
            case: "one past the bound by entries",
            limits: Limits {
                max_entries: 422,
                ..Limits::default()
            },
            data: Data::Empty,
            exclude: false,
            extra: Extra::Nothing,
            builds: 2,
        },
        // `a`'s description takes its bytes three times, in `agent.json` of its tree, in its
        // archive, and in the config blob: the base and `a` kept fit without the config blob,
        // about 50 KiB, and not with it, about 66 KiB.
        BoundRow {
            case: "past the bound by the config blob",
            limits: Limits {
                max_bytes: 56 << 10,
                ..Limits::default()
            },
            data: Data::None,
            exclude: false,
            extra: Extra::Described(16 << 10),
            builds: 2,
        },
    ];
    for row in rows {
        let (builds, subjects) = builds_of_a(&row).await;
        assert_eq!(builds, row.builds, "{}: {subjects:?}", row.case);
    }
}
