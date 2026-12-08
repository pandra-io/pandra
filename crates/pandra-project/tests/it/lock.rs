//! The lockfile's canonical bytes, normalized staleness, and lock planning, with the fixture the
//! parts share: builds of external content in `build`, and plugins in `plugin`.

use std::fs;

use pandra_fs::EnvVars;
use pandra_git::Repositories;
use pandra_package::{FileMode, Limits, Materialized, PackagePath, SkillName, Tree};
use pandra_project::{
    BuildError, BuildInputs, Built, ComponentRef, ComponentSelector, Definition, ExternalContent,
    LockChange, LockMode, LockPlan, Lockfile, Pin, Project, SelectError, Source, SourceInput,
    apply_lock, build, plan_lock, select_components, staleness,
};
use pandra_protocol::ReservedEnv;
use pandra_test_support::TempDir;

mod build;
mod plugin;

const REV_A: &str = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d";
const REV_B: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9011223344";
const DIGEST_A: &str = "sha256:9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";
const DIGEST_B: &str = "sha256:44d0aa3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";
const SHA256_HEX: &str = "9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";

fn definition(text: &str) -> Definition {
    Definition::parse(text, &ReservedEnv::pandra()).expect("a valid definition")
}

fn lockfile(text: &str) -> Lockfile {
    Lockfile::parse(text).expect("a valid lockfile")
}

fn skill(key: &str) -> ComponentRef {
    ComponentRef::Skill { name: name(key) }
}

fn name(text: &str) -> SkillName {
    SkillName::try_from(text.to_owned()).expect("skill name")
}

fn resolved(plan: &LockPlan) -> Vec<ComponentRef> {
    plan.resolve.iter().map(|to| to.component.clone()).collect()
}

/// The lockfile.md example's model, written the way the canonical writer writes it.
const CANONICAL: &str = r#"version = 1

[[skill]]
name = "brainstorming"
git = "https://github.com/obra/superpowers"
path = "skills/brainstorming"
branch = "main"
revision = "a1b2c3d4e5f60718293a4b5c6d7e8f9011223344"
digest = "sha256:44d0aa3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"

[[skill]]
name = "test-driven-development"
git = "https://github.com/obra/superpowers"
path = "skills/test-driven-development"
tag = "v4.0.0"
revision = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d"
digest = "sha256:9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"

[[instructions]]
index = 1
git = "https://github.com/acme/shared-prompts"
path = "review-base.md"
tag = "v2.0.0"
revision = "a1b2c3d4e5f60718293a4b5c6d7e8f9011223344"
digest = "sha256:44d0aa3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"

[prompt]
url = "https://example.com/prompts/start.md?ref=1"
sha256 = "9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"
digest = "sha256:9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"
"#;

#[test]
fn lockfile_bytes_are_canonical() {
    let scrambled = format!(
        "version = 1\n[prompt]\ndigest = \"{DIGEST_A}\"\nsha256 = \"{SHA256_HEX}\"\nurl = \"https://example.com/prompts/start.md?ref=1\"\n\n\n\
         [[skill]]\ndigest = \"{DIGEST_A}\"\nrevision = \"{REV_A}\"\ntag = \"v4.0.0\"\npath = \"skills/test-driven-development\"\ngit = \"https://github.com/obra/superpowers\"\nname = \"test-driven-development\"\n\
         [[instructions]]\nindex = 1\ngit = \"https://github.com/acme/shared-prompts\"\npath = \"review-base.md\"\ntag = \"v2.0.0\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n\
         [[skill]]\nname = \"brainstorming\"\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/brainstorming\"\nbranch = \"main\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n\
"
    );

    assert_eq!(lockfile(&scrambled).to_text(), CANONICAL);
    assert_eq!(lockfile(CANONICAL).to_text(), CANONICAL);

    let escaped = format!(
        "version = 1\n\n[prompt]\nurl = \"https://example.com/a.tar\"\npath = \"q\\\"d\\\\e\\tf\\u007F\"\ndigest = \"{DIGEST_A}\"\n"
    );
    let parsed = lockfile(&escaped);
    let prompt = parsed.prompt.as_ref().expect("prompt");
    let Source::Https { path, .. } = &prompt.source else {
        panic!("an HTTPS source");
    };
    assert_eq!(
        path.as_deref(),
        Some("q\"d\\e\tf\u{7f}"),
        "escapes read back"
    );
    assert_eq!(parsed.to_text(), escaped, "escapes written");
}

