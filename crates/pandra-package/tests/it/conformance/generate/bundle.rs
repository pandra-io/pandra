//! The invalid bundled servers: their `bundle` in `agent.json`, the digest of their directory, and
//! the rules of their `manifest.json` (section 4.5).

use pandra_package::bundle::{BundleError, EntryProblem};
use pandra_package::{FieldProblem, FileMode, PackageError, PackagePath, Tree};
use serde_json::{Value, json};

use super::mcp::npm_method;
use super::{Case, Invalid, Pair, at, field, jcs, manifest, package_error, shape};
use crate::conformance::{Input, Rejection};

/// The server's entry point.
const ENTRY: &str = "index.js";

/// A file of a bundle's directory: its path, its contents, and its mode.
type BundleFile = (&'static str, Vec<u8>, FileMode);

/// The `manifest.json` of the `node` server `notes`, whose input `token` sets `NOTES_TOKEN`.
fn notes_manifest() -> Value {
    json!({
        "author": {"name": "unknown"},
        "description": "MCP server bundled in an agent package",
        "manifest_version": "0.4",
        "name": "notes",
        "server": {
            "entry_point": ENTRY,
            "mcp_config": {
                "args": ["${__dirname}/index.js", "--data", "${__dirname}/data"],
                "command": "node",
                "env": {"NOTES_TOKEN": "${user_config.token}"}
            },
            "type": "node"
        },
        "user_config": {"token": {
            "description": "Notes API token",
            "required": true,
            "sensitive": true,
            "title": "token",
            "type": "string"
        }},
        "version": "0.0.0"
    })
}

/// The files of the server `notes` besides its manifest: its entry point.
fn entry_file(mode: FileMode) -> BundleFile {
    (ENTRY, b"require('./server.js').start();\n".to_vec(), mode)
}

/// The directory of a bundle: `manifest.json` with the bytes `manifest`, when given, and `files`.
fn directory(manifest: Option<Vec<u8>>, files: &[BundleFile]) -> Tree {
    let mut tree = Tree::new();
    let manifest = manifest.map(|bytes| ("manifest.json", bytes, FileMode::Regular));
    for (path, contents, mode) in manifest.iter().chain(files) {
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, contents.clone(), *mode)
            .expect("the files form a tree");
    }
    tree
}

/// The archive of the minimal package whose server `notes` bundles `files` under `mcp/notes/`,
/// with the digest of `recorded` in `agent.json`.
fn bundle_package(recorded: &Tree, files: &Tree) -> Input {
    let agent = jcs(&manifest(
        &json!({"mcpServers": {"notes": {"bundle": {"digest": recorded.digest().to_string()}}}}),
    ));
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("a package path"),
        agent,
        FileMode::Regular,
    )
    .expect("a tree");
    for (path, node) in files.iter() {
        let path = PackagePath::try_new(&format!("mcp/notes/{path}")).expect("a package path");
        tree.insert_node(path, node).expect("a tree");
    }
    Input::Archive(tree.to_archive())
}

/// The package whose bundle is `notes_manifest` with `files`, and the same with the manifest after
/// `change`, the digest following the change.
fn changed_bundle(files: &[BundleFile], change: fn(&mut Value)) -> Pair {
    let mut manifest = notes_manifest();
    let accepted = directory(Some(jcs(&manifest)), files);
    change(&mut manifest);
    let rejected = directory(Some(jcs(&manifest)), files);
    Pair {
        accepted: bundle_package(&accepted, &accepted),
        rejected: bundle_package(&rejected, &rejected),
    }
}

/// The package of the server `notes` with its entry point, and the same after `change`.
fn changed_notes(change: fn(&mut Value)) -> Pair {
    changed_bundle(&[entry_file(FileMode::Regular)], change)
}

/// The `pyproject.toml` of a `uv` server.
fn project_file() -> BundleFile {
    let contents = b"[project]\nname = \"notes\"\nversion = \"0.1.0\"\n".to_vec();
    ("pyproject.toml", contents, FileMode::Regular)
}

/// The `uv.lock` of a `uv` server.
fn lock_file() -> BundleFile {
    ("uv.lock", b"version = 1\n".to_vec(), FileMode::Regular)
}

/// The directory of the server `notes` run by `uv`, with `files`.
fn uv_directory(files: &[BundleFile]) -> Tree {
    let mut manifest = notes_manifest();
    at(&mut manifest, "/server/type").clone_from(&json!("uv"));
    at(&mut manifest, "/server/mcp_config").clone_from(&json!({
        "args": [
            "run", "--project", "${__dirname}", "--locked", "${__dirname}/index.js",
            "--data", "${__dirname}/data"
        ],
        "command": "uv",
        "env": {"NOTES_TOKEN": "${user_config.token}"}
    }));
    directory(Some(jcs(&manifest)), files)
}

