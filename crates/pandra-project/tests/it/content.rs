//! Collecting a project's local content: the parts of the instructions and the prompt,
//! the skills, and the license files, read from trees that may come from anyone.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_fs::{Budget, EnvVars};
use pandra_git::{Repositories, Unheld, UnheldKind};
use pandra_package::{FileMode, MAX_BYTES, MAX_ENTRIES, Node, SkillName, Tree};
use pandra_project::{
    BuildError, BuildWarning, Confinement, Limit, LocalContent, Location, PartSlot, Project,
    SkipReason, SourceProblem, collect_local, read_local_plugins, resolve_local_dir,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::{GitFixture, TempDir, git_env};

use crate::common::git_home_env;

mod ignore;

/// The permissions of an executable file.
const EXECUTABLE: u32 = 0o755;

/// A project directory `project` beside a directory `home` that the snapshot names as `HOME`, so
/// the host's Git configuration is never read.
struct Fixture {
    _dir: TempDir,
    /// The canonical temporary directory, which holds `project` and `home`.
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        for name in ["project", "home"] {
            fs::create_dir(root.join(name)).expect("create directory");
        }
        Self { _dir: dir, root }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    /// The absolute path of `rel`, relative to the project.
    fn path(&self, rel: &str) -> PathBuf {
        self.project().join(rel)
    }

    fn define(&self, definition: &str) {
        self.write("pandra.toml", definition);
    }

    /// Writes the file `rel`, relative to the project, creating its parents.
    fn write(&self, rel: &str, contents: impl AsRef<[u8]>) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create directories");
        fs::write(path, contents).expect("write file");
    }

    fn write_executable(&self, rel: &str, contents: &str) {
        self.write(rel, contents);
        fs::set_permissions(self.path(rel), fs::Permissions::from_mode(EXECUTABLE))
            .expect("make executable");
    }

    /// Makes `rel`, relative to the project, a symbolic link to `target`.
    fn link(&self, rel: &str, target: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create directories");
        symlink(target, path).expect("create link");
    }

    fn collect(&self) -> Result<LocalContent, BuildError> {
        self.collect_within(&mut Budget::new(MAX_ENTRIES, MAX_BYTES))
    }

    fn collect_within(&self, budget: &mut Budget) -> Result<LocalContent, BuildError> {
        collect_local(&self.open(), &Repositories::new(&self.env()), budget)
    }

    fn open(&self) -> Project {
        Project::open(&self.project(), &ReservedEnv::pandra()).expect("the project opens")
    }

    /// The environment Git reads, with `HOME` in the fixture.
    fn env(&self) -> EnvVars {
        git_home_env(&self.root.join("home"))
    }
}

/// A definition with one local `[skills.<key>]` table for each `(key, path)`.
fn skills(entries: &[(&str, &str)]) -> String {
    let mut definition = String::from("name = \"agent\"\n");
    for (key, path) in entries {
        write!(definition, "\n[skills.{key}]\npath = \"{path}\"\n").expect("write to a string");
    }
    definition
}

/// A `SKILL.md` whose front matter names the skill `name`.
fn skill_md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: Does {name}.\n---\nBody.\n")
}

fn skill_name(name: &str) -> SkillName {
    name.parse().expect("a valid skill name")
}

/// Every entry of `tree` with the mode of each file, in path order.
fn listing(tree: &Tree) -> Vec<(&str, Option<FileMode>)> {
    tree.iter()
        .map(|(path, node)| {
            let mode = match node {
                Node::File(file) => Some(file.mode()),
                Node::Directory => None,
            };
            (path.as_str(), mode)
        })
        .collect()
}

fn ready(text: &str) -> PartSlot {
    PartSlot::Ready(text.to_owned())
}

#[test]
fn instructions_and_prompt_keep_their_slots() {
    let fixture = Fixture::new();
    fixture.define(
        r#"name = "agent"

[[instructions]]
path = "instructions.md"

[[instructions]]
git = "https://github.com/acme/prompts"
path = "base.md"

[[instructions]]
text = "Be brief.\n"

[prompt]
path = "prompts/initial.md"
"#,
    );
    fixture.write("instructions.md", "Review carefully.\n");
    fixture.write("prompts/initial.md", "Start.\n");

    let content = fixture.collect().expect("collect");
    assert_eq!(
        content.instructions,
        [
            ready("Review carefully."),
            PartSlot::External,
            ready("Be brief.")
        ]
    );
    assert_eq!(content.prompt, Some(ready("Start.")));
    assert_eq!(
        content.packaged,
        [
            fixture.path("instructions.md"),
            fixture.path("prompts/initial.md")
        ]
    );
    // The parts are joined only when the package is assembled, so the tree holds none of them.
    assert_eq!(content.tree, Tree::new());
}