#[test]
fn respelled_sources_are_not_stale() {
    let definition = definition(
        "name = \"a\"\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers.git\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
    );
    let lockfile = lockfile(&format!(
        "version = 1\n[[skill]]\nname = \"tdd\"\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n"
    ));

    assert!(!staleness(&definition, Some(&lockfile)).is_stale());
    let plan = plan_lock(&definition, Some(&lockfile), &LockMode::Sync).expect("planned");
    assert_eq!(plan.respelled, [skill("tdd")]);
    assert_eq!(plan.keep, [skill("tdd")]);
    assert_eq!(plan.resolve, []);
}

#[test]
fn skills_match_by_name() {
    let entry = |name: &str, repo: &str, tag: &str| {
        format!(
            "[[skill]]\nname = \"{name}\"\ngit = \"https://github.com/{repo}\"\npath = \"skills/{name}\"\ntag = \"{tag}\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n"
        )
    };
    let table = |key: &str, repo: &str, tag: &str| {
        format!(
            "[skills.{key}]\ngit = \"https://github.com/{repo}\"\npath = \"skills/{key}\"\ntag = \"{tag}\"\n"
        )
    };
    let locked = lockfile(&format!(
        "version = 1\n{}{}",
        entry("review", "o/a", "v1"),
        entry("tdd", "o/a", "v1")
    ));
    let changes = |tables: &str| {
        staleness(
            &definition(&format!("name = \"a\"\n{tables}")),
            Some(&locked),
        )
        .changes
    };

    assert_eq!(
        changes(&format!(
            "{}{}",
            table("review", "o/a", "v1"),
            table("tdd", "o/a", "v1")
        )),
        Vec::<pandra_project::LockChange>::new()
    );
    assert_eq!(
        changes(&format!(
            "{}{}",
            table("review", "o/a", "v2"),
            table("tdd", "o/a", "v1")
        )),
        [review_changed("tag", Some("v2"), Some("v1"))]
    );
    assert_eq!(
        changes(&format!(
            "{}{}",
            table("review", "o/b", "v1"),
            table("tdd", "o/a", "v1")
        )),
        [review_changed(
            "git",
            Some("https://github.com/o/b"),
            Some("https://github.com/o/a")
        )],
        "the same name from another repository is the same entry, changed"
    );
    assert_eq!(
        changes(&format!(
            "[skills.review]\ngit = \"https://github.com/o/a\"\npath = \"skills/other\"\ntag = \"v1\"\n{}",
            table("tdd", "o/a", "v1")
        )),
        [review_changed(
            "path",
            Some("skills/other"),
            Some("skills/review")
        )],
        "the same name at another path is the same entry, changed"
    );
    assert_eq!(
        changes(&format!(
            "[skills.review]\nurl = \"https://example.com/review.tar.gz\"\n{}",
            table("tdd", "o/a", "v1")
        )),
        [review_changed(
            "url",
            Some("https://example.com/review.tar.gz"),
            None
        )],
        "the same name as a download is the same entry, changed"
    );
    // A renamed key is a new skill and an entry nobody uses.
    let renamed = format!(
        "[skills.reviewer]\ngit = \"https://github.com/o/a\"\npath = \"skills/review\"\ntag = \"v1\"\n{}",
        table("tdd", "o/a", "v1")
    );
    assert_eq!(
        changes(&renamed),
        [
            LockChange::Missing {
                component: skill("reviewer")
            },
            LockChange::Unused {
                component: skill("review")
            },
        ]
    );
    // A sync drops the unused entry and keeps the other's pin without resolving it.
    let only_tdd = definition(&format!("name = \"a\"\n{}", table("tdd", "o/a", "v1")));
    let plan = plan_lock(&only_tdd, Some(&locked), &LockMode::Sync).expect("planned");
    assert_eq!(plan.dropped, [skill("review")]);
    assert_eq!(plan.keep, [skill("tdd")]);
    assert_eq!(plan.resolve, Vec::<pandra_project::ToResolve>::new());
    let written = apply_lock(&only_tdd, Some(&locked), &plan, &[]);
    assert_eq!(written.skills.len(), 1);
    assert_eq!(written.skills[0].name, name("tdd"));
    assert_eq!(written.skills[0].revision.as_deref(), Some(REV_A));
}