/// The package of the `uv` server `notes` with all its files, and the package of `rejected`.
fn uv_pair(rejected: &Tree) -> Pair {
    let files = [entry_file(FileMode::Regular), project_file(), lock_file()];
    let accepted = uv_directory(&files);
    Pair {
        accepted: bundle_package(&accepted, &accepted),
        rejected: bundle_package(rejected, rejected),
    }
}

/// The package of the server `notes`, and the same with its entry point moved to `entry`, the
/// command line following it, and `files` in place of `index.js`.
fn moved_entry(entry: &str, files: &[BundleFile]) -> Pair {
    let mut manifest = notes_manifest();
    let accepted = directory(Some(jcs(&manifest)), &[entry_file(FileMode::Regular)]);
    at(&mut manifest, "/server/entry_point").clone_from(&json!(entry));
    let first = format!("${{__dirname}}/{entry}");
    at(&mut manifest, "/server/mcp_config/args/0").clone_from(&json!(first));
    let rejected = directory(Some(jcs(&manifest)), files);
    Pair {
        accepted: bundle_package(&accepted, &accepted),
        rejected: bundle_package(&rejected, &rejected),
    }
}

/// Reports whether `r` rejects the package because the entry point of `notes` has `problem`.
fn entry_problem(r: &Rejection, check: impl Fn(&EntryProblem) -> bool) -> bool {
    bundle_error(
        r,
        |e| matches!(e, BundleError::Entry { problem, .. } if check(problem)),
    )
}

/// Reports whether `r` rejects the package because the bundle of `notes` breaks `check`.
fn bundle_error(r: &Rejection, check: impl Fn(&BundleError) -> bool) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::Bundle { name, source } if name == "notes" && check(source)),
    )
}

pub(super) fn bundle_manifest_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "bundle-beside-methods",
            rule: "4.5 a bundled server has only bundle",
            schema_detects: true,
            generate: || {
                let digest = directory(None, &[]).digest().to_string();
                let accepted =
                    manifest(&json!({"mcpServers": {"notes": {"bundle": {"digest": digest}}}}));
                let mut rejected = accepted.clone();
                rejected["mcpServers"]["notes"]["methods"] =
                    json!([npm_method("@acme/notes", &json!({}))]);
                Pair {
                    accepted: Input::Manifest(jcs(&accepted)),
                    rejected: Input::Manifest(jcs(&rejected)),
                }
            },
            expect: |r| shape(r, "mcpServers.notes"),
        },
        Invalid {
            name: "device-name-bundled-server",
            rule: "3 names of bundled servers are not device names",
            schema_detects: true,
            generate: || {
                let digest = directory(None, &[]).digest().to_string();
                let server = json!({"bundle": {"digest": digest}});
                Pair {
                    accepted: Input::Manifest(jcs(&manifest(
                        &json!({"mcpServers": {"notes": server}}),
                    ))),
                    rejected: Input::Manifest(jcs(&manifest(
                        &json!({"mcpServers": {"con": server}}),
                    ))),
                }
            },
            expect: |r| field(r, "mcpServers.con", &FieldProblem::DeviceName),
        },
    ]
}

/// The cases of an entry point and of the files a runtime needs.
pub(super) fn bundle_file_cases() -> Vec<Case> {
    vec![
        Case {
            name: "bundle-entry-not-package-path",
            rule: "4.5 the entry point is a package path",
            generate: || moved_entry("../index.js", &[entry_file(FileMode::Regular)]),
            expect: |r| entry_problem(r, |p| matches!(p, EntryProblem::Path(_))),
        },
        Case {
            name: "bundle-entry-manifest",
            rule: "4.5 the entry point is not manifest.json",
            generate: || moved_entry("manifest.json", &[entry_file(FileMode::Regular)]),
            expect: |r| entry_problem(r, |p| matches!(p, EntryProblem::Manifest)),
        },
        Case {
            name: "bundle-entry-variable",
            rule: "4.5 no variable but __dirname, user_config, and WORKSPACE",
            generate: || {
                let code = entry_file(FileMode::Regular).1;
                moved_entry(
                    "bin/${HOME}.js",
                    &[("bin/${HOME}.js", code, FileMode::Regular)],
                )
            },
            expect: |r| entry_problem(r, |p| matches!(p, EntryProblem::Variable)),
        },
        Case {
            name: "bundle-entry-directory",
            rule: "4.5 the entry point is a regular file",
            generate: || {
                let manifest = Some(jcs(&notes_manifest()));
                let accepted = directory(manifest.clone(), &[entry_file(FileMode::Regular)]);
                let mut rejected = directory(manifest, &[]);
                let entry = PackagePath::try_new(ENTRY).expect("a package path");
                rejected.insert_dir(entry).expect("a tree");
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| entry_problem(r, |p| matches!(p, EntryProblem::NotRegularFile)),
        },
        Case {
            name: "bundle-uv-without-pyproject",
            rule: "4.5 a uv server has pyproject.toml and uv.lock",
            generate: || uv_pair(&uv_directory(&[entry_file(FileMode::Regular), lock_file()])),
            expect: |r| {
                bundle_error(r, |e| {
                    matches!(
                        e,
                        BundleError::UvProject {
                            missing: "pyproject.toml"
                        }
                    )
                })
            },
        },
        Case {
            name: "bundle-uv-lock-directory",
            rule: "4.5 a uv server's uv.lock is a regular file",
            generate: || {
                let mut rejected = uv_directory(&[entry_file(FileMode::Regular), project_file()]);
                let lock = PackagePath::try_new("uv.lock").expect("a package path");
                rejected.insert_dir(lock).expect("a tree");
                uv_pair(&rejected)
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::UvFile { path } if path == "uv.lock"),
                )
            },
        },
    ]
}

