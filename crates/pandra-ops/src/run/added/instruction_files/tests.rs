use std::os::unix::fs::symlink;

use pandra_protocol::HarnessKind;
use pandra_test_support::{GitFixture, TempDir, git_env};

use super::*;
use crate::harness::adapter_for;

/// The repository files `kind` reads.
fn repo_files(kind: HarnessKind) -> FileSet {
    let adapter = adapter_for(kind).expect("an adapter");
    adapter
        .instruction_files(&EnvVars::default(), Path::new("/nonexistent"))
        .repo
}

/// Writes `text` at `dir/name`, creating its parents.
fn write(dir: &Path, name: &str, text: impl AsRef<[u8]>) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the parents");
    fs::write(path, text).expect("write the file");
}

/// A repository `R` in a temporary directory, its canonical path, and the variables that stop
/// `git` at the temporary directory.
fn repository() -> (TempDir, PathBuf, EnvVars) {
    let temp = TempDir::new();
    let canonical = fs::canonicalize(temp.path()).expect("canonical");
    let root = canonical.join("R");
    GitFixture::init(&root);
    let env = git_env(&canonical);
    (temp, root, env)
}

/// Finds and reads `files` in the project of `workspace`.
fn read_project(workspace: &Path, env: &EnvVars, files: &FileSet) -> Read {
    read_project_within(workspace, env, files, WALK_BOUNDS)
}

/// As [`read_project`], within `bounds`, so that a test of a bound needs only a few files.
fn read_project_within(
    workspace: &Path,
    env: &EnvVars,
    files: &FileSet,
    bounds: WalkBounds,
) -> Read {
    let project = Project::of_workspace(workspace, env).expect("a project");
    read(find_within(
        &project.dirs,
        files,
        Some(project.root()),
        bounds,
    ))
    .expect("read")
}

/// The bounds users get, but `link_steps` path components to follow links.
fn link_steps(link_steps: usize) -> WalkBounds {
    WalkBounds {
        link_steps,
        ..WALK_BOUNDS
    }
}

/// Reads `files` in `dir` without a root, as the home is read.
fn read_home(dir: &Path, files: &FileSet) -> Read {
    read(find(&[dir.to_path_buf()], files, None)).expect("read")
}

fn parts(read: &Read) -> Vec<String> {
    read.text
        .as_ref()
        .map_or_else(Vec::new, |text| text.parts.clone())
}

fn left_out(path: PathBuf, reason: LeftOutReason) -> LeftOut {
    LeftOut { path, reason }
}

/// A mebibyte.
const MIB: usize = 1 << 20;

/// `bytes` bytes that start with `HEAD` and end with `TAIL`.
fn sized(bytes: usize) -> Vec<u8> {
    let mut text = b"HEAD".to_vec();
    text.resize(bytes - 4, b'x');
    text.extend_from_slice(b"TAIL");
    text
}

#[test]
fn each_reads_every_file_in_the_harness_s_order() {
    let (_temp, root, env) = repository();
    for (name, word) in [
        ("AGENTS.md", "agents"),
        (".claude/AGENTS.md", "claude-agents"),
        (".claude/rules/b.md", "rule-b"),
        (".claude/rules/a/c.md", "rule-a-c"),
        (".claude/rules/a.md", "rule-a"),
        ("CLAUDE.local.md", "local"),
        (".claude/CLAUDE.md", "claude-claude"),
        ("CLAUDE.md", "claude"),
    ] {
        write(&root, name, word);
    }
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(
        parts(&read),
        [
            "claude",
            "claude-claude",
            "local",
            "rule-a",
            "rule-a-c",
            "rule-b",
            "agents",
            "claude-agents"
        ]
    );
    assert_eq!(read.left_out, []);
}

#[test]
fn first_reads_the_first_name_that_exists() {
    let (_temp, root, env) = repository();
    let codex = repo_files(HarnessKind::Codex);
    write(&root, "AGENTS.md", "agents");
    write(&root, "AGENTS.override.md", "override");
    assert_eq!(parts(&read_project(&root, &env, &codex)), ["override"]);
    fs::remove_file(root.join("AGENTS.override.md")).expect("remove the override");
    assert_eq!(parts(&read_project(&root, &env, &codex)), ["agents"]);
}

