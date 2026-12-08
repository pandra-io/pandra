//! An agent's own hooks: the project's `hooks/` directory goes into the package, and each entry's
//! file must be one the harness can run.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use pandra_package::{FileMode, Hook, HookEvent, HookRun, Matcher, Node, PackagePath};
use pandra_project::{BuildError, HookFileProblem};
use pandra_test_support::TempDir;

use super::{build_default, write_project};

/// A definition with one hook, whose `[[hooks]]` header is on line 6.
const ONE_HOOK: &str = r#"name = "reviewer"

[[instructions]]
path = "instructions.md"

[[hooks]]
event = "PostToolUse"
matcher = "Edit|Write"
command = "hooks/format.sh"
"#;

/// Writes `contents` to `dir/path` with `mode`, creating its directories.
fn write(dir: &Path, path: &str, contents: &str, mode: u32) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the directories");
    fs::write(&path, contents).expect("write the file");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("set the mode");
}

/// The mode of each file of `tree` below `prefix`, by its path.
fn files_below(tree: &pandra_package::Tree, prefix: &str) -> Vec<(String, FileMode)> {
    tree.iter()
        .filter_map(|(path, node)| match node {
            Node::File(file) if path.as_str().starts_with(prefix) => {
                Some((path.to_string(), file.mode()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn own_hooks_are_packaged() {
    let dir = TempDir::new();
    write_project(dir.path(), ONE_HOOK);
    write(dir.path(), "hooks/format.sh", "#!/bin/sh\n", 0o755);
    write(dir.path(), "hooks/lib/common.sh", "A=1\n", 0o644);

    let built = build_default(dir.path()).expect("build");

    let manifest = built.package.manifest();
    assert_eq!(
        manifest.hooks,
        [Hook {
            event: HookEvent::PostToolUse,
            matcher: Matcher::parse("Edit|Write").expect("a matcher"),
            run: HookRun::File(
                PackagePath::try_new("hooks/agents/reviewer/format.sh").expect("a path")
            ),
            timeout: None,
        }]
    );
    assert_eq!(
        files_below(built.package.tree(), "hooks/"),
        [
            (
                "hooks/agents/reviewer/format.sh".to_owned(),
                FileMode::Executable
            ),
            (
                "hooks/agents/reviewer/lib/common.sh".to_owned(),
                FileMode::Regular
            ),
        ]
    );
}

#[test]
fn a_hooks_directory_without_entries_is_not_packaged() {
    let dir = TempDir::new();
    write_project(
        dir.path(),
        "name = \"reviewer\"\n\n[[instructions]]\npath = \"instructions.md\"\n",
    );
    write(dir.path(), "hooks/format.sh", "#!/bin/sh\n", 0o755);

    let built = build_default(dir.path()).expect("build");

    assert_eq!(files_below(built.package.tree(), "hooks"), []);
    assert_eq!(built.package.manifest().hooks, []);
}

/// A row of [`own_hooks_are_refused`]: its name, what it puts in the project, and the problem.
type Refusal = (&'static str, fn(&Path), HookFileProblem);

#[test]
fn own_hooks_are_refused() {
    let rows: [Refusal; 5] = [
        ("no hooks/ directory", |_| {}, HookFileProblem::Missing),
        (
            "a missing file",
            |dir| write(dir, "hooks/other.sh", "#!/bin/sh\n", 0o755),
            HookFileProblem::Missing,
        ),
        (
            "a link to an executable file of hooks/",
            |dir| {
                write(dir, "hooks/real.sh", "#!/bin/sh\n", 0o755);
                symlink("real.sh", dir.join("hooks/format.sh")).expect("link");
            },
            HookFileProblem::NotRegular,
        ),
        (
            "a directory",
            |dir| write(dir, "hooks/format.sh/run.sh", "#!/bin/sh\n", 0o755),
            HookFileProblem::NotRegular,
        ),
        (
            "a file without its owner's execute permission",
            |dir| write(dir, "hooks/format.sh", "#!/bin/sh\n", 0o644),
            HookFileProblem::NotExecutable,
        ),
    ];
    for (row, setup, expected) in rows {
        let dir = TempDir::new();
        write_project(dir.path(), ONE_HOOK);
        setup(dir.path());

        let error = build_default(dir.path()).expect_err(row);

        let BuildError::HookFile {
            location,
            command,
            problem,
        } = error
        else {
            panic!("{row}: {error}");
        };
        assert_eq!(
            (location.line, command.as_str(), problem),
            (6, "hooks/format.sh", expected),
            "{row}"
        );
    }
}

/// A definition that takes the local plugin `demo` at `p`, with `extra` lines in its table.
fn plugin_definition(extra: &str) -> String {
    format!(
        "name = \"reviewer\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n[plugins.demo]\npath = \"p\"\n{extra}"
    )
}

/// Writes the plugin `demo` at `dir/p`, with one skill, `hooks` as its `hooks/hooks.json`, and a
/// script beside it.
fn write_plugin(dir: &Path, hooks: &str) {
    write(
        dir,
        "p/.claude-plugin/plugin.json",
        r#"{"name":"demo"}"#,
        0o644,
    );
    write(
        dir,
        "p/skills/a/SKILL.md",
        "---\nname: a\ndescription: A.\n---\nA\n",
        0o644,
    );
    write(dir, "p/hooks/hooks.json", hooks, 0o644);
    write(dir, "p/hooks/x.sh", "#!/bin/sh\n", 0o755);
}

/// Two hooks taken, a `PreToolUse` on `Bash` and a `Stop` with a timeout, whose group has a
/// matcher that Claude Code ignores, since `Stop` takes none.
const TWO_HOOKS: &str = r#"{"hooks":{
    "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"sh \"${CLAUDE_PLUGIN_ROOT}/hooks/x.sh\""}]}],
    "Stop":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo done","timeout":5}]}]
}}"#;

#[test]
fn plugin_hooks_are_packaged() {
    let dir = TempDir::new();
    write_project(dir.path(), &plugin_definition(""));
    write_plugin(dir.path(), TWO_HOOKS);

    let built = build_default(dir.path()).expect("build");

    let plugin = |command: &str| HookRun::Plugin {
        plugin: "demo".parse().expect("a namespace"),
        command: command.to_owned(),
    };
    assert_eq!(
        built.package.manifest().hooks,
        [
            Hook {
                event: HookEvent::PreToolUse,
                matcher: Matcher::parse("Bash").expect("a matcher"),
                run: plugin("sh \"${CLAUDE_PLUGIN_ROOT}/hooks/x.sh\""),
                timeout: None,
            },
            Hook {
                event: HookEvent::Stop,
                matcher: None,
                run: plugin("echo done"),
                timeout: Some(5),
            },
        ]
    );
    let paths: Vec<String> = files_below(built.package.tree(), "hooks/")
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        paths,
        [
            "hooks/plugins/demo/.claude-plugin/plugin.json",
            "hooks/plugins/demo/hooks/hooks.json",
            "hooks/plugins/demo/hooks/x.sh",
            "hooks/plugins/demo/skills/a/SKILL.md",
        ]
    );
    assert!(built.package.tree().file("skills/a/SKILL.md").is_some());
}

#[test]
fn plugin_hooks_not_taken_are_not_packaged() {
    let only_not_taken =
        r#"{"hooks":{"SubagentStart":[{"hooks":[{"type":"command","command":"x"}]}]}}"#;
    let rows = [
        ("hooks = false", "hooks = false\n", TWO_HOOKS),
        (
            "hooks = false and a file that is not JSON",
            "hooks = false\n",
            "{",
        ),
        ("only hooks that are not taken", "", only_not_taken),
    ];
    for (label, extra, hooks) in rows {
        let dir = TempDir::new();
        write_project(dir.path(), &plugin_definition(extra));
        write_plugin(dir.path(), hooks);

        let built = build_default(dir.path()).expect(label);

        assert_eq!(built.package.manifest().hooks, [], "{label}");
        assert_eq!(files_below(built.package.tree(), "hooks/"), [], "{label}");
    }
}