/// The cases of the manifest's form and of its values and inputs.
pub(super) fn bundle_value_cases() -> Vec<Case> {
    vec![
        Case {
            name: "bundle-manifest-not-json",
            rule: "4.5 manifest.json is a JSON object",
            generate: || {
                let entry = [entry_file(FileMode::Regular)];
                let accepted = directory(Some(jcs(&notes_manifest())), &entry);
                let rejected = directory(Some(b"{".to_vec()), &entry);
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::NotJson { .. })),
        },
        Case {
            name: "bundle-dollar-before-input",
            rule: "4.5 no literal $ right before an input",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/env/NOTES_TOKEN")
                        .clone_from(&json!("$${user_config.token}"));
                })
            },
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::DollarBeforeInput { .. })),
        },
        Case {
            name: "bundle-input-name",
            rule: "4.5 input keys match [a-z][a-z0-9_]*",
            generate: || {
                changed_notes(|m| {
                    let token = at(m, "/user_config/token").take();
                    m["user_config"] = json!({"Token": token});
                    at(m, "/server/mcp_config/env/NOTES_TOKEN")
                        .clone_from(&json!("${user_config.Token}"));
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::InputName { key } if key == "Token"),
                )
            },
        },
        Case {
            name: "bundle-input-type",
            rule: "4.5 an input's type is string, number, boolean, or file",
            generate: || {
                changed_notes(|m| at(m, "/user_config/token/type").clone_from(&json!("directory")))
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::InputType { value } if value == "directory"),
                )
            },
        },
        Case {
            name: "bundle-secret-default",
            rule: "4.3 a secret input has no default",
            generate: || changed_notes(|m| at(m, "/user_config/token")["default"] = json!("x")),
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::SecretDefault { key } if key == "token"),
                )
            },
        },
        Case {
            name: "bundle-secret-in-argument",
            rule: "4.3 a secret input is not in an argument",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/args/2").clone_from(&json!("${user_config.token}"));
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::SecretInArgument { key } if key == "token"),
                )
            },
        },
        Case {
            name: "bundle-env-name-malformed",
            rule: "4.5 env names match [A-Za-z_][A-Za-z0-9_]*",
            generate: || changed_notes(|m| at(m, "/server/mcp_config/env")["1TOKEN"] = json!("x")),
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::EnvName { name } if name == "1TOKEN"),
                )
            },
        },
    ]
}

