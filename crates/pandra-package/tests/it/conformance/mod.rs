//! The conformance vectors under `tests/vectors`, which other implementations run too.
//!
//! Each valid case is built from its `tree.json` and must reproduce its `expected/` files byte for
//! byte, and each invalid input must be rejected for the rule its `expected.json` names. With
//! `UPDATE_VECTORS=1`, the tests first write the `expected/` files of the valid cases and the
//! inputs and `expected.json` of the invalid cases, from the generators under `generate/`, and the
//! diff is reviewed before committing; otherwise they only read committed files. The format is
//! described in `tests/vectors/README.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::Once;

use pandra_package::{
    Digest, Execution, Expanded, FileMode, InputValue, LayoutError, Limits, Manifest,
    ManifestError, OciError, Package, PackageError, PackagePath, SCHEMA_0_1_0, Tree,
    expand_package, expand_remote, read_package_file, verify, write_package_file,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod generate;
use crate::ustar;

use generate::invalid_cases;

/// The vectors directory.
const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors");

/// The normative JSON Schema of `agent.json`.
const SCHEMA: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/schema/0.1.0/agent.schema.json"
);

/// The valid cases, each a directory under `valid/`.
const VALID: [&str; 17] = [
    "base-git",
    "base-oci",
    "bundled-server",
    "expansion",
    "full",
    "hooks",
    "licenses",
    "long-paths",
    "method-transports",
    "minimal",
    "namespaces",
    "no-view",
    "registry-method-defaults",
    "registry-unsupported-method",
    "sort-order",
    "ssh-source",
    "view-omissions",
];

/// The valid case that also has a package file written with [`TAG`].
const TAGGED: &str = "minimal";

/// The tag of `package-tagged.agent.tar`.
const TAG: &str = "1.0.0";

/// Reports whether the tests write the generated vector files before reading them.
fn updating() -> bool {
    std::env::var_os("UPDATE_VECTORS").is_some_and(|value| value == "1")
}

/// Writes every generated vector file once, before any test reads them, when updating.
fn prepare() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if updating() {
            write_valid_expected();
            write_invalid_inputs();
        }
    });
}

#[test]
fn valid_vectors_match_expected_bytes() {
    prepare();
    assert_eq!(subdirectories("valid"), VALID.map(String::from).into());
    for case in VALID {
        let (package, built) = build_valid(case);
        let dir = case_dir("valid", case).join("expected");
        let names: BTreeSet<String> = built.keys().map(|name| (*name).to_owned()).collect();
        assert_eq!(files_under(&dir), names, "{case}: the files of expected/");
        for (name, bytes) in &built {
            assert!(
                read(&dir.join(name)) == *bytes,
                "{case}: expected/{name} differs; run with UPDATE_VECTORS=1 and review the diff"
            );
        }

        // A consumer accepts each form the producer wrote and reads back the package, and the tag
        // of a package file.
        let file = |name: &str| built[name].clone();
        let mut inputs = vec![
            ("archive.tar", Input::Archive(file("archive.tar")), None),
            (
                "oci-manifest.json",
                Input::Oci {
                    manifest: file("oci-manifest.json"),
                    config: file("agent.json"),
                    layer: file("archive.tar"),
                },
                None,
            ),
            (
                "package.agent.tar",
                Input::PackageFile(file("package.agent.tar")),
                None,
            ),
        ];
        if case == TAGGED {
            inputs.push((
                "package-tagged.agent.tar",
                Input::PackageFile(file("package-tagged.agent.tar")),
                Some(TAG.to_owned()),
            ));
        }
        for (name, input, tag) in inputs {
            match input.check() {
                Ok(read) => assert!(
                    read == Some((package.clone(), tag)),
                    "{case}: {name} reads back another package or tag"
                ),
                Err(rejection) => panic!("{case}: {name} is rejected: {rejection:?}"),
            }
        }
    }
}