#[test]
fn empty_part_names_its_entry() {
    let fixture = Fixture::new();
    fixture.define(
        "name = \"agent\"\n\n[[instructions]]\ntext = \"x\"\n\n[[instructions]]\ntext = \"  \"\n",
    );

    let error = fixture.collect().expect_err("an empty part fails");
    assert!(
        matches!(
            &error,
            BuildError::Source { entry, location, problem: SourceProblem::Empty }
                if entry == "[[instructions]] #2" && location.line == 6
        ),
        "{error:?}"
    );
}

#[test]
fn skill_is_stored_under_its_skill_md_name() {
    let fixture = Fixture::new();
    fixture.define(&skills(&[("review", "skills/review-dir")]));
    fixture.write("skills/review-dir/SKILL.md", skill_md("review"));
    fixture.write_executable("skills/review-dir/scripts/run.sh", "#!/bin/sh\n");

    let content = fixture.collect().expect("collect");
    assert_eq!(content.skills, [skill_name("review")]);
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/review", None),
            ("skills/review/SKILL.md", Some(FileMode::Regular)),
            ("skills/review/scripts", None),
            ("skills/review/scripts/run.sh", Some(FileMode::Executable)),
        ]
    );
    let skill_file = content.tree.file("skills/review/SKILL.md").expect("a file");
    assert_eq!(skill_file.contents(), skill_md("review").as_bytes());
    assert_eq!(
        content.packaged,
        [
            fixture.path("skills/review-dir/SKILL.md"),
            fixture.path("skills/review-dir/scripts/run.sh")
        ]
    );
}

#[test]
fn skill_path_without_skill_md_fails() {
    let fixture = Fixture::new();
    fixture.write("skills/file.md", "# Not a skill\n");
    fixture.write("skills/plain/README.md", "# Not a skill\n");
    for path in ["skills/file.md", "skills/plain"] {
        fixture.define(&skills(&[("s", path)]));
        let error = fixture.collect().expect_err("not a skill");
        assert!(
            matches!(
                &error,
                BuildError::Source { entry, problem: SourceProblem::NotSkillDirectory { path: found }, .. }
                    if entry == "[skills.s]" && *found == fixture.path(path)
            ),
            "{path}: {error:?}"
        );
    }
}