#[test]
fn a_moved_skill_is_resolved_again() {
    let locked = lockfile(&format!(
        "version = 1\n[[skill]]\nname = \"review\"\ngit = \"https://github.com/o/a\"\npath = \"skills/review\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n"
    ));
    let moved = definition(
        "name = \"a\"\n[skills.review]\ngit = \"https://github.com/o/b\"\npath = \"skills/review\"\ntag = \"v1\"\n",
    );

    let plan = plan_lock(&moved, Some(&locked), &LockMode::Sync).expect("planned");

    let resolved: Vec<_> = plan.resolve.iter().map(|to| to.component.clone()).collect();
    assert_eq!(
        resolved,
        [skill("review")],
        "not the other repository's pin"
    );
    assert_eq!(plan.keep, Vec::<pandra_project::ComponentRef>::new());
}

/// A definition with a changed tag (`a`), a new source (`b`), an unchanged branch (`c`), HTTPS
/// instructions with `sha256`, and an HTTPS prompt without it.
const CHANGED: &str = r#"name = "a"

[skills.a]
git = "https://github.com/o/a"
tag = "v2"

[skills.b]
git = "https://github.com/o/b"

[skills.c]
git = "https://github.com/o/c"
branch = "main"

[[instructions]]
url = "https://example.com/base.md"
sha256 = "9b1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0"

[prompt]
url = "https://example.com/prompt.md"
"#;

fn changed_lockfile() -> Lockfile {
    lockfile(&format!(
        "version = 1\n\
         [[skill]]\nname = \"a\"\ngit = \"https://github.com/o/a\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n\
         [[skill]]\nname = \"c\"\ngit = \"https://github.com/o/c\"\nbranch = \"main\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n\
         [[instructions]]\nindex = 0\nurl = \"https://example.com/base.md\"\nsha256 = \"{SHA256_HEX}\"\ndigest = \"{DIGEST_A}\"\n\
         [prompt]\nurl = \"https://example.com/prompt.md\"\ndigest = \"{DIGEST_B}\"\n"
    ))
}

#[test]
fn changed_refs_and_new_sources_resolve() {
    let definition = definition(CHANGED);
    let lockfile = changed_lockfile();
    let [a, b, c] = ["a", "b", "c"].map(skill);
    let instructions = ComponentRef::Instructions { index: 0 };

    let sync = plan_lock(&definition, Some(&lockfile), &LockMode::Sync).expect("sync");
    assert_eq!(resolved(&sync), [a.clone(), b.clone()]);
    assert_eq!(
        sync.resolve[0].previous,
        Some(Pin {
            revision: Some(REV_A.parse().expect("commit")),
            digest: DIGEST_A.parse().expect("digest"),
            registry: None,
        }),
        "a changed source keeps its previous pin"
    );
    assert_eq!(sync.resolve[1].previous, None);
    assert_eq!(
        sync.keep,
        [c.clone(), instructions.clone(), ComponentRef::Prompt]
    );

    let upgrade = plan_lock(&definition, Some(&lockfile), &LockMode::Upgrade(None)).expect("all");
    assert_eq!(
        resolved(&upgrade),
        [a.clone(), b.clone(), c.clone(), ComponentRef::Prompt]
    );
    assert_eq!(upgrade.keep, [instructions]);

    let pin = || Pin {
        revision: Some(REV_B.parse().expect("commit")),
        digest: DIGEST_B.parse().expect("digest"),
        registry: None,
    };
    let fresh = apply_lock(
        &definition,
        Some(&lockfile),
        &sync,
        &[(a, pin()), (b, pin())],
    );
    let one = plan_lock(
        &definition,
        Some(&fresh),
        &LockMode::Upgrade(Some(ComponentSelector::Skill("c".to_owned()))),
    )
    .expect("one");
    assert_eq!(resolved(&one), [c]);
}