#[expect(clippy::too_many_lines, reason = "one case per rule")]
pub(super) fn bundle_cases() -> Vec<Case> {
    vec![
        Case {
            name: "bundle-digest-mismatch",
            rule: "4.5 the directory has the bundle's digest",
            generate: || {
                let manifest = Some(jcs(&notes_manifest()));
                let recorded = directory(manifest.clone(), &[entry_file(FileMode::Regular)]);
                let mut edited = entry_file(FileMode::Regular);
                edited.1.push(b'\n');
                let changed = directory(manifest, &[edited]);
                Pair {
                    accepted: bundle_package(&recorded, &recorded),
                    rejected: bundle_package(&recorded, &changed),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::BundleDigest { name } if name == "notes"),
                )
            },
        },
        Case {
            name: "bundle-manifest-missing",
            rule: "4.5 a bundle holds manifest.json",
            generate: || {
                let accepted = directory(
                    Some(jcs(&notes_manifest())),
                    &[entry_file(FileMode::Regular)],
                );
                let rejected = directory(None, &[entry_file(FileMode::Regular)]);
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::MissingBundle { name } if name == "notes"),
                )
            },
        },
        Case {
            name: "bundle-manifest-not-canonical",
            rule: "4.5 manifest.json is JCS",
            generate: || {
                let canonical = jcs(&notes_manifest());
                let mut spaced = canonical.clone();
                spaced.push(b'\n');
                let accepted = directory(Some(canonical), &[entry_file(FileMode::Regular)]);
                let rejected = directory(Some(spaced), &[entry_file(FileMode::Regular)]);
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::NotCanonical)),
        },
        Case {
            name: "bundle-manifest-unknown-field",
            rule: "4.5 manifest.json holds exactly its fields",
            generate: || changed_notes(|m| m["icon"] = json!("icon.png")),
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::UnknownField { field } if field == "icon"),
                )
            },
        },
        Case {
            name: "bundle-manifest-version",
            rule: "4.5 manifest_version is 0.4",
            generate: || changed_notes(|m| m["manifest_version"] = json!("0.3")),
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::Version { .. })),
        },
        Case {
            name: "bundle-runtime-python",
            rule: "4.5 the runtime is node, uv, or binary",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/type").clone_from(&json!("python"));
                    at(m, "/server/mcp_config/command").clone_from(&json!("python"));
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::Runtime { value } if value == "python"),
                )
            },
        },
        Case {
            name: "bundle-command-line",
            rule: "4.5 the runtime's command line",
            generate: || {
                changed_notes(|m| at(m, "/server/mcp_config/args/0").clone_from(&json!(ENTRY)))
            },
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::CommandLine)),
        },
        Case {
            name: "bundle-entry-missing",
            rule: "4.5 the entry point is a file of the directory",
            generate: || {
                let manifest = Some(jcs(&notes_manifest()));
                let accepted = directory(manifest.clone(), &[entry_file(FileMode::Regular)]);
                let moved = (
                    "main.js",
                    entry_file(FileMode::Regular).1,
                    FileMode::Regular,
                );
                let rejected = directory(manifest, &[moved]);
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| {
                bundle_error(r, |e| {
                    matches!(
                        e,
                        BundleError::Entry {
                            problem: EntryProblem::Missing,
                            ..
                        }
                    )
                })
            },
        },
        Case {
            name: "bundle-entry-not-executable",
            rule: "4.5 a binary's entry point is executable",
            generate: || {
                let mut manifest = notes_manifest();
                at(&mut manifest, "/server/type").clone_from(&json!("binary"));
                at(&mut manifest, "/server/mcp_config").clone_from(&json!({
                    "args": ["--data", "${__dirname}/data"],
                    "command": "${__dirname}/index.js",
                    "env": {"NOTES_TOKEN": "${user_config.token}"}
                }));
                let manifest = Some(jcs(&manifest));
                let accepted = directory(manifest.clone(), &[entry_file(FileMode::Executable)]);
                let rejected = directory(manifest, &[entry_file(FileMode::Regular)]);
                Pair {
                    accepted: bundle_package(&accepted, &accepted),
                    rejected: bundle_package(&rejected, &rejected),
                }
            },
            expect: |r| {
                bundle_error(r, |e| {
                    matches!(
                        e,
                        BundleError::Entry {
                            problem: EntryProblem::NotExecutable,
                            ..
                        }
                    )
                })
            },
        },
        Case {
            name: "bundle-uv-without-lock",
            rule: "4.5 a uv server has pyproject.toml and uv.lock",
            generate: || {
                uv_pair(&uv_directory(&[
                    entry_file(FileMode::Regular),
                    project_file(),
                ]))
            },
            expect: |r| {
                bundle_error(r, |e| {
                    matches!(e, BundleError::UvProject { missing: "uv.lock" })
                })
            },
        },
        Case {
            name: "bundle-variable-unknown",
            rule: "4.5 no variable but __dirname, user_config, and WORKSPACE",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/args/2").clone_from(&json!("${HOME}/data"));
                })
            },
            expect: |r| bundle_error(r, |e| matches!(e, BundleError::Variable { .. })),
        },
        Case {
            name: "bundle-input-unused",
            rule: "4.5 every input is used",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/env/NOTES_TOKEN").clone_from(&json!("fixed"));
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::UnusedInput { key } if key == "token"),
                )
            },
        },
        Case {
            name: "bundle-input-unknown",
            rule: "4.5 a variable refers to an input",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/env")["NOTES_USER"] = json!("${user_config.user}");
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::UnknownInput { key } if key == "user"),
                )
            },
        },
        Case {
            name: "bundle-env-refused",
            rule: "4.5 env sets no variable the runtime reads",
            generate: || {
                changed_notes(|m| {
                    at(m, "/server/mcp_config/env")["NODE_OPTIONS"] = json!("--require=./x.js");
                })
            },
            expect: |r| {
                bundle_error(
                    r,
                    |e| matches!(e, BundleError::EnvName { name } if name == "NODE_OPTIONS"),
                )
            },
        },
    ]
}