#[test]
fn a_key_must_be_the_skill_name() {
    let fixture = Fixture::new();
    fixture.write("skills/review/SKILL.md", skill_md("review"));

    fixture.define(&skills(&[("reviewer", "skills/review")]));
    let error = fixture.collect().expect_err("the key is not the name");
    assert!(
        matches!(
            &error,
            BuildError::SkillKeyMismatch { key, name, location }
                if *key == skill_name("reviewer")
                    && *name == skill_name("review")
                    && location.line == 3
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "pandra.toml: `[skills.reviewer]` names a skill whose SKILL.md says `name: review`"
    );

    fixture.define(&skills(&[("review", "skills/review")]));
    assert_eq!(
        fixture.collect().expect("collect").skills,
        [skill_name("review")]
    );
}

#[test]
fn links_in_a_skill_are_listed() {
    let fixture = Fixture::new();
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    fixture.link("skills/a/x", "SKILL.md");
    fixture.link("skills/a/sub/y", "../SKILL.md");
    fixture.write("skills/b/SKILL.md", skill_md("b"));
    fixture.link("skills/linked", "b");
    fixture.link("through", "skills");

    fixture.define(&skills(&[("a", "skills/a")]));
    let error = fixture.collect().expect_err("links in the skill");
    let want = [fixture.path("skills/a/sub/y"), fixture.path("skills/a/x")];
    assert!(
        matches!(&error, BuildError::Source { problem: SourceProblem::Links(links), .. } if *links == want),
        "{error:?}"
    );

    // The selected path, and a directory on the way to it, name the link and its target.
    for (path, link, target) in [
        ("skills/linked", "skills/linked", "b"),
        ("through/b", "through", "skills"),
    ] {
        fixture.define(&skills(&[("s", path)]));
        let error = fixture.collect().expect_err("a linked path");
        assert!(
            matches!(
                &error,
                BuildError::Source { problem: SourceProblem::Link { link: found, target: points_to }, .. }
                    if *found == fixture.path(link) && points_to == Path::new(target)
            ),
            "{path}: {error:?}"
        );
    }
}

#[test]
fn license_files_are_collected_or_skipped() {
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n");
    GitFixture::init(&fixture.project());
    fixture.write(".gitignore", "LICENSE-ignored\n");
    fixture.write("LICENSE", "MIT License\n");
    fixture.write("NOTICE.md", "Notices\n");
    fixture.write("LICENSES/MIT.txt", "MIT License\n");
    fixture.write("README.md", "Not a license\n");
    fixture.write("license.md", "lower case\n");
    fixture.write_executable("LICENSE-X", "#!/bin/sh\n");
    fixture.link("COPYING", "LICENSE");
    fixture.write("NOTICE.", "trailing dot\n");
    fixture.write("LICENSES/README.md", "Not a license text\n");
    fixture.write("LICENSES/sub/MIT.txt", "nested\n");
    // Ignored before its type is checked, so no warning names the link.
    fixture.link("LICENSE-ignored", "LICENSE");

    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("LICENSE", Some(FileMode::Regular)),
            ("LICENSES", None),
            ("LICENSES/MIT.txt", Some(FileMode::Regular)),
            ("NOTICE.md", Some(FileMode::Regular)),
        ]
    );
    let skipped = |rel: &str, reason| BuildWarning::LicenseFileSkipped {
        path: PathBuf::from(rel),
        reason,
    };
    assert_eq!(
        content.warnings,
        [
            skipped(
                "COPYING",
                SkipReason::Link {
                    target: PathBuf::from("LICENSE")
                }
            ),
            skipped("LICENSE-X", SkipReason::Executable),
            skipped("LICENSES/README.md", SkipReason::NotLicenseText),
            skipped("LICENSES/sub", SkipReason::Directory),
            skipped("NOTICE.", SkipReason::InvalidName),
            skipped("license.md", SkipReason::CaseMismatch),
        ]
    );
    assert_eq!(
        content.packaged,
        [
            fixture.path("LICENSE"),
            fixture.path("LICENSES/MIT.txt"),
            fixture.path("NOTICE.md")
        ]
    );
}

#[test]
fn parent_directory_sources_are_allowed() {
    let fixture = Fixture::new();
    fixture.define(&skills(&[("style", "../shared/style")]));
    // The shared directory is its own repository, whose ignore rules apply to it.
    let shared = GitFixture::init(&fixture.root.join("shared"));
    shared.write(".gitignore", b"*.log\n");
    shared.write("style/SKILL.md", skill_md("style").as_bytes());
    shared.write("style/debug.log", b"ignored\n");

    let content = fixture.collect().expect("collect");
    assert_eq!(content.skills, [skill_name("style")]);
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/style", None),
            ("skills/style/SKILL.md", Some(FileMode::Regular)),
        ]
    );
}

#[test]
fn budget_stops_large_sources() {
    let fixture = Fixture::new();
    fixture.write("skills/big/SKILL.md", skill_md("big"));
    for index in 1..=5 {
        fixture.write(&format!("skills/big/{index}.md"), "x\n");
    }
    for name in ["a", "b"] {
        fixture.write(&format!("skills/{name}/SKILL.md"), skill_md(name));
        for index in 1..=2 {
            fixture.write(&format!("skills/{name}/{index}.md"), "x\n");
        }
    }

    // Six entries in one skill, and three in each of two skills that share the budget.
    for paths in [
        &[("big", "skills/big")][..],
        &[("a", "skills/a"), ("b", "skills/b")],
    ] {
        fixture.define(&skills(paths));
        let mut budget = Budget::new(5, 1_000);
        let error = fixture
            .collect_within(&mut budget)
            .expect_err("too many entries");
        assert!(
            matches!(
                error,
                BuildError::Limits {
                    exceeded: Limit::Entries(5)
                }
            ),
            "{paths:?}: {error:?}"
        );
    }

    fixture.define(&skills(&[("a", "skills/a")]));
    let mut budget = Budget::new(5, 10);
    let error = fixture
        .collect_within(&mut budget)
        .expect_err("too many bytes");
    assert!(
        matches!(
            error,
            BuildError::Limits {
                exceeded: Limit::Bytes(10)
            }
        ),
        "{error:?}"
    );
}