#[test]
fn expected_archives_read_back_with_an_independent_reader() {
    prepare();
    for case in VALID {
        let dir = case_dir("valid", case).join("expected");
        let file = |name: &str| read(&dir.join(name));
        let from_tree_json = tree_json(case).into_iter().map(|entry| match entry {
            TreeEntry::File {
                path,
                executable,
                text,
            } => (
                path,
                Wanted::File {
                    executable,
                    data: text.into_bytes(),
                },
            ),
            TreeEntry::Directory { path } => (path, Wanted::Directory),
        });
        assert_listing(case, "archive.tar", &file("archive.tar"), from_tree_json);

        let manifest = file("oci-manifest.json");
        let blobs = [file("agent.json"), manifest.clone(), file("archive.tar")];
        let mut package_files = vec![("package.agent.tar", None)];
        if case == TAGGED {
            package_files.push(("package-tagged.agent.tar", Some(TAG)));
        }
        let regular = |data| Wanted::File {
            executable: false,
            data,
        };
        for (name, tag) in package_files {
            let mut entries: Vec<(String, Wanted)> = blobs
                .iter()
                .map(|blob| {
                    let path = format!("blobs/sha256/{}", Digest::sha256(blob).hex());
                    (path, regular(blob.clone()))
                })
                .collect();
            entries.push(("index.json".into(), regular(index_json(&manifest, tag))));
            let layout = br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec();
            entries.push(("oci-layout".into(), regular(layout)));
            assert_listing(case, name, &file(name), entries);
        }
    }
}

#[test]
fn rust_and_schema_agree_on_every_manifest() {
    prepare();
    let schema: Value =
        serde_json::from_slice(&read(Path::new(SCHEMA))).expect("the schema is JSON");
    assert_eq!(
        schema["$id"], SCHEMA_0_1_0,
        "the schema is identified by the $schema of 0.1.0"
    );
    jsonschema::draft202012::meta::validate(&schema).expect("a valid 2020-12 schema");
    let validator = jsonschema::draft202012::options()
        .offline()
        .should_validate_formats(false)
        .build(&schema)
        .expect("the schema compiles");

    // A valid manifest passes both; an invalid one fails Rust, and fails the schema exactly when
    // its expected.json says the schema alone detects the rule.
    let mut manifests = Vec::new();
    for case in VALID {
        let bytes = read(&case_dir("valid", case).join("expected/agent.json"));
        manifests.push((format!("valid/{case}"), bytes, true));
    }
    for case in subdirectories("invalid") {
        let dir = case_dir("invalid", &case);
        if dir.join("agent.json").exists() {
            let expected = Expected::read(&dir);
            manifests.push((
                format!("invalid/{case}"),
                read(&dir.join("agent.json")),
                !expected.schema_detects,
            ));
        }
    }
    for (case, bytes, schema_accepts) in manifests {
        let valid = case.starts_with("valid/");
        assert_eq!(Manifest::from_bytes(&bytes).is_ok(), valid, "{case}: rust");
        let value: Value = serde_json::from_slice(&bytes).expect("every manifest vector is JSON");
        assert_eq!(validator.is_valid(&value), schema_accepts, "{case}: schema");
    }
}

#[test]
fn invalid_vectors_are_rejected_for_the_stated_rule() {
    prepare();
    let cases = invalid_cases();
    let names: BTreeSet<String> = cases.iter().map(|case| case.name.to_owned()).collect();
    assert_eq!(names.len(), cases.len(), "case names are unique");
    assert_eq!(
        subdirectories("invalid"),
        names,
        "every directory is a known case and every case has one"
    );
    for case in &cases {
        let dir = case_dir("invalid", case.name);
        assert_eq!(
            Expected::read(&dir),
            case.expected(),
            "{}: expected.json",
            case.name
        );
        let input = Input::read(&dir);
        let mut files: BTreeSet<String> = input
            .files()
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        files.insert("expected.json".into());
        assert_eq!(
            files_under(&dir),
            files,
            "{}: the files of the case",
            case.name
        );
        // The committed input is still what the reviewed generator writes, and the input it is
        // generated from is still accepted, so it still differs from an accepted input in exactly
        // the way its case names.
        let pair = (case.generate)();
        assert!(
            pair.rejected.files() == input.files(),
            "{}: the committed input is not its generator's; regenerate and review the diff",
            case.name
        );
        if let Err(rejection) = pair.accepted.check() {
            panic!(
                "{}: the accepted counterpart is rejected: {rejection:?}",
                case.name
            );
        }
        match input.check() {
            Ok(_) => panic!("{}: accepted", case.name),
            Err(rejection) => assert!(
                (case.expect)(&rejection),
                "{}: rejected for another rule: {rejection:?}",
                case.name
            ),
        }
    }
}

// Valid cases.

/// An entry of `tree.json`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum TreeEntry {
    /// A regular file with UTF-8 contents.
    File {
        path: String,
        executable: bool,
        text: String,
    },
    /// A directory; the ancestors of other entries are implied, so only empty ones need an entry.
    Directory { path: String },
}