#[test]
fn select_by_key_or_source() {
    let definition = definition(
        "name = \"a\"\n\
         [skills.review]\npath = \"skills/review\"\n\
         [skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\n\
         [[instructions]]\npath = \"x.md\"\n\
         [[instructions]]\npath = \"x.md\"\n",
    );
    let select = |selector: ComponentSelector| select_components(&definition, &selector);
    let not_found = SelectError::NotFound {
        selector: "nope".to_owned(),
        available: vec![
            "review: skills/review".to_owned(),
            "tdd: --git https://github.com/obra/superpowers --path skills/tdd --tag v1".to_owned(),
            "instructions #1: x.md".to_owned(),
            "instructions #2: x.md".to_owned(),
        ],
    };

    assert_eq!(
        select(ComponentSelector::Skill("review".to_owned())),
        Ok(vec![skill("review")])
    );
    assert_eq!(
        select(ComponentSelector::Skill("skills/review".to_owned())),
        Ok(vec![skill("review")]),
        "a local skill by its path"
    );
    assert_eq!(
        select(ComponentSelector::Skill("tdd".to_owned())),
        Ok(vec![skill("tdd")])
    );
    assert_eq!(
        select(ComponentSelector::Skill(
            "https://github.com/obra/superpowers/tree/v1/skills/tdd".to_owned()
        )),
        Ok(vec![skill("tdd")]),
        "by the source it was added from"
    );
    assert!(
        matches!(
            select(ComponentSelector::Skill(
                "https://github.com/obra/superpowers/tree/v1/x/skills/tdd".to_owned()
            )),
            Err(SelectError::NotFound { .. })
        ),
        "a URL whose ref is not the declared one names another component"
    );
    assert_eq!(
        select(ComponentSelector::Skill("nope".to_owned())),
        Err(not_found.clone())
    );
    assert_eq!(
        select(ComponentSelector::Instructions("nope".to_owned())),
        Err(SelectError::NotFound {
            selector: "nope".to_owned(),
            available: vec![
                "instructions #1: x.md".to_owned(),
                "instructions #2: x.md".to_owned()
            ],
        }),
        "--instructions lists only instructions"
    );
    assert_eq!(
        select(ComponentSelector::Prompt),
        Err(SelectError::NoPrompt)
    );
    assert_eq!(
        select(ComponentSelector::Instructions("x.md".to_owned())),
        Err(SelectError::Ambiguous {
            selector: "x.md".to_owned(),
            candidates: vec![
                "instructions #1: x.md".to_owned(),
                "instructions #2: x.md".to_owned()
            ],
        })
    );
    assert_eq!(
        plan_lock(
            &definition,
            None,
            &LockMode::Upgrade(Some(ComponentSelector::Skill("nope".to_owned())))
        )
        .map(|_| ()),
        Err(not_found)
    );
}

#[test]
fn removing_instructions_renumbers_entries() {
    let definition = definition(
        "name = \"a\"\n[[instructions]]\ngit = \"https://github.com/acme/b\"\npath = \"b.md\"\n",
    );
    let lockfile = lockfile(&format!(
        "version = 1\n\
         [[instructions]]\nindex = 0\ngit = \"https://github.com/acme/a\"\npath = \"a.md\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n\
         [[instructions]]\nindex = 1\ngit = \"https://github.com/acme/b\"\npath = \"b.md\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n"
    ));

    let plan = plan_lock(&definition, Some(&lockfile), &LockMode::Sync).expect("planned");
    assert!(plan.resolve.is_empty(), "{plan:?}");

    assert_eq!(
        apply_lock(&definition, Some(&lockfile), &plan, &[]).to_text(),
        format!(
            "version = 1\n\n[[instructions]]\nindex = 0\ngit = \"https://github.com/acme/b\"\npath = \"b.md\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n"
        )
    );
}