#[test]
fn license_candidates_count_as_entries_and_skipped_files_are_not_read() {
    // Links are skipped without being read, yet each counts.
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n");
    for index in 1..=5 {
        fixture.link(&format!("LICENSES/LicenseRef-{index}.txt"), "MIT.txt");
    }
    let error = fixture
        .collect_within(&mut Budget::new(3, 1_000))
        .expect_err("too many candidates");
    assert!(
        matches!(
            error,
            BuildError::Limits {
                exceeded: Limit::Entries(3)
            }
        ),
        "{error:?}"
    );

    // A file the format does not allow is skipped from its name, so its contents never count.
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n");
    fixture.write("license.md", "x".repeat(100));
    let content = fixture
        .collect_within(&mut Budget::new(3, 10))
        .expect("collect");
    assert_eq!(
        content.warnings,
        [BuildWarning::LicenseFileSkipped {
            path: PathBuf::from("license.md"),
            reason: SkipReason::CaseMismatch,
        }]
    );
}

#[test]
fn a_local_plugin_counts_only_its_taken_skills() {
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n\n[plugins.demo]\npath = \"p\"\nexclude-skills = [\"b\"]\n");
    fixture.write("p/.claude-plugin/plugin.json", r#"{"name":"demo"}"#);
    fixture.write("p/skills/a/SKILL.md", skill_md("a"));
    fixture.write("p/skills/b/SKILL.md", skill_md("b"));
    fixture.write("p/bin/tool", "x".repeat(4096));

    // The plugins are read within a budget of the build's size, 8 KiB, which holds all of the
    // plugin's files; the build's own budget, partly taken as by external content, has room
    // left for `bytes` only.
    let left = |bytes: u64| {
        let mut budget = Budget::new(MAX_ENTRIES, 8192);
        budget
            .take_content(0, 8192 - bytes)
            .expect("the budget has room");
        budget
    };

    // The room left fits the taken skill and not the plugin's other files.
    let content = fixture
        .collect_within(&mut left(1024))
        .expect("only the taken skill counts");
    assert_eq!(content.packaged, [fixture.path("p/skills/a/SKILL.md")]);
    let [plugin] = content.plugins.as_slice() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.name.as_str(), "demo");
    assert_eq!(plugin.skills.len(), 2);

    // The taken skill counts against the build's budget.
    let too_small = u64::try_from(skill_md("a").len() - 1).expect("a small length");
    let error = fixture
        .collect_within(&mut left(too_small))
        .expect_err("the taken skill counts");
    assert!(
        matches!(
            error,
            BuildError::Limits {
                exceeded: Limit::Bytes(_)
            }
        ),
        "{error:?}"
    );
}

/// A row: its name, the hooks file, the definition, the files packaged, and the limit.
type Row<'a> = (&'a str, &'a str, String, Vec<PathBuf>, Option<Limit>);

