//! The bundles and projects `pandra add --mcp FILE.mcpb` refuses, each before its first write.

use super::*;

/// A refusal's row: its name, the project's setup, the bundle, the error, and a part of its
/// message that only its reason gives.
type Refusal = (
    &'static str,
    fn(&Fixture),
    Vec<Entry>,
    ErrorCode,
    &'static str,
);

/// A row of a refusal that the file alone decides: its name, what is put at the path, the error,
/// and a part of the message.
type PathCase = (&'static str, fn(&Path), ErrorCode, &'static str);

/// What a refused conversion must leave as it was: every path below the fixture's root, other
/// than the home directory where the project's lock is, with the contents of each file.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read a directory") {
            let path = entry.expect("an entry").path();
            if path == root.join("home") {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                stack.push(path.clone());
                found.insert(path, None);
            } else if metadata.is_file() {
                let contents = fs::read(&path).expect("read");
                found.insert(path, Some(contents));
            } else {
                found.insert(path, None);
            }
        }
    }
    found
}

/// A project with no more than its definition.
fn plain(_: &Fixture) {}

/// A project whose `[mcp-servers.notes]` is an npm package server.
fn npm_table(fixture: &Fixture) {
    fixture.define(
        "\n[mcp-servers.notes]\npackage = \"npm\"\nname = \"notes-mcp\"\nversion = \"1.0.0\"\n",
    );
}

/// A project in a Git work tree whose rules ignore `dist/`.
fn ignoring_dist(fixture: &Fixture) {
    GitFixture::init(&fixture.project());
    fs::write(fixture.project().join(".gitignore"), "dist/\n").expect("write .gitignore");
}

/// A `servers` directory that is a link to a directory outside the project, holding a file.
fn linked_servers(fixture: &Fixture) {
    let outside = fixture.project().with_file_name("outside");
    fs::create_dir_all(&outside).expect("create");
    fs::write(outside.join("keep.txt"), "keep\n").expect("write");
    symlink(&outside, fixture.project().join("servers")).expect("link");
}

/// A table whose `path`'s parent is such a link.
fn table_below_a_link(fixture: &Fixture) {
    linked_servers(fixture);
    fixture.define(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"servers/notes\"\nentry = \"index.js\"\n",
    );
}

/// A table whose `path` reaches the linked `servers` through a directory that does not exist.
fn table_through_a_missing_directory(fixture: &Fixture) {
    linked_servers(fixture);
    fixture.define(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"x/../servers/notes\"\nentry = \"index.js\"\n",
    );
}

/// A project whose rules ignore `dist/` in `servers/notes` only, with a table whose `path`
/// leads there through `tools/..`.
fn ignoring_where_the_path_leads(fixture: &Fixture) {
    GitFixture::init(&fixture.project());
    fs::write(
        fixture.project().join(".gitignore"),
        "/servers/notes/dist/\n",
    )
    .expect("write .gitignore");
    fixture.define(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"tools/../servers/notes\"\nentry = \"index.js\"\n",
    );
}

/// A project in a Git work tree whose rules ignore every file named `f*`, with a table whose
/// `path` is 867 bytes long, in four directories that do not exist: a file's path below the
/// project stays within macOS's 1,023-byte lookup while the project's own path is at most 146
/// bytes.
fn long_table_in_a_repository(fixture: &Fixture) {
    GitFixture::init(&fixture.project());
    fs::write(fixture.project().join(".gitignore"), "f*\n").expect("write .gitignore");
    let path = vec!["d".repeat(216); 4].join("/");
    fixture.define(&format!(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"{path}\"\nentry = \"index.js\"\n"
    ));
}

/// A project in a Git work tree with a table whose `path` is 2,000 bytes long, in eight
/// directories that do not exist, which only a platform whose paths may be 4,095 bytes accepts.
#[cfg(not(target_os = "macos"))]
fn longer_table_in_a_repository(fixture: &Fixture) {
    GitFixture::init(&fixture.project());
    let path = vec!["d".repeat(249); 8].join("/");
    fixture.define(&format!(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"{path}\"\nentry = \"index.js\"\n"
    ));
}