#[test]
fn the_project_runs_from_the_root_to_the_workspace() {
    let temp = TempDir::new();
    let top = fs::canonicalize(temp.path()).expect("canonical");
    let env = git_env(&top);
    let root = top.join("R");
    let repository = GitFixture::init(&root);
    let codex = repo_files(HarnessKind::Codex);
    repository.write("AGENTS.md", b"root");
    repository.write("a/AGENTS.md", b"a");
    repository.write("a/b/AGENTS.md", b"b");
    repository.commit_all("first");
    let workspace = root.join("a");
    let project = Project::of_workspace(&workspace, &env).expect("a project");
    assert_eq!(project.dirs, [root.clone(), workspace.clone()]);
    assert_eq!(project.root(), root);
    assert_eq!(
        parts(&read_project(&workspace, &env, &codex)),
        ["root", "a"]
    );

    fs::remove_dir_all(root.join(".git")).expect("remove .git");
    let project = Project::of_workspace(&workspace, &env).expect("a project");
    assert_eq!(project.dirs, [workspace]);
}

/// A directory the work tree above does not track, such as a download under a home kept in Git,
/// is its own root: a link from it to a file of the home is left out.
#[test]
fn an_untracked_directory_is_its_own_root() {
    let temp = TempDir::new();
    let top = fs::canonicalize(temp.path()).expect("canonical");
    let env = git_env(&top);
    let home = top.join("home");
    let dotfiles = GitFixture::init(&home);
    dotfiles.write(".bashrc", b"alias x=y");
    dotfiles.commit_all("dotfiles");
    write(&home, ".aws/credentials", "secret");
    let workspace = home.join("Downloads/proj");
    write(&workspace, "CLAUDE.md", "proj");
    symlink("../../.aws/credentials", workspace.join("AGENTS.md")).expect("link AGENTS.md");

    let project = Project::of_workspace(&workspace, &env).expect("a project");
    assert_eq!(project.dirs, std::slice::from_ref(&workspace));
    let read = read_project(&workspace, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(parts(&read), ["proj"]);
    assert_eq!(
        read.left_out,
        [left_out(
            workspace.join("AGENTS.md"),
            LeftOutReason::OutsideRoot
        )]
    );
}

#[test]
fn a_link_inside_the_root_is_read_and_one_outside_is_left_out() {
    let (_temp, root, _env) = repository();
    let claude = repo_files(HarnessKind::ClaudeCode);
    let out = root.parent().expect("a parent").join("OUT");
    write(&out, "secret.md", "secret");
    write(&out, "rule.md", "outside-rule");
    write(&root, "docs/x.md", "inside");
    symlink(root.join("docs/x.md"), root.join("CLAUDE.md")).expect("link CLAUDE.md");
    symlink(out.join("secret.md"), root.join("AGENTS.md")).expect("link AGENTS.md");
    fs::create_dir_all(root.join(".claude")).expect("create .claude");
    symlink(&out, root.join(".claude/rules")).expect("link the rules");

    let outside = [
        left_out(root.join(".claude/rules"), LeftOutReason::OutsideRoot),
        left_out(root.join("AGENTS.md"), LeftOutReason::OutsideRoot),
    ];
    let found = find(std::slice::from_ref(&root), &claude, Some(&root));
    let read = read(found).expect("read");
    assert_eq!(parts(&read), ["inside"]);
    assert_eq!(read.left_out, outside);

    // The home follows links anywhere.
    let read = read_home(&root, &claude);
    assert_eq!(parts(&read), ["inside", "outside-rule", "secret"]);
    assert_eq!(read.left_out, []);
}

#[test]
fn a_file_found_twice_is_read_once() {
    let (_temp, root, _env) = repository();
    write(&root, "CLAUDE.md", "claude");
    symlink("CLAUDE.md", root.join("AGENTS.md")).expect("link AGENTS.md");
    let found = find(
        std::slice::from_ref(&root),
        &repo_files(HarnessKind::ClaudeCode),
        Some(&root),
    );
    assert_eq!(found.paths(), [root.join("CLAUDE.md")]);
    let read = read(found).expect("read");
    assert_eq!(parts(&read), ["claude"]);
    assert_eq!(read.text.expect("text").paths, [root.join("CLAUDE.md")]);
}

#[test]
fn the_file_bound_is_1_mib() {
    let (temp, root, env) = repository();
    write(&root, "CLAUDE.md", sized(1_048_576));
    write(&root, "AGENTS.md", sized(1_048_577));
    // Only the bytes the bound needs are read.
    fs::create_dir(root.join(".claude")).expect("create .claude");
    fs::File::create(root.join(".claude/CLAUDE.md"))
        .and_then(|file| file.set_len(1 << 40))
        .expect("make a sparse file of 1 TiB");
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    let parts = parts(&read);
    assert_eq!(parts.len(), 1);
    assert!(parts[0].starts_with("HEAD") && parts[0].ends_with("TAIL"));
    assert_eq!(
        read.left_out,
        [
            left_out(root.join(".claude/CLAUDE.md"), LeftOutReason::TooLarge),
            left_out(root.join("AGENTS.md"), LeftOutReason::TooLarge),
        ]
    );

    // The home has neither bound.
    let home = temp.path().join("home");
    write(&home, "CLAUDE.md", sized(5 * MIB));
    let read = read_home(&home, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(read.text.expect("text").parts[0].len(), 5 * MIB);
}

#[test]
fn the_total_bound_leaves_out_the_file_that_passes_and_every_later_one() {
    let (_temp, root, env) = repository();
    let claude = repo_files(HarnessKind::ClaudeCode);
    write(&root, "CLAUDE.md", sized(MIB));
    write(&root, ".claude/CLAUDE.md", sized(MIB));
    write(&root, "CLAUDE.local.md", sized(MIB));
    write(&root, ".claude/rules/a.md", sized(MIB - 100));
    write(&root, "AGENTS.md", sized(200));
    write(&root, ".claude/AGENTS.md", sized(50));
    let read = read_project(&root, &env, &claude);
    assert_eq!(
        read.text.expect("text").paths,
        [
            root.join("CLAUDE.md"),
            root.join(".claude/CLAUDE.md"),
            root.join("CLAUDE.local.md"),
            root.join(".claude/rules/a.md"),
        ]
    );
    assert_eq!(
        read.left_out,
        [
            left_out(root.join("AGENTS.md"), LeftOutReason::TotalPassed),
            left_out(root.join(".claude/AGENTS.md"), LeftOutReason::TotalPassed),
        ]
    );

    // The total runs over every directory of the project.
    let (_temp, root, env) = repository();
    write(&root, "CLAUDE.md", sized(MIB));
    write(&root, ".claude/CLAUDE.md", sized(MIB));
    write(&root, "CLAUDE.local.md", sized(MIB));
    write(&root, "a/CLAUDE.md", sized(MIB));
    write(&root, "a/AGENTS.md", "x");
    GitFixture::open(&root).commit_all("track a");
    let read = read_project(&root.join("a"), &env, &claude);
    assert_eq!(
        read.text.expect("text").paths.last(),
        Some(&root.join("a/CLAUDE.md"))
    );
    assert_eq!(
        read.left_out,
        [left_out(
            root.join("a/AGENTS.md"),
            LeftOutReason::TotalPassed
        )]
    );
}

/// The paths of the files a run keeps take at most 256 KiB together as JSON strings, where a
/// control byte takes six. The rules here fill exactly 256 KiB, the last one, `zzz...`, sized to
/// fit; a byte more in its name leaves it out. Either way the later `AGENTS.md`, and the
/// `.claude/AGENTS.md` too large to read, are left out for the paths. Each path stays far below
/// the 1,024 bytes macOS allows.
#[test]
fn the_paths_bound_keeps_256_kib_and_leaves_out_the_file_that_passes_and_every_later_one() {
    for (case, extra, last_kept, left_count) in
        [("exact", 0, true, 2), ("one byte past", 1, false, 3)]
    {
        let (_temp, root, env) = repository();
        // A path's JSON: its quotes and the root as JSON, `/.claude/rules/`, then its name.
        let root_json =
            serde_json::to_string(root.to_str().expect("a UTF-8 root")).expect("a string encodes");
        let fixed = root_json.len() + "/.claude/rules/".len();
        let control = |count: usize| "\u{1}".repeat(count);
        // `NNN`, 100 control bytes, `.md`.
        let rule = fixed + 3 + 600 + 3;
        let rules = (262_144 - 880) / rule;
        for index in 0..rules {
            let name = format!("{index:03}{}.md", control(100));
            write(&root, &format!(".claude/rules/{name}"), "r");
        }
        // `zzz`, control bytes and `x`s, `.md`: the rest of 256 KiB, and `extra` more.
        let rest = 262_144 - rules * rule - fixed - 6 + extra;
        let (controls, xs) = (rest / 6, rest % 6);
        assert!(
            controls + xs + 6 <= 255,
            "{case}: a name of {rest} bytes of JSON"
        );
        let last = format!("zzz{}{}.md", control(controls), "x".repeat(xs));
        write(&root, &format!(".claude/rules/{last}"), "z");
        write(&root, "AGENTS.md", "a");
        write(&root, ".claude/AGENTS.md", sized(MIB + 1));
        let claude = repo_files(HarnessKind::ClaudeCode);

        let read = read_project(&root, &env, &claude);

        let kept = read.text.expect("text").paths;
        let last = root.join(".claude/rules").join(last);
        assert_eq!(kept.contains(&last), last_kept, "{case}");
        assert_eq!(read.left_out.len(), left_count, "{case}");
        assert_eq!(
            read.left_out[left_count - 2..],
            [
                left_out(root.join("AGENTS.md"), LeftOutReason::PathsPassed),
                left_out(root.join(".claude/AGENTS.md"), LeftOutReason::PathsPassed),
            ],
            "{case}"
        );
        assert!(
            read.left_out
                .iter()
                .all(|out| out.reason == LeftOutReason::PathsPassed),
            "{case}: {:?}",
            read.left_out
        );
    }
}

/// The command, since rustix offers no FIFO call on macOS.
fn mkfifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
}

#[test]
fn a_fifo_is_passed_over() {
    let (_temp, root, env) = repository();
    mkfifo(&root.join("AGENTS.md"));
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(read.text, None);
    assert_eq!(read.left_out, []);
}

/// Of several names, one that is not a regular file is passed over for the next, as Codex does.
#[test]
fn a_fifo_among_several_names_gives_way_to_the_next() {
    let (_temp, root, env) = repository();
    mkfifo(&root.join("AGENTS.override.md"));
    write(&root, "AGENTS.md", "next");
    let read = read_project(&root, &env, &repo_files(HarnessKind::Codex));
    assert_eq!(parts(&read), ["next"]);
}

#[test]
fn a_paths_rule_is_left_out_without_a_warning() {
    let (_temp, root, env) = repository();
    write(
        &root,
        ".claude/rules/web.md",
        "---\npaths: [\"web/**\"]\n---\nweb\n",
    );
    write(&root, "docs/api.md", "---\npaths:\n  - api/**\n---\napi\n");
    symlink(root.join("docs/api.md"), root.join(".claude/rules/api.md")).expect("link api.md");
    write(&root, ".claude/rules/x.md", "---\ndescription: x\n---\nx\n");
    write(&root, "CLAUDE.md", "---\npaths: [a]\n---\nclaude\n");
    // Found first as a file, so read as one.
    symlink("../../CLAUDE.md", root.join(".claude/rules/c.md")).expect("link c.md");
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(
        parts(&read),
        [
            "---\npaths: [a]\n---\nclaude",
            "---\ndescription: x\n---\nx"
        ]
    );
    assert_eq!(
        read.left_out,
        [
            left_out(root.join(".claude/rules/api.md"), LeftOutReason::PathsRule),
            left_out(root.join(".claude/rules/web.md"), LeftOutReason::PathsRule),
        ]
    );
}

#[test]
fn a_rule_folder_gives_only_its_own_always_on_rules() {
    let (_temp, root, env) = repository();
    let always = |text: &str| format!("---\ntrigger: always_on\n---\n{text}\n");
    write(&root, ".agents/rules/b.md", always("b"));
    write(&root, ".agents/rules/a.md", always("a"));
    write(
        &root,
        ".agents/rules/d.md",
        "---\ntrigger: model_decision\n---\nd\n",
    );
    write(&root, ".agents/rules/plain.md", "plain\n");
    write(&root, ".agents/rules/nested/c.md", always("c"));
    write(&root, "_agent/rules/e.md", always("e"));
    let read = read_project(&root, &env, &repo_files(HarnessKind::Antigravity));
    assert_eq!(
        parts(&read),
        [
            "---\ntrigger: always_on\n---\na",
            "---\ntrigger: always_on\n---\nb",
            "---\ntrigger: always_on\n---\ne",
        ]
    );
    assert_eq!(
        read.left_out,
        [
            left_out(root.join(".agents/rules/d.md"), LeftOutReason::NotTriggered),
            left_out(
                root.join(".agents/rules/plain.md"),
                LeftOutReason::NotTriggered
            ),
        ]
    );
}

#[test]
fn the_rules_walk_has_bounds() {
    let claude = repo_files(HarnessKind::ClaudeCode);

    // A link to itself is walked once.
    let (_temp, root, env) = repository();
    let rules = root.join(".claude/rules");
    write(&rules, "a.md", "a");
    symlink(".", rules.join("self")).expect("link the rules to themselves");
    let read = read_project(&root, &env, &claude);
    assert_eq!(parts(&read), ["a"]);
    assert_eq!(read.left_out, []);

    // A rule that links to itself is passed over.
    let (_temp, root, env) = repository();
    let rules = root.join(".claude/rules");
    write(&rules, "a.md", "a");
    symlink("loop.md", rules.join("loop.md")).expect("link a rule to itself");
    let read = read_project(&root, &env, &claude);
    assert_eq!(parts(&read), ["a"]);
    assert_eq!(read.left_out, []);

    // A link to itself, and depth.
    let (_temp, root, env) = repository();
    let rules = root.join(".claude/rules");
    write(&rules, "1/2/3/4/5/6/a.md", "deep");
    write(&rules, "1/2/3/4/5/6/7/b.md", "too-deep");
    symlink(".", rules.join("self")).expect("link the rules to themselves");
    let read = read_project(&root, &env, &claude);
    assert_eq!(parts(&read), ["deep"]);
    assert_eq!(read.left_out, [left_out(rules, LeftOutReason::WalkBounds)]);

    // A branch too deep leaves the branches after it walked.
    let (_temp, root, env) = repository();
    let rules = root.join(".claude/rules");
    write(&rules, "a/2/3/4/5/6/7/x.md", "too-deep");
    write(&rules, "b/y.md", "after");
    let read = read_project(&root, &env, &claude);
    assert_eq!(parts(&read), ["after"]);
    assert_eq!(read.left_out, [left_out(rules, LeftOutReason::WalkBounds)]);

    // With a bound of 10 entries, 10 over two walks are read; the 11th is not.
    let ten = WalkBounds {
        entries: 10,
        ..WALK_BOUNDS
    };
    let (_temp, root, env) = repository();
    for index in 0..6 {
        write(&root, &format!(".claude/rules/{index:04}.md"), "r");
    }
    for index in 0..4 {
        write(&root, &format!("a/.claude/rules/{index:04}.md"), "a");
    }
    GitFixture::open(&root).commit_all("track a");
    let read = read_project_within(&root.join("a"), &env, &claude, ten);
    assert_eq!(read.text.expect("text").parts.len(), 10);
    assert_eq!(read.left_out, []);
    write(&root, "a/.claude/rules/0004.md", "a");
    let read = read_project_within(&root.join("a"), &env, &claude, ten);
    assert_eq!(read.text.expect("text").paths.len(), 10);
    assert_eq!(
        read.left_out,
        [left_out(
            root.join("a/.claude/rules"),
            LeftOutReason::WalkBounds
        )]
    );
}

/// The walks follow links through at most their budget of path components together, so a chain
/// of links into a deep tree cannot stall the preflight. Each link here costs itself, `..`,
/// `deep`, its levels of `d`, and the file: 50 with 46 levels, 51 with 47.
#[test]
fn the_rules_walk_resolves_links_within_a_budget() {
    let claude = repo_files(HarnessKind::ClaudeCode);
    let linked = |last_levels: usize| {
        let (temp, root, env) = repository();
        let rules = root.join(".claude/rules");
        fs::create_dir_all(&rules).expect("create the rules");
        for index in 0..3 {
            let levels = if index == 2 { last_levels } else { 46 };
            let target = format!("deep/{}{index:03}.md", "d/".repeat(levels));
            write(&root.join(".claude"), &target, "r");
            symlink(format!("../{target}"), rules.join(format!("{index:03}.md")))
                .expect("link a rule");
        }
        (temp, root, env, rules)
    };

    // With a budget of 150, 150 components are followed.
    let (_temp, root, env, _) = linked(46);
    let read = read_project_within(&root, &env, &claude, link_steps(150));
    assert_eq!(read.text.expect("text").paths.len(), 3);
    assert_eq!(read.left_out, []);

    // The 151st is not.
    let (_temp, root, env, rules) = linked(47);
    let read = read_project_within(&root, &env, &claude, link_steps(150));
    assert_eq!(read.text.expect("text").paths.len(), 2);
    assert_eq!(read.left_out, [left_out(rules, LeftOutReason::WalkBounds)]);
}

/// The links of named files take from the same budget as the rules walks, and a name without a
/// link takes nothing.
#[test]
fn named_files_share_the_link_budget() {
    let (_temp, root, env) = repository();
    write(&root, "CLAUDE.md", "plain");
    let rules = root.join(".claude/rules");
    fs::create_dir_all(&rules).expect("create the rules");
    // Three links of 50 lookups each spend a budget of 150.
    for index in 0..3 {
        let target = format!("deep/{}{index:03}.md", "d/".repeat(46));
        write(&root.join(".claude"), &target, "r");
        symlink(format!("../{target}"), rules.join(format!("{index:03}.md"))).expect("link a rule");
    }
    write(&root, "agents-real.md", "linked");
    symlink("agents-real.md", root.join("AGENTS.md")).expect("link AGENTS.md");
    write(&root, ".claude/AGENTS.md", "plain too");
    let read = read_project_within(
        &root,
        &env,
        &repo_files(HarnessKind::ClaudeCode),
        link_steps(150),
    );
    let paths = read.text.expect("text").paths;
    assert_eq!(paths.len(), 5);
    assert_eq!(paths.first(), Some(&root.join("CLAUDE.md")));
    assert_eq!(paths.last(), Some(&root.join(".claude/AGENTS.md")));
    assert_eq!(
        read.left_out,
        [left_out(root.join("AGENTS.md"), LeftOutReason::WalkBounds)]
    );
}

/// The tests of the walk bounds use smaller ones; these are the spec's.
#[test]
fn the_walk_bounds_are_the_specs() {
    assert_eq!(WALK_BOUNDS.entries, 1000);
    assert_eq!(WALK_BOUNDS.link_steps, 10_000);
}

/// A rule for some paths is read to see its front matter, so its bytes count toward the total.
#[test]
fn rules_for_some_paths_count_toward_the_total() {
    let (_temp, root, env) = repository();
    let rules = root.join(".claude/rules");
    let mut rule = b"---\npaths: [\"web/**\"]\n---\n".to_vec();
    rule.resize(MIB, b'x');
    for index in 0..5 {
        write(&rules, &format!("{index}.md"), &rule);
    }
    write(&root, "AGENTS.md", "after");
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(read.text, None);
    assert_eq!(
        read.left_out,
        [
            left_out(rules.join("0.md"), LeftOutReason::PathsRule),
            left_out(rules.join("1.md"), LeftOutReason::PathsRule),
            left_out(rules.join("2.md"), LeftOutReason::PathsRule),
            left_out(rules.join("3.md"), LeftOutReason::PathsRule),
            left_out(rules.join("4.md"), LeftOutReason::TotalPassed),
            left_out(root.join("AGENTS.md"), LeftOutReason::TotalPassed),
        ]
    );
}

/// A harness that reads the first of several names follows their links within the budget too.
#[test]
fn the_first_of_several_names_is_found_within_the_link_budget() {
    let (_temp, root, env) = repository();
    fs::create_dir(root.join("x")).expect("create x");
    // Thirty links of 402 lookups each (the link and the 401 components of its target), the last
    // to a missing file: fewer links than a path may resolve through, but more lookups than the
    // budget. Each target stays under the 1,024 bytes macOS allows a link.
    let hops = "x/../".repeat(200);
    for index in 0..30 {
        let next = if index == 29 {
            "missing.md".to_owned()
        } else {
            format!("l{}", index + 1)
        };
        symlink(format!("{hops}{next}"), root.join(format!("l{index}"))).expect("link");
    }
    symlink("l0", root.join("AGENTS.override.md")).expect("link the override");
    write(&root, "AGENTS.md", "plain");
    let codex = repo_files(HarnessKind::Codex);
    let read = read_project(&root, &env, &codex);
    assert_eq!(read.text, None);
    assert_eq!(
        read.left_out,
        [left_out(
            root.join("AGENTS.override.md"),
            LeftOutReason::WalkBounds
        )]
    );
}

#[test]
fn a_rules_subdirectory_outside_the_root_is_left_out() {
    let (_temp, root, env) = repository();
    let out = root.parent().expect("a parent").join("OUT");
    write(&out, "rule.md", "outside-rule");
    let rules = root.join(".claude/rules");
    write(&rules, "in.md", "in");
    symlink(&out, rules.join("ext")).expect("link a subdirectory");
    let read = read_project(&root, &env, &repo_files(HarnessKind::ClaudeCode));
    assert_eq!(parts(&read), ["in"]);
    assert_eq!(
        read.left_out,
        [left_out(rules.join("ext"), LeftOutReason::OutsideRoot)]
    );
}

/// A directory swapped for a link between finding a file and reading it is not followed.
#[test]
fn a_directory_swapped_for_a_link_after_find_is_not_followed() {
    let (_temp, root, _env) = repository();
    let out = root.parent().expect("a parent").join("OUT");
    write(&out, "CLAUDE.md", "secret");
    write(&root, ".claude/CLAUDE.md", "inside");
    let found = find(
        std::slice::from_ref(&root),
        &repo_files(HarnessKind::ClaudeCode),
        Some(&root),
    );
    assert_eq!(found.paths(), [root.join(".claude/CLAUDE.md")]);
    fs::rename(root.join(".claude"), root.join("moved")).expect("move .claude");
    symlink(&out, root.join(".claude")).expect("link .claude outside");
    let read = read(found).expect("read");
    assert_eq!(read.text, None);
}

#[test]
fn non_utf8_fails_naming_the_file() {
    let (_temp, root, env) = repository();
    write(&root, "AGENTS.md", [0xff]);
    let project = Project::of_workspace(&root, &env).expect("a project");
    let error = read(find(
        &project.dirs,
        &repo_files(HarnessKind::ClaudeCode),
        Some(project.root()),
    ))
    .expect_err("not UTF-8");
    assert_eq!(error.code(), ErrorCode::ConfigurationInvalid);
    assert!(
        error
            .message()
            .contains(&root.join("AGENTS.md").display().to_string()),
        "{error}"
    );
}
