//! The hooks a derived agent inherits from its base, with the directories they run files of.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use pandra_package::{
    Component, Dependency, Hook, HookEvent, HookRun, Matcher, Package, PackagePath, Provenance,
    Tree,
};
use pandra_project::BuildError;
use pandra_test_support::TempDir;

use super::{build_in, text, with_base, write};

/// A hooks file with one `SessionStart` hook that runs `command`.
fn session_start(command: &str) -> String {
    format!(
        r#"{{"hooks":{{"SessionStart":[{{"hooks":[{{"type":"command","command":"{command}"}}]}}]}}}}"#
    )
}

/// Writes the plugin `p` at `dir/<at>`, with the skill `a` and a hook that runs `command`.
fn write_plugin(dir: &Path, at: &str, command: &str) {
    write(
        dir,
        &[
            (
                &format!("{at}/.claude-plugin/plugin.json"),
                r#"{"name":"p"}"#,
            ),
            (
                &format!("{at}/skills/a/SKILL.md"),
                "---\nname: a\ndescription: A.\n---\nA\n",
            ),
            (&format!("{at}/hooks/hooks.json"), &session_start(command)),
        ],
    );
}

/// Writes `hooks/deny.sh` under `dir` with `body`, executable.
fn write_script(dir: &Path, body: &str) {
    let path = dir.join("hooks/deny.sh");
    write(dir, &[("hooks/deny.sh", body)]);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
}

/// The provenance dependency of the plugin `p`'s directory in [`core`].
fn p_dependency() -> Dependency {
    Dependency {
        component: Component::Hooks,
        name: None,
        index: None,
        plugin: Some("p".parse().expect("a namespace")),
        uri: "git+https://github.com/acme/p".to_owned(),
        revision: Some(super::REVISION.to_owned()),
        path: None,
        digest: "sha256:0000000000000000000000000000000000000000000000000000000000000004"
            .parse()
            .expect("a digest"),
    }
}

/// The base `core`: its own `PreToolUse` hook on `Bash` and the plugin `p`'s `SessionStart`, with
/// [`p_dependency`] in its provenance, as a build from a Git plugin has.
fn core() -> Package {
    let dir = TempDir::new();
    write(
        dir.path(),
        &[(
            "pandra.toml",
            "name = \"core\"\n\n[[instructions]]\ntext = \"Core.\"\n\n[plugins.p]\npath = \"p\"\n\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/deny.sh\"\n",
        )],
    );
    write_script(dir.path(), "#!/bin/sh\nexit 0\n");
    write_plugin(dir.path(), "p", "echo p");
    let package = build_in(dir.path(), &pandra_project::ExternalContent::none())
        .expect("the base builds")
        .package;
    let mut manifest = package.manifest().clone();
    manifest.provenance = Some(Provenance {
        source: None,
        base: None,
        dependencies: vec![p_dependency()],
    });
    // `assemble` writes the generated files again.
    let mut content = Tree::new();
    for (path, node) in package.tree().iter() {
        if !["agent.json", "plugin.json", "mcp.json"].contains(&path.as_str()) {
            content
                .insert_node(path.clone(), node)
                .expect("entries of one tree");
        }
    }
    Package::assemble(&manifest, content).expect("a package")
}

/// The provenance dependencies of `package`.
fn dependencies(package: &Package) -> Vec<Dependency> {
    package
        .manifest()
        .provenance
        .as_ref()
        .map_or_else(Vec::new, |provenance| provenance.dependencies.clone())
}

/// Builds the agent of `definition`, with the files `prepare` writes, on [`core`].
fn derived(definition: &str, prepare: impl FnOnce(&Path)) -> Result<Package, BuildError> {
    let dir = TempDir::new();
    write(
        dir.path(),
        &[(
            "pandra.toml",
            &format!("{definition}\n[base]\npath = \"../core\"\n"),
        )],
    );
    prepare(dir.path());
    build_in(dir.path(), &with_base(&core())).map(|built| built.package)
}

fn own(path: &str, event: HookEvent, matcher: Option<&str>) -> Hook {
    Hook {
        event,
        matcher: matcher.map(|m| Matcher::parse(m).expect("a matcher").expect("not empty")),
        run: HookRun::File(PackagePath::try_new(path).expect("a package path")),
        timeout: None,
    }
}

fn plugin(command: &str) -> Hook {
    Hook {
        event: HookEvent::SessionStart,
        matcher: None,
        run: HookRun::Plugin {
            plugin: "p".parse().expect("a namespace"),
            command: command.to_owned(),
        },
        timeout: None,
    }
}

#[test]
fn base_hooks_are_inherited_first_with_their_directories() {
    let package = derived(
        "name = \"mine\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n",
        |dir| write_script(dir, "#!/bin/sh\necho mine\n"),
    )
    .expect("built");

    assert_eq!(
        package.manifest().hooks,
        [
            own(
                "hooks/agents/core/deny.sh",
                HookEvent::PreToolUse,
                Some("Bash")
            ),
            plugin("echo p"),
            own("hooks/agents/mine/deny.sh", HookEvent::Stop, None),
        ]
    );
    assert_eq!(
        text(&package, "hooks/agents/core/deny.sh").as_deref(),
        Some("#!/bin/sh\nexit 0\n")
    );
    assert_eq!(
        text(&package, "hooks/plugins/p/hooks/hooks.json"),
        Some(session_start("echo p"))
    );
    assert_eq!(dependencies(&package), [p_dependency()]);
}

#[test]
fn a_plugin_table_replaces_the_base_s_hooks_of_that_plugin() {
    let package = derived("name = \"mine\"\n\n[plugins.p]\npath = \"q\"\n", |dir| {
        write_plugin(dir, "q", "echo q");
    })
    .expect("built");

    assert_eq!(
        package.manifest().hooks,
        [
            own(
                "hooks/agents/core/deny.sh",
                HookEvent::PreToolUse,
                Some("Bash")
            ),
            plugin("echo q"),
        ]
    );
    assert_eq!(
        text(&package, "hooks/plugins/p/hooks/hooks.json"),
        Some(session_start("echo q"))
    );
    assert_eq!(dependencies(&package), []);
}

/// An agent named as the base, with its own hook that runs `hooks/deny.sh` on `Stop`.
const NAMED_AS_THE_BASE: &str =
    "name = \"core\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n";

#[test]
fn a_directory_of_the_base_s_name_with_other_files_is_refused() {
    let built = derived(NAMED_AS_THE_BASE, |dir| {
        write_script(dir, "#!/bin/sh\necho mine\n");
    });

    match built {
        Err(BuildError::HookDirectoryTwice { path }) => assert_eq!(path, "hooks/agents/core"),
        other => panic!(
            "not refused: {:?}",
            other.map(|package| package.manifest().hooks.clone())
        ),
    }
}

#[test]
fn the_same_directory_of_the_base_s_name_is_held_once() {
    let package = derived(NAMED_AS_THE_BASE, |dir| {
        write_script(dir, "#!/bin/sh\nexit 0\n");
    })
    .expect("built");

    assert_eq!(
        package.manifest().hooks,
        [
            own(
                "hooks/agents/core/deny.sh",
                HookEvent::PreToolUse,
                Some("Bash")
            ),
            plugin("echo p"),
            own("hooks/agents/core/deny.sh", HookEvent::Stop, None),
        ]
    );
}