/// A plugin of which the agent takes a hook is packaged whole, so all of its files count against
/// the build's budget and go to provenance; with `hooks = false`, or without a hook to take, only
/// its skills do.
#[test]
fn a_local_plugin_whose_hooks_are_taken_counts_whole() {
    let fixture = Fixture::new();
    fixture.write("p/.claude-plugin/plugin.json", r#"{"name":"demo"}"#);
    fixture.write("p/hooks/tool", "x".repeat(4096));
    fixture.write("p/skills/a/SKILL.md", skill_md("a"));
    let taken = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"sh tool"}]}]}}"#;
    let not_taken =
        r#"{"hooks":{"SubagentStart":[{"hooks":[{"type":"command","command":"sh tool"}]}]}}"#;
    let plugin = "name = \"agent\"\n\n[plugins.demo]\npath = \"p\"\n";
    let skill_only = vec![fixture.path("p/skills/a/SKILL.md")];
    // The last field is the limit the collection stops at when the build's budget of 8 KiB, which
    // holds the whole plugin, has only 1 KiB left: room for the skill and not the 4 KiB file of
    // the hooks.
    let rows: [Row<'_>; 3] = [
        (
            "a hook taken",
            taken,
            plugin.to_owned(),
            [
                "p/.claude-plugin/plugin.json",
                "p/hooks/hooks.json",
                "p/hooks/tool",
                "p/skills/a/SKILL.md",
            ]
            .map(|path| fixture.path(path))
            .to_vec(),
            Some(Limit::Bytes(8192)),
        ),
        (
            "hooks = false",
            taken,
            format!("{plugin}hooks = false\n"),
            skill_only.clone(),
            None,
        ),
        (
            "no hook to take",
            not_taken,
            plugin.to_owned(),
            skill_only,
            None,
        ),
    ];
    for (name, hooks, definition, packaged, limit) in rows {
        fixture.write("p/hooks/hooks.json", hooks);
        fixture.define(&definition);

        let content = fixture.collect().expect(name);
        assert_eq!(content.packaged, packaged, "{name}");
        let mut budget = Budget::new(MAX_ENTRIES, 8192);
        budget
            .take_content(0, 8192 - 1024)
            .expect("the budget has room");
        let stopped = match fixture.collect_within(&mut budget) {
            Ok(_) => None,
            Err(BuildError::Limits { exceeded }) => Some(exceeded),
            Err(error) => panic!("{name}: {error:?}"),
        };
        assert_eq!(stopped, limit, "{name}");
    }
}

#[test]
fn local_plugins_are_read_within_the_builds_limits() {
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n\n[plugins.demo]\npath = \"p\"\n");
    fixture.write("p/.claude-plugin/plugin.json", r#"{"name":"demo"}"#);
    fixture.write("p/skills/a/SKILL.md", skill_md("a"));
    fixture.write("p/bin/tool", "x".repeat(4096));
    // No repository above the fixture lends its ignore rules to the plugin.
    let env = git_env(&fixture.root);

    // The taken skill fits each budget; the plugin's 7 entries and 4 KiB tool do not.
    let rows = [
        ("bytes", Budget::new(MAX_ENTRIES, 1024), Limit::Bytes(1024)),
        ("entries", Budget::new(6, MAX_BYTES), Limit::Entries(6)),
    ];
    for (name, mut budget, limit) in rows {
        let Err(error) = collect_local(&fixture.open(), &Repositories::new(&env), &mut budget)
        else {
            panic!("{name}: the plugin's files fit the build's limits")
        };

        let BuildError::Limits { exceeded } = error else {
            panic!("{name}: {error:?}")
        };
        assert_eq!(exceeded, limit, "{name}");
    }
}