/// A table whose `path` is `tools/..`.
fn table_at_its_parent(fixture: &Fixture) {
    fixture.define(
        "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"tools/..\"\nentry = \"index.js\"\n",
    );
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn refuses_what_it_cannot_convert() {
    let index = || file("index.js", "server\n");
    let entry_args = |extra: &str| json!(["${__dirname}/index.js", extra]);
    let uv = |files: Vec<Entry>| {
        let mut entries = vec![manifest(&uv_manifest(
            "notes",
            &["run", "--directory", "${__dirname}", "src/server.py"],
        ))];
        entries.extend(files);
        entries
    };
    // With the manifest and the entry point, one more entry than a package holds.
    let names: Vec<&'static str> = (1..pandra_package::MAX_ENTRIES)
        .map(|n| &*Box::leak(format!("f{n}").into_boxed_str()))
        .collect();
    let mut over_entries = vec![manifest(&node_with(&json!({}))), index()];
    // 9,998 ignored files below an 867-byte directory: 8.76 MB of paths that Git is asked about
    // and 8.92 MB that it answers, past their shared 16 MiB.
    let mut long_paths = vec![manifest(&node_with(&json!({}))), index()];
    long_paths.extend(names.iter().take(9_998).map(|name| file(name, "")));
    over_entries.extend(names.iter().map(|name| file(name, "")));
    // 9,999 listed entries, files only, below two directories they imply: one more than a
    // package holds.
    let mut in_two_dirs = vec![manifest(&node_with(&json!({}))), index()];
    in_two_dirs.extend(names.iter().skip(2).enumerate().map(|(n, name)| {
        let dir = if n % 2 == 0 { "a" } else { "b" };
        file(Box::leak(format!("{dir}/{name}").into_boxed_str()), "")
    }));
    let cases: Vec<Refusal> = vec![
        (
            "python",
            plain,
            vec![manifest(&node_with(&json!({"type": "python"}))), index()],
            ErrorCode::SourceInvalid,
            "the type python",
        ),
        (
            "a darwin override",
            plain,
            vec![
                manifest(&node_with(
                    &json!({"platform_overrides": {"darwin": {"command": "node"}}}),
                )),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "platform_overrides has an entry for darwin",
        ),
        (
            "multiple",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "args": entry_args("${user_config.dirs}"),
                    "user_config": {"dirs": {"type": "directory", "title": "D", "description": "d", "multiple": true}},
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "takes multiple values",
        ),
        (
            "a sensitive default",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "env": {"TOKEN": "${user_config.token}"},
                    "user_config": {"token": {"type": "string", "title": "T", "description": "t", "sensitive": true, "default": "x"}},
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "sensitive input `token` has a default",
        ),
        (
            "${HOME} in args",
            plain,
            vec![
                manifest(&node_with(&json!({"args": entry_args("${HOME}/notes")}))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "uses a variable",
        ),
        (
            "two keys that give one input name",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "env": {"A": "${user_config.apiKey}", "B": "${user_config.api_key}"},
                    "user_config": {
                        "apiKey": {"type": "string", "title": "K", "description": "k"},
                        "api_key": {"type": "string", "title": "K", "description": "k"},
                    },
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "inputs `apiKey` and `api_key` both become the input `api_key`",
        ),
        (
            "a reference to the name a key is renamed to",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "env": {"CONFIG": "${user_config.config_path}"},
                    "user_config": {"configPath": {"type": "string", "title": "C", "description": "c"}},
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "${user_config.config_path} refers to no input",
        ),
        (
            "a key whose snake_case form is not an input name",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "env": {"TOKEN": "${user_config.2ndKey}"},
                    "user_config": {"2ndKey": {"type": "string", "title": "K", "description": "k"}},
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "input `2ndKey` has no input name: its snake_case form `2nd_key`",
        ),
        (
            "an unknown field",
            plain,
            vec![manifest(&node_with(&json!({"colour": "red"}))), index()],
            ErrorCode::SourceInvalid,
            "unknown field `colour`",
        ),
        (
            "no manifest.json",
            plain,
            vec![index()],
            ErrorCode::SourceInvalid,
            "it has no manifest.json",
        ),
        (
            "a manifest one byte over 4 MiB",
            plain,
            vec![manifest_of_size(4 * 1024 * 1024 + 1), index()],
            ErrorCode::SourceInvalid,
            "manifest.json is larger than",
        ),
        (
            "manifest_version 0.5",
            plain,
            vec![
                manifest(&node_with(&json!({"manifest_version": "0.5"}))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "manifest_version \"0.5\", not 0.1 to 0.4",
        ),
        (
            "the type ruby",
            plain,
            vec![manifest(&node_with(&json!({"type": "ruby"}))), index()],
            ErrorCode::SourceInvalid,
            "server.type \"ruby\" is not node, uv, or binary",
        ),
        (
            "a command line that starts with another file",
            plain,
            vec![
                manifest(&node_with(&json!({"args": ["${__dirname}/other.js"]}))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "does not start with the node runtime's command line",
        ),
        (
            "a list as a default",
            plain,
            vec![
                manifest(&node_with(&json!({
                    "args": entry_args("--zone=${user_config.zone}"),
                    "user_config": {"zone": {"type": "string", "description": "Zones", "default": ["a"]}},
                }))),
                index(),
            ],
            ErrorCode::SourceInvalid,
            "input `zone` has a list as its default",
        ),
        (
            "a name no table name derives from",
            plain,
            vec![manifest(&node_with(&json!({"name": "acme/!!"}))), index()],
            ErrorCode::UsageError,
            "no table name can be derived",
        ),
        (
            "a table of another form under the name",
            npm_table,
            vec![manifest(&node_with(&json!({}))), index()],
            ErrorCode::McpNameTaken,
            "[mcp-servers.notes] already holds",
        ),
        (
            "a uv bundle without uv.lock whose entry point is missing",
            plain,
            uv(vec![file("pyproject.toml", "[project]\n")]),
            ErrorCode::SourceInvalid,
            "entry point \"src/server.py\" is not in",
        ),
        (
            "a uv bundle without pyproject.toml",
            plain,
            uv(vec![
                file("src/server.py", "print()\n"),
                file("uv.lock", "version = 1\n"),
            ]),
            ErrorCode::SourceInvalid,
            "needs pyproject.toml",
        ),
        (
            "a table whose path is tools/..",
            table_at_its_parent,
            vec![manifest(&node_with(&json!({}))), index()],
            ErrorCode::ProjectInvalid,
            "`mcp-servers.notes.path`",
        ),
        (
            "a link entry",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                TarEntry::Symlink {
                    path: "lib",
                    target: "/etc",
                },
            ],
            ErrorCode::SourceInvalid,
            "contains links",
        ),
        (
            "a ../ entry",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("../escape.js", "x\n"),
            ],
            ErrorCode::ArchiveInvalid,
            "parent path segment",
        ),
        (
            "one more entry than a package holds",
            plain,
            over_entries,
            ErrorCode::SourceTooLarge,
            "../notes.mcpb is too large to convert: the 10001 entries its archive lists and the directories their paths imply are more than the 10000 files and directories a package holds",
        ),
        (
            "fewer listed entries than a package holds, and the directories they imply",
            plain,
            in_two_dirs,
            ErrorCode::SourceTooLarge,
            "../notes.mcpb is too large to convert: the 9999 entries its archive lists and the directories their paths imply are more than the 10000 files and directories a package holds",
        ),
        (
            "one byte more than a package holds",
            plain,
            vec![TarEntry::File {
                path: "big",
                mode: 0o644,
                bytes: Box::leak(vec![0; 128 * 1024 * 1024 + 1].into_boxed_slice()),
            }],
            ErrorCode::SourceTooLarge,
            "../notes.mcpb is too large to convert: its archive declares 134217729 bytes of files, more than the 128 MiB a package holds",
        ),
        (
            "a file Git ignores, on a first import",
            ignoring_dist,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("dist/index.js", "built\n"),
            ],
            ErrorCode::SourceInvalid,
            "dist/index.js",
        ),
        (
            "a linked servers directory",
            linked_servers,
            vec![manifest(&node_with(&json!({}))), index()],
            ErrorCode::SourceInvalid,
            "which is a link",
        ),
        (
            "a table below a link",
            table_below_a_link,
            vec![manifest(&node_with(&json!({}))), index()],
            ErrorCode::SourceInvalid,
            "which is a link",
        ),
        (
            "a table whose path leads through `..` into a link",
            table_through_a_missing_directory,
            vec![manifest(&node_with(&json!({}))), index()],
            ErrorCode::SourceInvalid,
            "which is a link",
        ),
        (
            "a file Git ignores where a path through `..` leads",
            ignoring_where_the_path_leads,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("dist/index.js", "built\n"),
            ],
            ErrorCode::SourceInvalid,
            "dist/index.js",
        ),
        (
            "a .git directory",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file(".git/config", "[core]\n"),
            ],
            ErrorCode::SourceInvalid,
            "it holds `.git`,",
        ),
        (
            "a .GIT directory below another",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("lib/.GIT/HEAD", "ref: refs/heads/main\n"),
            ],
            ErrorCode::SourceInvalid,
            "it holds `lib/.GIT`,",
        ),
        (
            "a bare repository's layout at its root",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("HEAD", "ref: refs/heads/main\n"),
                file("objects/info/packs", ""),
                file("refs/heads/main", ""),
            ],
            ErrorCode::SourceInvalid,
            "it holds `HEAD`,",
        ),
        (
            "a bare repository's layout below another",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("lib/HEAD", "ref: refs/heads/main\n"),
                file("lib/refs/heads/main", ""),
            ],
            ErrorCode::SourceInvalid,
            "it holds `lib/HEAD`,",
        ),
        (
            "a bare repository's layout in another letter case",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("lib/head", "ref: refs/heads/main\n"),
                file("lib/CommonDir", "..\n"),
            ],
            ErrorCode::SourceInvalid,
            "it holds `lib/head`,",
        ),
        (
            "a bare repository's layout under Unicode case folding",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file("lib/HEAD", "ref: refs/heads/main\n"),
                // U+017F, the long s, folds to `s`.
                file("lib/ref\u{17F}/heads/main", ""),
            ],
            ErrorCode::SourceInvalid,
            "it holds `lib/HEAD`,",
        ),
        (
            "a .git directory with a code point HFS+ ignores",
            plain,
            vec![
                manifest(&node_with(&json!({}))),
                index(),
                file(".g\u{200C}it/config", "[core]\n"),
            ],
            ErrorCode::SourceInvalid,
            "which would make a Git repository",
        ),
        (
            "more path bytes than Git's question and answer may hold",
            long_table_in_a_repository,
            long_paths.clone(),
            ErrorCode::SourceTooLarge,
            "too many or too long to ask Git",
        ),
        // 9,999 files below a 2,000-byte directory: 20 MB of paths for Git, past its 16 MiB before
        // it is asked, which macOS's 1,023-byte paths cannot reach.
        #[cfg(not(target_os = "macos"))]
        (
            "more path bytes than Git is asked about",
            longer_table_in_a_repository,
            long_paths,
            ErrorCode::SourceTooLarge,
            "too many or too long to ask Git",
        ),
    ];
    for (case, setup, entries, code, reason) in cases {
        let fixture = Fixture::new();
        fixture.define("");
        setup(&fixture);
        let bundle = fixture.project().with_file_name("notes.mcpb");
        write_mcpb(&bundle, &entries);
        let root = fixture.project().parent().expect("the root").to_owned();
        let before = snapshot(&root);

        let error = convert(&fixture, "../notes.mcpb").await.expect_err(case);

        let message = error.to_error_object().message;
        assert_eq!(error.code(), code, "{case}: {message}");
        assert!(message.contains(reason), "{case}: {message}");
        let after = snapshot(&root);
        let changed: Vec<&PathBuf> = after
            .keys()
            .chain(before.keys())
            .filter(|path| after.get(*path) != before.get(*path))
            .collect();
        assert!(changed.is_empty(), "{case}: {changed:?} changed");
    }
}