#[test]
fn renumbered_instructions_keep_the_pin_of_their_ref() {
    // `v1` at index 0 was removed; `v2`, now at index 0, keeps its own pin.
    let definition = definition(
        "name = \"a\"\n[[instructions]]\ngit = \"https://github.com/acme/a\"\npath = \"a.md\"\ntag = \"v2\"\n",
    );
    let lockfile = lockfile(&format!(
        "version = 1\n\
         [[instructions]]\nindex = 0\ngit = \"https://github.com/acme/a\"\npath = \"a.md\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{DIGEST_A}\"\n\
         [[instructions]]\nindex = 1\ngit = \"https://github.com/acme/a\"\npath = \"a.md\"\ntag = \"v2\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n"
    ));

    let plan = plan_lock(&definition, Some(&lockfile), &LockMode::Sync).expect("planned");
    assert!(plan.resolve.is_empty(), "{plan:?}");
    assert_eq!(
        apply_lock(&definition, Some(&lockfile), &plan, &[]).to_text(),
        format!(
            "version = 1\n\n[[instructions]]\nindex = 0\ngit = \"https://github.com/acme/a\"\npath = \"a.md\"\ntag = \"v2\"\nrevision = \"{REV_B}\"\ndigest = \"{DIGEST_B}\"\n"
        )
    );
}

#[test]
fn empty_lockfile_stays_as_version_only() {
    let definition = definition("name = \"a\"\n");
    let lockfile = changed_lockfile();
    let plan = plan_lock(&definition, Some(&lockfile), &LockMode::Sync).expect("planned");
    assert_eq!(
        apply_lock(&definition, Some(&lockfile), &plan, &[]).to_text(),
        "version = 1\n"
    );
}

#[test]
fn records_nothing_for_a_bundled_server() {
    let text = "name = \"a\"\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"index.js\"\n";
    let definition = definition(text);
    let plan = plan_lock(&definition, None, &LockMode::Sync).expect("planned");
    assert_eq!(resolved(&plan), []);
    let written = apply_lock(&definition, None, &plan, &[]).to_text();
    assert_eq!(written, "version = 1\n");
    let fixture = Fixture::new(text, &written, &[("servers/notes/index.js", "x\n")]);
    fixture
        .build(&ExternalContent::none())
        .expect("the next build is not stale");
}

/// A project directory with `pandra.toml`, `pandra.lock`, and files, and `HOME` out of reach of
/// the host's Git configuration.
struct Fixture {
    dir: TempDir,
    home: TempDir,
}

impl Fixture {
    fn new(definition: &str, lockfile: &str, files: &[(&str, &str)]) -> Self {
        let dir = TempDir::new();
        fs::write(dir.path().join("pandra.toml"), definition).expect("write pandra.toml");
        fs::write(dir.path().join("pandra.lock"), lockfile).expect("write pandra.lock");
        for (path, contents) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("directories");
            fs::write(path, contents).expect("write file");
        }
        Self {
            dir,
            home: TempDir::new(),
        }
    }

    fn build(&self, external: &ExternalContent) -> Result<Built, BuildError> {
        let project = Project::open(self.dir.path(), &ReservedEnv::pandra()).expect("opens");
        let env = EnvVars::from_vars([("HOME".into(), self.home.path().into())]);
        build(
            &project,
            &BuildInputs {
                repositories: &Repositories::new(&env),
                external,
                limits: Limits::default(),
                source: SourceInput::Discover,
            },
        )
    }
}

fn skill_dir(skill_name: &str) -> Materialized {
    let mut tree = Tree::new();
    let skill_md = format!("---\nname: {skill_name}\ndescription: A skill.\n---\nBody.\n");
    tree.insert_file(
        PackagePath::try_new("SKILL.md").expect("path"),
        skill_md.into_bytes(),
        FileMode::Regular,
    )
    .expect("insert");
    Materialized::Dir(tree)
}

fn file(text: &str) -> Materialized {
    Materialized::File(text.as_bytes().to_vec())
}

fn instructions(built: &Built) -> String {
    let file = built
        .package
        .tree()
        .file("instructions.md")
        .expect("instructions");
    String::from_utf8(file.contents().to_vec()).expect("UTF-8")
}

/// The change of the skill `review` in `field`, from `locked` to `declared`.
fn review_changed(field: &'static str, declared: Option<&str>, locked: Option<&str>) -> LockChange {
    LockChange::Changed {
        component: skill("review"),
        field,
        declared: declared.map(str::to_owned),
        locked: locked.map(str::to_owned),
    }
}