/// Reads the `tree.json` of the valid case `case`.
fn tree_json(case: &str) -> Vec<TreeEntry> {
    let path = case_dir("valid", case).join("tree.json");
    serde_json::from_slice(&read(&path)).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The package of the valid case `case`, built from its `tree.json`, and its `expected/` files by
/// name.
fn build_valid(case: &str) -> (Package, BTreeMap<&'static str, Vec<u8>>) {
    let mut tree = Tree::new();
    for entry in tree_json(case) {
        let inserted = match entry {
            TreeEntry::File {
                path,
                executable,
                text,
            } => {
                let mode = if executable {
                    FileMode::Executable
                } else {
                    FileMode::Regular
                };
                tree.insert_file(package_path(&path), text.into_bytes(), mode)
            }
            TreeEntry::Directory { path } => tree.insert_dir(package_path(&path)),
        };
        inserted.unwrap_or_else(|e| panic!("{case}: {e}"));
    }
    let package = Package::from_tree(tree).unwrap_or_else(|e| panic!("{case}: {e}"));
    let artifact = package.to_oci();
    let package_file = |tag| write_package_file(&artifact, tag).expect("the tag is valid");
    let mut files = BTreeMap::from([
        ("agent.json", artifact.config().to_vec()),
        ("archive.tar", package.to_archive()),
        ("oci-manifest.json", artifact.manifest_bytes().to_vec()),
        ("package.agent.tar", package_file(None)),
    ]);
    if case == TAGGED {
        files.insert("package-tagged.agent.tar", package_file(Some(TAG)));
    }
    let digests: BTreeMap<&str, String> = files
        .iter()
        .map(|(name, bytes)| (*name, Digest::sha256(bytes).to_string()))
        .collect();
    files.insert("digests.json", pretty(&digests));
    let inputs = case_dir("valid", case).join("inputs.json");
    if inputs.exists() {
        let inputs: Inputs = serde_json::from_slice(&read(&inputs))
            .unwrap_or_else(|e| panic!("{}: {e}", inputs.display()));
        files.insert(
            "expansion.json",
            pretty(&expansion(case, &package, &inputs)),
        );
    }
    (package, files)
}

/// `inputs.json` of a valid case: the values a user gives, by server and input name, and the
/// session's workspace.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    servers: BTreeMap<String, BTreeMap<String, String>>,
    workspace: String,
}

/// `expected/expansion.json`: the expansion of the default method of each server of `inputs.json`.
#[derive(Debug, Serialize)]
struct Expansions {
    servers: BTreeMap<String, Expansion>,
}

/// The expansion of one method: the command line and environment of a package, or the URL and
/// headers of a remote.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Expansion {
    Package {
        method: String,
        argv: Vec<String>,
        env: Vec<NameValue>,
    },
    Remote {
        method: String,
        url: String,
        headers: Vec<NameValue>,
    },
}

/// An environment variable or header, in the order the method lists it.
#[derive(Debug, Serialize)]
struct NameValue {
    name: String,
    value: String,
}

impl NameValue {
    /// The pairs of `expanded`, every value of which is text.
    fn all(expanded: Vec<(String, Expanded)>) -> Vec<Self> {
        expanded
            .into_iter()
            .map(|(name, value)| Self {
                value: value.to_text().expect("every value of a vector is text"),
                name,
            })
            .collect()
    }
}

/// Expands the default method of each server of `inputs` with its values.
fn expansion(case: &str, package: &Package, inputs: &Inputs) -> Expansions {
    let servers = inputs.servers.iter().map(|(name, given)| {
        let (_, server) = package
            .manifest()
            .mcp_servers
            .iter()
            .find(|(server, _)| server.as_str() == name)
            .unwrap_or_else(|| panic!("{case}: no server {name}"));
        let method = server.select(None).expect("the default is a method");
        let support = server.support_of(method);
        let values: BTreeMap<String, InputValue> = given
            .iter()
            .map(|(input, value)| (input.clone(), InputValue::Text(value.clone())))
            .collect();
        let fail = |e: pandra_package::ExpandError| -> ! { panic!("{case}: {name}: {e}") };
        let expansion = match support.execution() {
            Some(Execution::Package(package)) => {
                let expanded =
                    expand_package(package, &values, &inputs.workspace).unwrap_or_else(|e| fail(e));
                Expansion::Package {
                    method: method.id.to_string(),
                    argv: iter::once(expanded.program).chain(expanded.args).collect(),
                    env: NameValue::all(expanded.env_vars),
                }
            }
            Some(Execution::Remote(remote)) => {
                let expanded =
                    expand_remote(remote, &values, &inputs.workspace).unwrap_or_else(|e| fail(e));
                Expansion::Remote {
                    method: method.id.to_string(),
                    url: expanded.url,
                    headers: NameValue::all(expanded.headers),
                }
            }
            Some(Execution::Bundle(_)) => {
                panic!("{case}: {name}: a bundle has no expansion vector")
            }
            None => panic!("{case}: {name}: {:?}", support.unsupported()),
        };
        (name.clone(), expansion)
    });
    Expansions {
        servers: servers.collect(),
    }
}

