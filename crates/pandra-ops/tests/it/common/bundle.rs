//! A bundled MCP server in a test's project.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// The entry point of the server [`notes`] writes for `runtime`.
pub(crate) fn entry(runtime: &str) -> &'static str {
    match runtime {
        "node" => "index.js",
        "uv" => "main.py",
        "binary" => "bin/notes",
        other => panic!("no runtime {other}"),
    }
}

/// Writes the files of a bundled server `notes` of `runtime` into `project`'s `servers/notes`,
/// and returns its `pandra.toml` table, whose arguments name the server's directory.
pub(crate) fn notes(project: &Path, runtime: &str) -> String {
    let dir = project.join("servers/notes");
    let entry = entry(runtime);
    let path = dir.join(entry);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the server's directory");
    fs::write(&path, format!("{runtime} server\n")).expect("write the entry point");
    if runtime == "binary" {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    }
    if runtime == "uv" {
        fs::write(dir.join("pyproject.toml"), "[project]\nname = \"notes\"\n")
            .expect("write pyproject.toml");
        fs::write(dir.join("uv.lock"), "version = 1\n").expect("write uv.lock");
    }
    format!(
        "\n[mcp-servers.notes]\nruntime = \"{runtime}\"\npath = \"servers/notes\"\nentry = \"{entry}\"\nargs = [\"--root\", \"${{SERVER_ROOT}}\"]\n"
    )
}