#[test]
fn local_plugins_are_read_within_one_budget() {
    let fixture = Fixture::new();
    let big = |name: &str| format!("{}{}", skill_md(name), "x".repeat(500));
    fixture.write("one/.claude-plugin/plugin.json", r#"{"name":"one"}"#);
    fixture.write("one/skills/a/SKILL.md", big("a"));
    fixture.write("two/.claude-plugin/plugin.json", r#"{"name":"two"}"#);
    fixture.write("two/skills/b/SKILL.md", big("b"));

    fixture.define(
        "name = \"agent\"\n\n[plugins.one]\npath = \"one\"\n\n[plugins.two]\npath = \"two\"\n",
    );
    let both = read_local_plugins(
        &fixture.open(),
        &Repositories::new(&fixture.env()),
        &mut Budget::new(MAX_ENTRIES, 1_000),
    );
    assert!(
        matches!(
            both,
            Err(BuildError::Limits {
                exceeded: Limit::Bytes(1_000)
            })
        ),
        "{both:?}"
    );

    fixture.define("name = \"agent\"\n\n[plugins.one]\npath = \"one\"\n");
    let one = read_local_plugins(
        &fixture.open(),
        &Repositories::new(&fixture.env()),
        &mut Budget::new(MAX_ENTRIES, 1_000),
    )
    .expect("one plugin fits");
    assert_eq!(one.len(), 1);
}

#[test]
fn a_local_plugin_outside_a_confined_project_is_refused() {
    let fixture = Fixture::new();
    fixture.define("name = \"agent\"\n\n[plugins.x]\npath = \"../p\"\n");
    let beside = fixture.root.join("p/skills/a");
    fs::create_dir_all(&beside).expect("create directories");
    fs::write(beside.join("SKILL.md"), skill_md("a")).expect("write file");
    let project = fixture.open().confined_to(&Confinement {
        boundary: fixture.project(),
        unheld: Vec::new(),
    });
    let error = collect_local(
        &project,
        &Repositories::new(&EnvVars::default()),
        &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
    )
    .expect_err("outside the checkout");
    assert!(
        matches!(&error, BuildError::Source { entry, problem: SourceProblem::OutsideCheckout { .. }, .. } if entry == "[plugins.x]"),
        "{error:?}"
    );
}

/// The fixture's project confined to the fixture's root, with `unheld` as the entries that were
/// not written out, each by its path below the root.
fn confined(fixture: &Fixture, unheld: &[(&str, UnheldKind)]) -> Project {
    fixture.open().confined_to(&Confinement {
        boundary: fixture.root.clone(),
        unheld: unheld
            .iter()
            .map(|(path, kind)| Unheld {
                path: (*path).to_owned(),
                kind: *kind,
            })
            .collect(),
    })
}

#[test]
fn a_path_at_an_unheld_entry_is_refused() {
    struct Row {
        name: &'static str,
        definition: &'static str,
        unheld: (&'static str, UnheldKind),
    }
    let fixture = Fixture::new();
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    fixture.write("p/skills/a/SKILL.md", skill_md("a"));
    for row in [
        Row {
            name: "a skill directory that holds an unheld link",
            definition: "name = \"agent\"\n\n[skills.a]\npath = \"skills/a\"\n",
            unheld: ("project/skills/a/notes", UnheldKind::Link),
        },
        Row {
            name: "a skill path that is an unheld link",
            definition: "name = \"agent\"\n\n[skills.b]\npath = \"skills/b\"\n",
            unheld: ("project/skills/b", UnheldKind::Link),
        },
        Row {
            name: "a skill path below an unheld submodule",
            definition: "name = \"agent\"\n\n[skills.c]\npath = \"vendor/sub/c\"\n",
            unheld: ("project/vendor/sub", UnheldKind::Submodule),
        },
        Row {
            name: "a local plugin's directory that holds an unheld link",
            definition: "name = \"agent\"\n\n[plugins.p]\npath = \"p\"\n",
            unheld: ("project/p/CLAUDE.md", UnheldKind::Link),
        },
    ] {
        fixture.define(row.definition);
        let project = confined(&fixture, &[row.unheld]);

        let error = collect_local(
            &project,
            &Repositories::new(&fixture.env()),
            &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
        )
        .expect_err(row.name);

        let expected = Unheld {
            path: row.unheld.0.to_owned(),
            kind: row.unheld.1,
        }
        .error()
        .to_string();
        assert!(
            matches!(&error, BuildError::Source { problem: SourceProblem::Unheld(found), .. } if found.to_string() == expected),
            "{}: {error:?}",
            row.name
        );
    }

    fixture.define("name = \"agent\"\n\n[skills.a]\npath = \"skills/a\"\n");
    let elsewhere = confined(&fixture, &[("project/docs/CLAUDE.md", UnheldKind::Link)]);
    collect_local(
        &elsewhere,
        &Repositories::new(&fixture.env()),
        &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
    )
    .expect("an unheld entry the build does not read stops nothing");

    fs::create_dir_all(fixture.root.join("base")).expect("create directory");
    let inside = confined(&fixture, &[("base/CLAUDE.md", UnheldKind::Link)]);
    let base = resolve_local_dir(&inside, "../base", "[base]", Location::START)
        .expect("a base's directory is read through its own definition");
    assert_eq!(base, fixture.root.join("base"));

    let licenses = confined(
        &fixture,
        &[
            ("project/LICENSE", UnheldKind::Link),
            ("project/LICENSES/MIT.txt", UnheldKind::Lfs),
            ("project/README.md", UnheldKind::Link),
        ],
    );
    let content = collect_local(
        &licenses,
        &Repositories::new(&fixture.env()),
        &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
    )
    .expect("unheld license files are skipped");
    assert_eq!(
        content.warnings,
        [
            BuildWarning::LicenseFileSkipped {
                path: PathBuf::from("LICENSE"),
                reason: SkipReason::Unheld(UnheldKind::Link),
            },
            BuildWarning::LicenseFileSkipped {
                path: PathBuf::from("LICENSES/MIT.txt"),
                reason: SkipReason::Unheld(UnheldKind::Lfs),
            },
        ]
    );
}