fn write_valid_expected() {
    for case in VALID {
        let dir = case_dir("valid", case).join("expected");
        remove_dir(&dir);
        for (name, bytes) in build_valid(case).1 {
            write(&dir.join(name), &bytes);
        }
    }
}

/// What an archive must hold at a path: a regular file, executable or not, or a directory.
enum Wanted {
    File { executable: bool, data: Vec<u8> },
    Directory,
}

/// An archive entry as an independent reader lists it: stored name, typeflag, mode, and contents.
type Listed = (Vec<u8>, u8, u32, Vec<u8>);

/// Asserts that the reader in `tests/common`, which shares no code with the library, lists
/// `archive` as exactly the files and directories of `entries`, given by path in any order, with
/// their ancestors, in the order and with the modes of section 8.
fn assert_listing(
    case: &str,
    name: &str,
    archive: &[u8],
    entries: impl IntoIterator<Item = (String, Wanted)>,
) {
    // Sorting stored names, a directory's with its `/`, byte-wise is the order section 8 states.
    let mut wanted: BTreeMap<Vec<u8>, (u8, u32, Vec<u8>)> = BTreeMap::new();
    for (path, file) in entries {
        for (slash, _) in path.match_indices('/') {
            wanted.insert(
                format!("{}/", &path[..slash]).into_bytes(),
                (b'5', 0o755, Vec::new()),
            );
        }
        let entry = match file {
            Wanted::File { executable, data } => (
                path.into_bytes(),
                (b'0', if executable { 0o755 } else { 0o644 }, data),
            ),
            Wanted::Directory => (format!("{path}/").into_bytes(), (b'5', 0o755, Vec::new())),
        };
        wanted.insert(entry.0, entry.1);
    }
    let wanted: Vec<Listed> = wanted
        .into_iter()
        .map(|(n, (t, m, d))| (n, t, m, d))
        .collect();
    let listed: Vec<Listed> = ustar::entries(archive)
        .into_iter()
        .map(|entry| (entry.name, entry.typeflag, entry.mode, entry.data))
        .collect();
    let summary = |entries: &[Listed]| -> Vec<(String, char, u32, usize)> {
        entries
            .iter()
            .map(|(n, t, m, d)| {
                (
                    String::from_utf8_lossy(n).into_owned(),
                    char::from(*t),
                    *m,
                    d.len(),
                )
            })
            .collect()
    };
    assert_eq!(summary(&listed), summary(&wanted), "{case}: {name}");
    assert!(listed == wanted, "{case}: {name}: contents differ");
}