#[tokio::test]
async fn refuses_a_directory_it_did_not_write() {
    let fixture = Fixture::new();
    fixture.define("");
    let mine = fixture.project().join("servers/notes/mine.txt");
    fs::create_dir_all(mine.parent().expect("a parent")).expect("create");
    fs::write(&mine, "the author's\n").expect("write");
    node_bundle(
        &fixture.project().join("notes.mcpb"),
        &[("index.js", "x\n")],
    );

    let error = convert(&fixture, "notes.mcpb").await.expect_err("refused");

    assert_eq!(error.code(), ErrorCode::McpNameTaken);
    assert_eq!(
        common::first_step(&error).0,
        "pandra add --mcp notes.mcpb --name OTHER"
    );
    assert_eq!(fs::read_to_string(&mine).expect("read"), "the author's\n");
    assert_eq!(
        fs::read_to_string(fixture.project().join("pandra.toml")).expect("read"),
        "name = \"agent\"\n"
    );
}

#[tokio::test]
async fn refuses_what_the_file_decides_before_the_project_lock() {
    let cases: [PathCase; 5] = [
        (
            "a missing file",
            |_| {},
            ErrorCode::UsageError,
            "notes.mcpb does not exist",
        ),
        (
            "a directory",
            |path| fs::create_dir(path).expect("create"),
            ErrorCode::UsageError,
            "notes.mcpb is not a regular file",
        ),
        (
            "a link to a bundle",
            |path| {
                let target = path.with_file_name("real.mcpb");
                node_bundle(&target, &[("index.js", "x\n")]);
                symlink(&target, path).expect("link");
            },
            ErrorCode::UsageError,
            "notes.mcpb is not a regular file",
        ),
        (
            "a bundle of the type python",
            |path| {
                let value = node_with(&json!({"type": "python"}));
                write_mcpb(path, &[manifest(&value), file("index.js", "x\n")]);
            },
            ErrorCode::SourceInvalid,
            "the type python",
        ),
        (
            "a bundle without its entry point",
            |path| write_mcpb(path, &[manifest(&node_with(&json!({})))]),
            ErrorCode::SourceInvalid,
            "index.js",
        ),
    ];
    for (case, setup, code, reason) in cases {
        let fixture = Fixture::new();
        fixture.define("");
        setup(&fixture.project().join("notes.mcpb"));
        let home = fixture.root.path().join("home");
        let before = snapshot(&home);

        let error = convert(&fixture, "notes.mcpb").await.expect_err(case);

        let message = error.to_error_object().message;
        assert_eq!(error.code(), code, "{case}: {message}");
        assert!(message.contains(reason), "{case}: {message}");
        assert!(
            !fixture.project().join("servers").exists(),
            "{case}: servers/ was made"
        );
        assert_eq!(
            snapshot(&home),
            before,
            "{case}: the data directory changed"
        );
    }
}

