//! The agent's hooks in a generation: the wrappers run each hook through the home's link, and the
//! harness gets one command per hook.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};

use pandra_harness::{DeliveredHook, HomeEntry, delivered_hooks, prepare_hooks};
use pandra_package::{FileMode, HookEvent, Node, Package, PackagePath, Tree, to_canonical_vec};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

/// A package named `reviewer` with `hooks` in its manifest and `files` besides `agent.json`.
fn package(hooks: &Value, files: &[(&str, &str, FileMode)]) -> Package {
    let manifest = json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "hooks": hooks,
    });
    let mut tree = Tree::new();
    let manifest = to_canonical_vec(&manifest).expect("manifest");
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        manifest,
        FileMode::Regular,
    )
    .expect("insert");
    for &(path, contents, mode) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents.as_bytes().to_vec(),
            mode,
        )
        .expect("insert");
    }
    Package::from_tree(tree).expect("package")
}

/// Writes `tree` below `root`, with the owner's execute permission on its executable files.
fn lay_out(tree: &Tree, root: &Path) {
    for (path, node) in tree.iter() {
        let target = root.join(path.as_str());
        match node {
            Node::Directory => fs::create_dir_all(&target).expect("create a directory"),
            Node::File(file) => {
                fs::write(&target, file.contents()).expect("write a file");
                if file.mode() == FileMode::Executable {
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod");
                }
            }
        }
    }
}

/// Runs the harness's `command` for a hook as a shell would, in `home`, with `input` on its
/// standard input; returns its stdout, exit code, and stderr.
fn run_hook(command: &str, home: &Path, input: &str) -> (String, Option<i32>, String) {
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TESTHOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("run the hook");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A plugin command whose text holds what a quoting mistake would change: a `'`, a `"`, a
/// backslash, a command substitution inside single quotes, and a newline.
const QUOTED: &str = "printf '[%s]\\n' 'a'\"'\"'b' \"c\\\"d\" 'e\\f' '$(echo no)'\nprintf 'two\\n'";

#[test]
fn wrappers_run_the_hook() {
    let package = package(
        &json!([
            {"event": "PreToolUse", "path": "hooks/agents/a/say.sh"},
            {"event": "PreToolUse", "path": "hooks/agents/a/it's $x.sh"},
            {"event": "Stop", "plugin": "p", "command":
                "printf '%s\\n' \"$CLAUDE_PLUGIN_ROOT\" \"$PLUGIN_ROOT\" \"$CLAUDE_PLUGIN_DATA\" \"$PLUGIN_DATA\"; cat \"${CLAUDE_PLUGIN_ROOT}/data.txt\""},
            {"event": "Stop", "plugin": "p", "command": QUOTED},
            {"event": "UserPromptSubmit", "path": "hooks/agents/a/cat.sh"},
        ]),
        &[
            (
                "hooks/agents/a/say.sh",
                "#!/bin/sh\nbasename \"$0\"\nexit 3\n",
                FileMode::Executable,
            ),
            (
                "hooks/agents/a/it's $x.sh",
                "#!/bin/sh\necho ran\n",
                FileMode::Executable,
            ),
            (
                "hooks/agents/a/cat.sh",
                "#!/bin/sh\nexec cat\n",
                FileMode::Executable,
            ),
            ("hooks/plugins/p/data.txt", "data\n", FileMode::Regular),
        ],
    );
    let hooks = &package.manifest().hooks;
    let mut generation = Tree::new();
    let mut home_entries = Vec::new();
    prepare_hooks(
        hooks,
        &package,
        "TESTHOME",
        &mut generation,
        &mut home_entries,
    );
    let delivered = delivered_hooks(hooks, "TESTHOME");

    let temp = TempDir::new();
    let generation_dir = temp.path().join("generation");
    lay_out(&generation, &generation_dir);
    for home_name in ["home", "a home's"] {
        let home = temp.path().join(home_name);
        fs::create_dir(&home).expect("create the home");
        symlink(generation_dir.join("hooks"), home.join("pandra-hooks")).expect("link");
        let home_text = home.to_str().expect("a UTF-8 path");
        let root = format!("{home_text}/pandra-hooks/plugins/p\n");
        let data = format!("{home_text}/pandra-hook-data/p\n");
        let paths = format!("{root}{root}{data}{data}data\n");
        let rows: [(&str, usize, &str, &str, i32); 5] = [
            ("an own hook", 0, "", "say.sh\n", 3),
            ("a file name to quote", 1, "", "ran\n", 0),
            ("a plugin's variables", 2, "", &paths, 0),
            (
                "a plugin's command to quote",
                3,
                "",
                "[a'b]\n[c\"d]\n[e\\f]\n[$(echo no)]\ntwo\n",
                0,
            ),
            ("standard input", 4, "{\"x\":1}", "{\"x\":1}", 0),
        ];
        for (name, index, input, want, status) in rows {
            let (stdout, code, stderr) = run_hook(&delivered[index].command, &home, input);
            assert_eq!(
                (stdout.as_str(), code),
                (want, Some(status)),
                "{home_name}: {name}: {stderr}"
            );
        }
        assert!(
            home.join("pandra-hook-data/p").is_dir(),
            "{home_name}: the data directory"
        );
    }
    assert_eq!(
        home_entries,
        [HomeEntry::Link {
            path: "pandra-hooks".to_owned(),
            target: pandra_harness::RoleRef::new(pandra_harness::FileRole::Generation, "hooks"),
        }]
    );
}

#[test]
fn no_hooks_add_nothing() {
    let package = package(
        &json!([{"event": "Stop", "path": "hooks/agents/a/stop.sh"}]),
        &[(
            "hooks/agents/a/stop.sh",
            "#!/bin/sh\n",
            FileMode::Executable,
        )],
    );
    let mut generation = Tree::new();
    generation
        .insert_file(
            PackagePath::try_new("instructions.md").expect("path"),
            b"hi".to_vec(),
            FileMode::Regular,
        )
        .expect("insert");
    let before = generation.digest();
    let mut home = vec![HomeEntry::File {
        path: "settings.json".to_owned(),
        contents: b"{}".to_vec(),
        mode: 0o644,
    }];
    let home_before = home.clone();
    prepare_hooks(&[], &package, "TESTHOME", &mut generation, &mut home);
    assert_eq!(generation.digest(), before);
    assert_eq!(home, home_before);
}

#[test]
fn delivered_hooks_name_the_wrappers() {
    let package = package(
        &json!([
            {"event": "PreToolUse", "matcher": "Bash|Edit", "path": "hooks/agents/a/one.sh", "timeout": 5},
            {"event": "Stop", "path": "hooks/agents/a/two.sh"},
        ]),
        &[
            ("hooks/agents/a/one.sh", "#!/bin/sh\n", FileMode::Executable),
            ("hooks/agents/a/two.sh", "#!/bin/sh\n", FileMode::Executable),
        ],
    );
    assert_eq!(
        delivered_hooks(&package.manifest().hooks, "TESTHOME"),
        [
            DeliveredHook {
                event: HookEvent::PreToolUse,
                matcher: Some("Bash|Edit".to_owned()),
                command: "\"$TESTHOME/pandra-hooks/run/1\"".to_owned(),
                timeout: 5,
            },
            DeliveredHook {
                event: HookEvent::Stop,
                matcher: None,
                command: "\"$TESTHOME/pandra-hooks/run/2\"".to_owned(),
                timeout: 600,
            },
        ]
    );
}