/// The `index.json` of a package file whose OCI manifest is `manifest`, written from section 10.
fn index_json(manifest: &[u8], tag: Option<&str>) -> Vec<u8> {
    let annotations = tag.map_or_else(String::new, |tag| {
        format!(r#""annotations":{{"org.opencontainers.image.ref.name":"{tag}"}},"#)
    });
    format!(
        concat!(
            r#"{{"manifests":[{{{}"digest":"{}","#,
            r#""mediaType":"application/vnd.oci.image.manifest.v1+json","size":{}}}],"#,
            r#""mediaType":"application/vnd.oci.image.index.v1+json","schemaVersion":2}}"#,
        ),
        annotations,
        Digest::sha256(manifest),
        manifest.len()
    )
    .into_bytes()
}

// Invalid cases.

/// The input of an invalid case, in one of the four forms the README describes.
#[derive(Debug)]
enum Input {
    /// `agent.json`, checked on its own.
    Manifest(Vec<u8>),
    /// `archive.tar`, the package content.
    Archive(Vec<u8>),
    /// `oci/manifest.json`, `oci/config.json`, and `oci/layer.tar`.
    Oci {
        manifest: Vec<u8>,
        config: Vec<u8>,
        layer: Vec<u8>,
    },
    /// `package.agent.tar`.
    PackageFile(Vec<u8>),
}

impl Input {
    /// The files of the input, by path relative to the case directory.
    fn files(&self) -> Vec<(&'static str, &[u8])> {
        match self {
            Self::Manifest(bytes) => vec![("agent.json", bytes.as_slice())],
            Self::Archive(bytes) => vec![("archive.tar", bytes.as_slice())],
            Self::Oci {
                manifest,
                config,
                layer,
            } => vec![
                ("oci/config.json", config.as_slice()),
                ("oci/layer.tar", layer.as_slice()),
                ("oci/manifest.json", manifest.as_slice()),
            ],
            Self::PackageFile(bytes) => vec![("package.agent.tar", bytes.as_slice())],
        }
    }

    /// Reads the committed input of the case directory `dir`, whose files decide the form.
    fn read(dir: &Path) -> Self {
        let file = |name: &str| read(&dir.join(name));
        if dir.join("agent.json").exists() {
            Self::Manifest(file("agent.json"))
        } else if dir.join("archive.tar").exists() {
            Self::Archive(file("archive.tar"))
        } else if dir.join("package.agent.tar").exists() {
            Self::PackageFile(file("package.agent.tar"))
        } else {
            Self::Oci {
                manifest: file("oci/manifest.json"),
                config: file("oci/config.json"),
                layer: file("oci/layer.tar"),
            }
        }
    }

    /// Checks the input as a consumer of its form does, and returns the package it holds with the
    /// tag of a package file, or `None` for a manifest on its own.
    fn check(&self) -> Result<Option<(Package, Option<String>)>, Rejection> {
        let limits = Limits::default();
        match self {
            Self::Manifest(bytes) => Manifest::from_bytes(bytes)
                .map(|_| None)
                .map_err(Rejection::Manifest),
            Self::Archive(bytes) => Package::from_archive(bytes, &limits)
                .map(|package| Some((package, None)))
                .map_err(Rejection::Package),
            Self::Oci {
                manifest,
                config,
                layer,
            } => verify(manifest, config, layer, &limits)
                .map(|(_, package)| Some((package, None)))
                .map_err(Rejection::Oci),
            Self::PackageFile(bytes) => read_package_file(bytes, &limits)
                .map(|file| Some((file.package, file.tag)))
                .map_err(Rejection::Layout),
        }
    }
}

/// The error a consumer returned, by the form of the input.
#[derive(Debug)]
enum Rejection {
    Manifest(ManifestError),
    Package(PackageError),
    Oci(OciError),
    Layout(LayoutError),
}

/// `expected.json` of an invalid case.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    /// The section and a short name of the rule the input breaks.
    rule: String,
    /// Whether the JSON Schema of `agent.json` alone rejects the input.
    schema_detects: bool,
}

impl Expected {
    fn read(dir: &Path) -> Self {
        let path = dir.join("expected.json");
        serde_json::from_slice(&read(&path)).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}

fn write_invalid_inputs() {
    for case in invalid_cases() {
        let pair = (case.generate)();
        let dir = case_dir("invalid", case.name);
        remove_dir(&dir);
        for (name, bytes) in pair.rejected.files() {
            write(&dir.join(name), bytes);
        }
        write(&dir.join("expected.json"), &pretty(&case.expected()));
    }
}

fn package_path(path: &str) -> PackagePath {
    PackagePath::try_new(path).unwrap_or_else(|e| panic!("{e}"))
}

// Files.

fn case_dir(kind: &str, case: &str) -> PathBuf {
    Path::new(VECTORS).join(kind).join(case)
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run with UPDATE_VECTORS=1 to generate the vectors",
            path.display()
        )
    })
}

fn write(path: &Path, bytes: &[u8]) {
    let dir = path.parent().expect("a vector file is in a directory");
    fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    fs::write(path, bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

fn remove_dir(dir: &Path) {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => panic!("{}: {e}", dir.display()),
        _ => {}
    }
}

/// Pretty JSON with a final newline, the form of the vector files that people read.
fn pretty(value: &impl Serialize) -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(value).expect("vector metadata serializes");
    text.push('\n');
    text.into_bytes()
}

/// The names of the case directories under `kind`.
fn subdirectories(kind: &str) -> BTreeSet<String> {
    let dir = Path::new(VECTORS).join(kind);
    fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.expect("a directory entry"))
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().into_string().expect("a UTF-8 case name"))
        .collect()
}

/// The files under `dir`, as `/`-separated paths relative to it.
fn files_under(dir: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((path, prefix)) = pending.pop() {
        let entries = fs::read_dir(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for entry in entries {
            let entry = entry.expect("a directory entry");
            let name = entry.file_name().into_string().expect("a UTF-8 file name");
            let relative = format!("{prefix}{name}");
            if entry.file_type().expect("a file type").is_dir() {
                pending.push((entry.path(), format!("{relative}/")));
            } else {
                files.insert(relative);
            }
        }
    }
    files
}