/// The operating system looks up a path of at most 4,095 bytes on Linux and 1,023 on macOS, which
/// `pandra build` reads the server's files by.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn bounds_the_longest_path_at_what_the_system_looks_up() {
    let longest = if cfg!(target_os = "macos") {
        1023
    } else {
        4095
    };
    // (how far past the longest path `<project>/<path>/index.js` goes, the error, and whether the
    // directory was made)
    let rows = [(0, None, true), (1, Some(ErrorCode::SourceTooLarge), false)];
    for (past, refused, written) in rows {
        let fixture = Fixture::new();
        let project = fs::canonicalize(fixture.project()).expect("the project directory");
        // The table's path in `d/` segments, its length what `/<path>/index.js` leaves.
        let length = longest + past - project.as_os_str().len() - "//index.js".len();
        let path = format!(
            "{}{}",
            "d/".repeat((length - 1) / 2),
            "d".repeat(2 - length % 2)
        );
        assert_eq!(path.len(), length);
        fixture.define(&format!(
            "\n[mcp-servers.notes]\nruntime = \"node\"\npath = \"{path}\"\nentry = \"index.js\"\n"
        ));
        node_bundle(
            &fixture.project().join("notes.mcpb"),
            &[("index.js", "x\n")],
        );

        let result = convert(&fixture, "notes.mcpb").await;

        assert_eq!(
            result.as_ref().err().map(OpError::code),
            refused,
            "{past}: {result:?}"
        );
        assert_eq!(fixture.project().join("d").exists(), written, "{past}");
        // What `pandra build` does: read the file by its path.
        let read = fs::read(project.join(&path).join("index.js")).ok();
        assert_eq!(read.is_some(), written, "{past}");
    }
}
