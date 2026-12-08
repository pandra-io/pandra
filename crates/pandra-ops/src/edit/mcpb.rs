//! `pandra add --mcp FILE.mcpb`: an MCP Bundle file converted into a bundled server, its files
//! written into the server's directory and its table into `pandra.toml`.

mod destination;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::Path;

use pandra_fs::{OpenMode, Opened, open_regular};
use pandra_http::MAX_DOWNLOAD_BYTES;
use pandra_mcp::{
    CompileError, NativeForm, NativeInput, NativeServer, compile_bundled, is_input_name,
};
use pandra_package::bundle::{self, BundleError, BundleManifest, MANIFEST, Runtime};
use pandra_package::{
    Escaped, FileMode, Limits, MAX_JSON_BYTES, Materialized, Node, PackagePath, ServerName, Tree,
    Untrusted, file_system_key, to_canonical_vec,
};
use pandra_project::{ArchiveError, ArchiveLimits, LockMode, read_download, zip_declared};
use pandra_protocol::{
    AddDocument, CommandLine, ComponentChange, ComponentKind, ComponentUpdate, ErrorCode,
    InputRenamed, Issue, IssueCode, McpAdded, SCHEMA_VERSION,
};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, resolve_lockfile};
use crate::net::Net;
use crate::project::lock_project;
use crate::pull::git::git_entry;
use crate::remedy::{add_command, pandra_command};
use crate::{Context, OpError, Remediation};

use super::mcp_add::{name_of_last_segment, summary};
use super::{open_definition, write_edit};
use destination::{Destination, files_changed};

/// MCPB's variable for the server's directory.
const DIRNAME: &str = "${__dirname}";
/// The manifest versions the conversion reads.
const VERSIONS: [&str; 4] = ["0.1", "0.2", "0.3", "0.4"];
/// The variables MCPB expands to `/` on the machines Pandra runs on.
const SEPARATORS: [&str; 2] = ["${/}", "${pathSeparator}"];
/// The variables of an input's default that name a directory of the user's desktop session.
const HOME_VARIABLES: [&str; 4] = ["${HOME}", "${DESKTOP}", "${DOCUMENTS}", "${DOWNLOADS}"];
/// The placeholder for another table name in the remediation of a name in use.
const OTHER_NAME: &str = "OTHER";
/// The placeholder for the server's source in the remediation of a bundle over a package's bound.
const SERVER: &str = "SERVER";

/// The manifest of an MCP Bundle, versions 0.1 to 0.4: every field MCPB defines, so that any
/// other is refused as MCPB's own schema refuses it. The fields nothing in a run reads are kept
/// only as present or absent.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mcpb {
    #[serde(rename = "$schema")]
    schema: Option<IgnoredAny>,
    dxt_version: Option<String>,
    manifest_version: Option<String>,
    name: String,
    display_name: Option<IgnoredAny>,
    version: Option<IgnoredAny>,
    description: Option<IgnoredAny>,
    long_description: Option<IgnoredAny>,
    author: Option<IgnoredAny>,
    repository: Option<IgnoredAny>,
    homepage: Option<IgnoredAny>,
    documentation: Option<IgnoredAny>,
    support: Option<IgnoredAny>,
    icon: Option<IgnoredAny>,
    icons: Option<IgnoredAny>,
    screenshots: Option<IgnoredAny>,
    localization: Option<IgnoredAny>,
    tools: Option<IgnoredAny>,
    tools_generated: Option<IgnoredAny>,
    prompts: Option<IgnoredAny>,
    prompts_generated: Option<IgnoredAny>,
    keywords: Option<IgnoredAny>,
    license: Option<IgnoredAny>,
    privacy_policies: Option<IgnoredAny>,
    compatibility: Option<IgnoredAny>,
    #[serde(rename = "_meta")]
    meta: Option<IgnoredAny>,
    server: Server,
    #[serde(default)]
    user_config: BTreeMap<String, UserConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    #[serde(rename = "type")]
    kind: String,
    entry_point: String,
    mcp_config: McpConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfig {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    #[expect(
        clippy::zero_sized_map_values,
        reason = "only the platforms are read; their values are skipped unread"
    )]
    platform_overrides: BTreeMap<String, IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserConfig {
    #[serde(rename = "type")]
    kind: String,
    title: Option<IgnoredAny>,
    description: String,
    #[serde(default)]
    required: bool,
    default: Option<DefaultValue>,
    #[serde(default)]
    multiple: bool,
    #[serde(default)]
    sensitive: bool,
    min: Option<IgnoredAny>,
    max: Option<IgnoredAny>,
}

/// An input's `default`, of any type MCPB allows.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum DefaultValue {
    Text(String),
    Number(serde_json::Number),
    Flag(bool),
    List(#[expect(dead_code, reason = "a list is refused whatever it holds")] Vec<IgnoredAny>),
}

/// A bundle's manifest translated: its name, what the table holds, and the inputs renamed.
struct Converted {
    /// The manifest's `name`.
    name: String,
    /// What the manifest says about running the server, as Pandra templates.
    manifest: BundleManifest,
    /// Each `user_config` key that is not an input name, with the name it became, in key order.
    renamed: Vec<InputRenamed>,
}

/// Converts the MCP Bundle file at `path`, relative to the current directory, into the bundled
/// server `name`, or the name the manifest's `name` gives: every refusal comes before the first
/// write, and what the file alone decides before the project's lock. It then writes the files into the server's directory through
/// a sibling directory and a rename, and `pandra.toml` and `pandra.lock`.
///
/// # Errors
///
/// `usage_error` for a file that is missing or not a regular file, or a name that cannot be
/// derived; `source_too_large` for a file or archive over a bound; `archive_invalid` for a zip that
/// is malformed or unsafe; `source_invalid` for a bundle that cannot be converted, with the
/// reason; `mcp_name_taken` for a table of another form, or a directory no bundled table names;
/// and the errors of reading the project and writing.
pub(crate) async fn add(
    cx: &Context,
    path: &Path,
    name: Option<&ServerName>,
) -> Result<AddDocument, OpError> {
    let dir = cx.current_dir();
    // What the file alone decides is refused before the project's lock is taken.
    let tree = read_bundle(cx, path, name)?;
    if let Some(entry) = git_entry(&tree).or_else(|| bare_repository(&tree)) {
        let reason = format!(
            "it holds `{}`, which would make a Git repository in the project",
            Untrusted(entry.as_str())
        );
        return Err(invalid(path, &reason));
    }
    let mut warnings = Vec::new();
    let converted = convert(&tree, &mut warnings).map_err(|reason| invalid(path, &reason))?;
    let name = match name {
        Some(name) => name.clone(),
        None => name_of_last_segment(&converted.name).ok_or_else(|| {
            OpError::new(
                ErrorCode::UsageError,
                "no table name can be derived; give one with --name",
            )
        })?,
    };
    let (files, needs_uv_lock) = checked_files(path, &tree, &converted.manifest, &name)?;
    let (_lock, project) = lock_project(cx, dir).await?;
    let (text, mut edit) = open_definition(dir)?;
    let existing = project
        .definition()
        .mcp_servers()
        .iter()
        .map(|entry| &entry.server)
        .find(|server| server.name == name);
    let (server_dir, required) = destination(cx, path, &name, existing)?;
    let target = Destination::new(server_dir, project.dir(), &files)?;
    let found = target.check(dir)?;
    target.check_ignored(cx, &found, &files)?;
    let server_dir = target.written.clone();
    let server = NativeServer {
        name: name.clone(),
        required,
        form: table_form(&converted.manifest, &server_dir),
    };
    if needs_uv_lock {
        warnings.push(uv_lock_missing(&target.relative()));
    }
    let changed = files_changed(&target.existing_files(dir, &found)?, &files);

    match existing {
        None => edit.add_mcp_server(&name, &server.form),
        Some(_) => edit.replace_bundled_server(&name, &server.form),
    }
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let net = Net::new(cx);
    let prepinned = Prepinned::components(cx, Vec::new());
    let pending = resolve_lockfile(cx, &net, &edited_project, &LockMode::Sync, prepinned).await?;

    target.write(dir, &files)?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;
    let same = edited == text
        && changed.added.is_empty()
        && changed.changed.is_empty()
        && changed.removed.is_empty();
    let change = match existing {
        None => Change::Added,
        Some(_) if same => Change::Unchanged,
        Some(_) => Change::Updated,
    };
    let mut document = AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added: Vec::new(),
        updated: Vec::new(),
        unchanged: Vec::new(),
        lockfile: update.changes,
        skills: update.skills,
        plugins: update.plugins,
        previous_unavailable: update.previous_unavailable,
        base: update.base,
        mcp: None,
        plugin_command: None,
        warnings,
    };
    record_change(&mut document, change, &name, server_dir);
    document.mcp = Some(McpAdded {
        name: name.to_string(),
        method: None,
        previous_method: None,
        method_source: None,
        runs: None,
        unsupported: Vec::new(),
        files: Some(changed),
        renamed_inputs: Some(converted.renamed),
    });
    document.warnings.extend(update.warnings);
    Ok(document)
}

/// Whether the conversion adds the table, changes it or its files, or changes nothing.
#[derive(Clone, Copy)]
enum Change {
    Added,
    Updated,
    Unchanged,
}

/// The server's directory and its `required` for the table `name`: the directory of an existing
/// bundled table, or `servers/<name>` when no table has the name and nothing is there.
fn destination(
    cx: &Context,
    path: &Path,
    name: &ServerName,
    existing: Option<&NativeServer>,
) -> Result<(String, bool), OpError> {
    match existing {
        Some(NativeServer {
            form: NativeForm::Bundled { path, .. },
            required,
            ..
        }) => Ok((path.clone(), *required)),
        Some(server) => {
            let taken = format!(
                "[mcp-servers.{name}] already holds {}",
                summary(&server.form)
            );
            Err(name_taken(cx, path, &taken))
        }
        None => {
            let server_dir = format!("servers/{name}");
            if fs::symlink_metadata(cx.current_dir().join(&server_dir)).is_ok() {
                let taken = format!(
                    "{} exists, and no [mcp-servers.{name}] table names it",
                    Escaped(Path::new(&server_dir).display())
                );
                return Err(name_taken(cx, path, &taken));
            }
            Ok((server_dir, false))
        }
    }
}

/// Puts the table `name`, in `server_dir`, in the list of `document` that `change` gives.
fn record_change(
    document: &mut AddDocument,
    change: Change,
    name: &ServerName,
    server_dir: String,
) {
    let added = || ComponentChange {
        component: ComponentKind::McpServer,
        name: Some(name.to_string()),
        index: None,
        source: server_dir.clone(),
        revision: None,
        version: None,
        digest: None,
        hook: None,
    };
    match change {
        Change::Added => document.added.push(added()),
        Change::Unchanged => document.unchanged.push(added()),
        Change::Updated => document.updated.push(ComponentUpdate {
            component: ComponentKind::McpServer,
            name: Some(name.to_string()),
            index: None,
            source: server_dir.clone(),
            old_source: server_dir,
            old_ref: None,
            new_ref: None,
            old_version: None,
            new_version: None,
            old_method: None,
            new_method: None,
            old_revision: None,
            new_revision: None,
            old_digest: None,
            new_digest: None,
            hook: None,
        }),
    }
}

/// Reads the file at `path`, relative to the current directory, at most [`MAX_DOWNLOAD_BYTES`], as
/// a zip archive with the bounds of every archive Pandra reads and of a whole package; an archive
/// over a package's bound is refused with what it declares and the step of `add` with the table
/// `name`, if given, from another source.
fn read_bundle(cx: &Context, path: &Path, name: Option<&ServerName>) -> Result<Tree, OpError> {
    let full = cx.current_dir().join(path);
    let shown = Escaped(full.display());
    let file = match open_regular(&full, OpenMode::Read)? {
        Opened::File(file) => file,
        Opened::Missing => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!("{shown} does not exist"),
            ));
        }
        Opened::NotRegular => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!("{shown} is not a regular file"),
            ));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_DOWNLOAD_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            OpError::new(ErrorCode::IoError, format!("cannot read {shown}: {error}"))
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_DOWNLOAD_BYTES {
        return Err(OpError::new(
            ErrorCode::SourceTooLarge,
            format!("{shown} is larger than {MAX_DOWNLOAD_BYTES} bytes"),
        ));
    }
    let limits = Limits::default();
    let read = read_download(
        &bytes,
        "bundle.zip",
        None,
        &ArchiveLimits::default(),
        &limits,
    );
    match read {
        Ok(Materialized::Dir(tree)) => Ok(tree),
        Ok(Materialized::File(_)) => unreachable!("a zip is read as a directory"),
        Err(error @ (ArchiveError::TooLarge | ArchiveError::TooManyEntries)) => {
            Err(too_large(cx, path, name, &bytes, &limits, &error))
        }
        Err(error) => Err(error.into()),
    }
}

/// The refusal of the bundle at `path`, whose archive `bytes` exceed the package's `limits` as
/// `error` says, naming the bound and what the archive's central directory gives, with the step
/// that adds the server `name`, if given, from a package or a remote instead. Its names are at
/// most 4,096 bytes, so the 10,000 entries a package holds come before the 64 MiB of paths the
/// archive reader takes, and `error` is about one of the package's bounds.
fn too_large(
    cx: &Context,
    path: &Path,
    name: Option<&ServerName>,
    bytes: &[u8],
    limits: &Limits,
    error: &ArchiveError,
) -> OpError {
    let declared = zip_declared(bytes);
    let size = if matches!(error, ArchiveError::TooManyEntries) {
        // The bound also counts the directories that the listed paths imply.
        let entries = declared.map_or_else(
            || "its entries".to_owned(),
            |declared| format!("the {} entries its archive lists", declared.entries),
        );
        format!(
            "{entries} and the directories their paths imply are more than the {} files and directories a package holds",
            limits.max_entries
        )
    } else {
        // The zip reader refuses a file longer than its declared size, so the declared total
        // is over the bound too.
        let files = declared.map_or_else(
            || "its files take".to_owned(),
            |declared| format!("its archive declares {} bytes of files,", declared.bytes),
        );
        format!(
            "{files} more than the {} MiB a package holds",
            limits.max_bytes >> 20
        )
    };
    let mut args = vec!["add", "--mcp", SERVER];
    if let Some(name) = name {
        args.extend(["--name", name.as_str()]);
    }
    OpError::new(
        ErrorCode::SourceTooLarge,
        format!(
            "{} is too large to convert: {size}",
            Escaped(path.display())
        ),
    )
    .with_remediation(Remediation {
        command: add_command(cx, args),
        needs_user: true,
        description: format!(
            "add the server from its npm or PyPI package, OCI image, or remote instead, when its author publishes one, with {SERVER} its MCP Registry name or npm:, pypi:, or oci: and the package"
        ),
    })
}

/// The `HEAD` of a directory of `tree`, the root included, that also holds `objects`, `refs`, or
/// `commondir`, each name compared as [`file_system_key`] gives it, as a file system that ignores
/// case finds it: Git takes such a directory for a bare repository when it runs there, and reads
/// its configuration, which can name programs Git runs.
fn bare_repository(tree: &Tree) -> Option<&PackagePath> {
    // The directories, as compared, that hold a `HEAD`, and those that hold another part.
    let mut heads: BTreeMap<String, &PackagePath> = BTreeMap::new();
    let mut parts: BTreeSet<String> = BTreeSet::new();
    for (path, _) in tree.iter() {
        let key = file_system_key(path.as_str());
        let (dir, name) = key.rsplit_once('/').unwrap_or(("", &key));
        if name == "head" {
            heads.entry(dir.to_owned()).or_insert(path);
        } else if ["objects", "refs", "commondir"].contains(&name) {
            parts.insert(dir.to_owned());
        }
    }
    heads
        .into_iter()
        .find_map(|(dir, head)| parts.contains(&dir).then_some(head))
}

/// Reads the bundle's `manifest.json` and translates it as `pandra build` translates a table
/// forward, renaming each input whose key is not an input name, and noting the fields it drops in
/// one warning in `warnings`; the reason when it cannot.
fn convert(tree: &Tree, warnings: &mut Vec<Issue>) -> Result<Converted, String> {
    let mcpb = read_mcpb(tree)?;
    let mut dropped = present_fields(&mcpb);
    let Server {
        kind,
        entry_point,
        mcp_config,
    } = mcpb.server;
    if kind == "python" {
        return Err(
            "the type python vendors packages built for one platform; Pandra runs node, uv, and binary"
                .to_owned(),
        );
    }
    let runtime = Runtime::from_name(&kind).ok_or_else(|| {
        format!(
            "server.type \"{}\" is not node, uv, or binary",
            Untrusted(&kind)
        )
    })?;
    for platform in mcp_config.platform_overrides.keys() {
        if platform == "win32" {
            dropped.push(format!("server.mcp_config.platform_overrides.{platform}"));
        } else {
            return Err(format!(
                "server.mcp_config.platform_overrides has an entry for {}, which Pandra does not apply",
                Untrusted(platform)
            ));
        }
    }
    let command = separators(&mcp_config.command);
    let args: Vec<String> = mcp_config.args.iter().map(|arg| separators(arg)).collect();
    let rest = author_arguments(runtime, &entry_point, &command, &args).ok_or_else(|| {
        format!("server.mcp_config does not start with the {runtime} runtime's command line")
    })?;
    let names = input_names(mcpb.user_config.keys())?;
    let rest: Vec<String> = rest
        .iter()
        .map(|arg| renamed(arg, &names))
        .collect::<Result<_, _>>()?;
    let env: Map<String, Value> = mcp_config
        .env
        .iter()
        .map(|(name, value)| {
            let value = renamed(&separators(value), &names)?;
            Ok((name.clone(), Value::String(value)))
        })
        .collect::<Result<_, String>>()?;
    let mut user_config = Map::new();
    for (key, input) in mcpb.user_config {
        let entry = user_config_entry(&key, input, &mut dropped)?;
        user_config.insert(names[&key].clone(), entry);
    }
    if !dropped.is_empty() {
        warnings.push(dropped_warning(&dropped));
    }
    // The translated manifest goes through the reader of a package's manifest, which translates
    // the variables and checks every rule a package's server meets.
    let (command, mut prefix) = runtime.command_line(DIRNAME, &entry_point);
    prefix.extend(rest.iter().cloned());
    let mut mcp = Map::new();
    mcp.insert("command".to_owned(), Value::String(command));
    if !prefix.is_empty() {
        mcp.insert("args".to_owned(), json!(prefix));
    }
    if !env.is_empty() {
        mcp.insert("env".to_owned(), Value::Object(env));
    }
    let mut translated = json!({
        "manifest_version": "0.4",
        "name": mcpb.name,
        "version": "0.0.0",
        "description": "converted",
        "author": {"name": "unknown"},
        "server": {"type": runtime.as_str(), "entry_point": entry_point, "mcp_config": mcp},
    });
    if !user_config.is_empty() {
        translated["user_config"] = Value::Object(user_config);
    }
    let bytes = to_canonical_vec(&translated).map_err(|error| error.to_string())?;
    let manifest = bundle::parse(&bytes).map_err(|error| error.to_string())?;
    let renamed = names
        .into_iter()
        .filter(|(key, name)| key != name)
        .map(|(from, to)| InputRenamed { from, to })
        .collect();
    Ok(Converted {
        name: mcpb.name,
        manifest,
        renamed,
    })
}

/// The bundle's `manifest.json`, at most [`MAX_JSON_BYTES`], of a manifest version from 0.1 to
/// 0.4; the reason when it is not.
fn read_mcpb(tree: &Tree) -> Result<Mcpb, String> {
    let manifest = tree
        .file(MANIFEST)
        .ok_or_else(|| "it has no manifest.json".to_owned())?
        .contents();
    if manifest.len() > MAX_JSON_BYTES {
        return Err(format!(
            "manifest.json is larger than {MAX_JSON_BYTES} bytes"
        ));
    }
    let mcpb: Mcpb = serde_json::from_slice(manifest)
        .map_err(|error| format!("manifest.json: {}", Untrusted(&error.to_string())))?;
    let version = mcpb
        .manifest_version
        .as_deref()
        .or(mcpb.dxt_version.as_deref());
    if !version.is_some_and(|version| VERSIONS.contains(&version)) {
        let written =
            version.map_or_else(|| "none".to_owned(), |v| format!("\"{}\"", Untrusted(v)));
        return Err(format!(
            "manifest.json has manifest_version {written}, not 0.1 to 0.4"
        ));
    }
    Ok(mcpb)
}

/// The input name of each `user_config` key: the key itself when it is one, else its form in
/// snake case; the reason when two keys give one name or a form is still not an input name.
fn input_names<'a>(
    keys: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut names = BTreeMap::new();
    let mut taken: BTreeMap<String, &str> = BTreeMap::new();
    for key in keys {
        let name = snake_case(key);
        if !is_input_name(&name) {
            return Err(format!(
                "input `{}` has no input name: its snake_case form `{}` must match [a-z][a-z0-9_]*",
                Untrusted(key),
                Untrusted(&name)
            ));
        }
        if let Some(other) = taken.insert(name.clone(), key) {
            return Err(format!(
                "inputs `{}` and `{}` both become the input `{}`",
                Untrusted(other),
                Untrusted(key),
                Untrusted(&name)
            ));
        }
        names.insert(key.clone(), name);
    }
    Ok(names)
}

/// `key` in snake case: `_` before an ASCII upper-case letter that follows a lower-case letter or
/// a digit, every ASCII letter in lower case, and one `_` for each run of other characters outside
/// `[a-z0-9_]`. An input name gives itself.
fn snake_case(key: &str) -> String {
    let mut name = String::with_capacity(key.len());
    let mut previous: Option<char> = None;
    let mut in_run = false;
    for c in key.chars() {
        if c.is_ascii_uppercase()
            && previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
        {
            name.push('_');
        }
        let lower = c.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '_' {
            name.push(lower);
            in_run = false;
        } else if !in_run {
            name.push('_');
            in_run = true;
        }
        previous = Some(c);
    }
    name
}

/// `text` with each `${user_config.<key>}` written with the input name `names` gives its key, in
/// one pass; any other text stays as it is.
///
/// # Errors
///
/// A reference to a key `names` does not hold, which a renamed input's name would otherwise take.
fn renamed(text: &str, names: &BTreeMap<String, String>) -> Result<String, String> {
    const PREFIX: &str = "${user_config.";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PREFIX) {
        let after = &rest[start + PREFIX.len()..];
        let Some(end) = after.find('}') else {
            break;
        };
        out.push_str(&rest[..start + PREFIX.len()]);
        let key = &after[..end];
        let name = names
            .get(key)
            .ok_or_else(|| format!("${{user_config.{}}} refers to no input", Untrusted(key)))?;
        out.push_str(name);
        rest = &after[end..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The top-level fields of `mcpb` that nothing in a run reads, in the order the spec lists them.
fn present_fields(mcpb: &Mcpb) -> Vec<String> {
    let present = [
        ("display_name", mcpb.display_name.is_some()),
        ("description", mcpb.description.is_some()),
        ("long_description", mcpb.long_description.is_some()),
        ("version", mcpb.version.is_some()),
        ("author", mcpb.author.is_some()),
        ("repository", mcpb.repository.is_some()),
        ("homepage", mcpb.homepage.is_some()),
        ("documentation", mcpb.documentation.is_some()),
        ("support", mcpb.support.is_some()),
        ("icon", mcpb.icon.is_some()),
        ("icons", mcpb.icons.is_some()),
        ("screenshots", mcpb.screenshots.is_some()),
        ("localization", mcpb.localization.is_some()),
        ("tools", mcpb.tools.is_some()),
        ("tools_generated", mcpb.tools_generated.is_some()),
        ("prompts", mcpb.prompts.is_some()),
        ("prompts_generated", mcpb.prompts_generated.is_some()),
        ("keywords", mcpb.keywords.is_some()),
        ("license", mcpb.license.is_some()),
        ("privacy_policies", mcpb.privacy_policies.is_some()),
        ("compatibility", mcpb.compatibility.is_some()),
        ("_meta", mcpb.meta.is_some()),
        ("$schema", mcpb.schema.is_some()),
        (
            "dxt_version",
            mcpb.dxt_version.is_some() && mcpb.manifest_version.is_some(),
        ),
    ];
    present
        .iter()
        .filter(|(_, present)| *present)
        .map(|(field, _)| (*field).to_owned())
        .collect()
}

/// `text` with `${/}` and `${pathSeparator}` as `/`.
fn separators(text: &str) -> String {
    SEPARATORS.iter().fold(text.to_owned(), |text, variable| {
        text.replace(variable, "/")
    })
}

/// The author's arguments of `mcp_config`, after the runtime's command line, with
/// `${__dirname}/` or nothing before the entry point, and for `uv` also MCPB's own
/// `uv run --directory ${__dirname} <entry>`; `None` for a command line of another shape.
fn author_arguments<'a>(
    runtime: Runtime,
    entry: &str,
    command: &str,
    args: &'a [String],
) -> Option<&'a [String]> {
    let is_entry = |text: &str| {
        text == entry
            || text
                .strip_prefix(DIRNAME)
                .and_then(|rest| rest.strip_prefix('/'))
                == Some(entry)
    };
    let after = |prefix: &[&str]| {
        (args.len() >= prefix.len() && args.iter().zip(prefix).all(|(arg, word)| arg == word))
            .then(|| &args[prefix.len()..])
    };
    let (first, rest) = match runtime {
        Runtime::Binary => return is_entry(command).then_some(args),
        Runtime::Node if command == "node" => args.split_first()?,
        Runtime::Uv if command == "uv" => after(&["run", "--project", DIRNAME, "--locked"])
            .or_else(|| after(&["run", "--directory", DIRNAME]))?
            .split_first()?,
        Runtime::Node | Runtime::Uv => return None,
    };
    is_entry(first).then_some(rest)
}

/// The input `key` as the manifest of a package writes it: `directory` as the type `file`, a
/// default as text, a sensitive input's empty default as none, and the `title`, `min`, `max`, and
/// a `default` that names a directory of the user's desktop session dropped, each noted in
/// `dropped`; the reason when it is refused.
fn user_config_entry(
    key: &str,
    input: UserConfig,
    dropped: &mut Vec<String>,
) -> Result<Value, String> {
    let shown = Untrusted(key);
    if input.multiple {
        return Err(format!(
            "input `{shown}` takes multiple values, which a bundled server cannot have"
        ));
    }
    let mut default = match input.default {
        None => None,
        Some(DefaultValue::Text(text)) => Some(separators(&text)),
        Some(DefaultValue::Number(number)) => Some(number.to_string()),
        Some(DefaultValue::Flag(flag)) => Some(flag.to_string()),
        Some(DefaultValue::List(_)) => {
            return Err(format!(
                "input `{shown}` has a list as its default, which a bundled server cannot have"
            ));
        }
    };
    for (field, present) in [
        ("title", input.title.is_some()),
        ("min", input.min.is_some()),
        ("max", input.max.is_some()),
    ] {
        if present {
            dropped.push(format!("user_config.{key}.{field}"));
        }
    }
    // MCPB clients take an empty default as no value. Any other default of a sensitive input
    // stays, which the package's reader refuses.
    if input.sensitive && default.as_deref() == Some("") {
        default = None;
    } else if !input.sensitive
        && default.as_deref().is_some_and(|text| {
            HOME_VARIABLES
                .iter()
                .any(|variable| text.contains(variable))
        })
    {
        default = None;
        dropped.push(format!("user_config.{key}.default"));
    }
    let kind = if input.kind == "directory" {
        "file".to_owned()
    } else {
        input.kind
    };
    let mut entry = json!({"type": kind, "title": key, "description": input.description});
    if let Some(default) = default {
        entry["default"] = Value::String(default);
    }
    if input.required {
        entry["required"] = Value::Bool(true);
    }
    if input.sensitive {
        entry["sensitive"] = Value::Bool(true);
    }
    Ok(entry)
}

/// The one warning that the manifest's `fields` were dropped, listing each.
fn dropped_warning(fields: &[String]) -> Issue {
    let shown: Vec<String> = fields
        .iter()
        .map(|field| format!("`{}`", Untrusted(field)))
        .collect();
    Issue {
        code: IssueCode::McpbFieldDropped,
        message: format!(
            "dropped from the bundle's manifest what nothing in a run reads: {}",
            shown.join(", ")
        ),
        details: Some(json!({ "fields": fields })),
    }
}

/// The warning that the `uv` server in `server_dir`, below the project directory with each `..`
/// applied, has no `uv.lock`, with the command that creates it, run where `add` ran.
fn uv_lock_missing(server_dir: &str) -> Issue {
    // uv would read a path that starts with `-` as an option.
    let project = if server_dir.starts_with('-') {
        format!("./{server_dir}")
    } else {
        server_dir.to_owned()
    };
    let step = Remediation {
        command: CommandLine::new(["uv", "lock", "--project", &project]),
        needs_user: false,
        description: "create it before pandra build".to_owned(),
    };
    Issue {
        code: IssueCode::McpbUvLockMissing,
        message: format!(
            "{} has no uv.lock, which pandra build needs",
            Untrusted(server_dir)
        ),
        details: Some(json!({ "path": server_dir, "remediation": [step.step()] })),
    }
}

/// The refusal of the bundle at `path` for `reason`.
fn invalid(path: &Path, reason: &str) -> OpError {
    OpError::new(
        ErrorCode::SourceInvalid,
        format!("{} cannot be converted: {reason}", Escaped(path.display())),
    )
}

/// The refusal of a name, which `taken` says why, with the command that converts the bundle at
/// `path` under another name.
fn name_taken(cx: &Context, path: &Path, taken: &str) -> OpError {
    let file = path.display().to_string();
    OpError::new(
        ErrorCode::McpNameTaken,
        format!("{taken}; choose another name with --name"),
    )
    .with_remediation(Remediation {
        command: pandra_command(cx, ["add", "--mcp", &file, "--name", OTHER_NAME]),
        needs_user: true,
        description: "convert it under another name".to_owned(),
    })
}

/// The files of the bundle at `path`, whose tree is `tree` and manifest `manifest`, as the table
/// `name` holds them, checked as `pandra build` checks them, and whether only `uv.lock` is missing,
/// which `pandra build` refuses until `uv lock` creates it. The checks read no table's `path`, so
/// the server is checked in the directory a new table gets.
fn checked_files(
    path: &Path,
    tree: &Tree,
    manifest: &BundleManifest,
    name: &ServerName,
) -> Result<(Tree, bool), OpError> {
    let files = server_files(tree, manifest)?;
    let server = NativeServer {
        name: name.clone(),
        required: false,
        form: table_form(manifest, &format!("servers/{name}")),
    };
    match compile_bundled(&server, files.clone()) {
        Ok(_) => Ok((files, false)),
        // `check_files` gives it only when every other rule holds.
        Err(CompileError::Bundle(BundleError::UvProject { missing: "uv.lock" })) => {
            Ok((files, true))
        }
        Err(error) => Err(invalid(path, &error.to_string())),
    }
}

/// The bundle's files without its `manifest.json`, the entry point of a `binary` server made
/// executable.
fn server_files(tree: &Tree, manifest: &BundleManifest) -> Result<Tree, OpError> {
    let mut files = Tree::new();
    for (path, node) in tree.iter() {
        if path.as_str() == MANIFEST {
            continue;
        }
        let inserted = match node {
            Node::File(file)
                if manifest.runtime() == Runtime::Binary && path == manifest.entry() =>
            {
                files.insert_file(path.clone(), file.contents().to_vec(), FileMode::Executable)
            }
            node => files.insert_node(path.clone(), node),
        };
        inserted.map_err(|error| OpError::new(ErrorCode::SourceInvalid, error.to_string()))?;
    }
    Ok(files)
}

/// The table that `manifest` gives for a server in `server_dir`.
fn table_form(manifest: &BundleManifest, server_dir: &str) -> NativeForm {
    NativeForm::Bundled {
        runtime: manifest.runtime(),
        path: server_dir.to_owned(),
        entry: manifest.entry().to_string(),
        args: manifest.arguments().to_vec(),
        env: manifest
            .env()
            .iter()
            .map(|(name, value)| {
                let name = name
                    .parse()
                    .expect("the manifest's reader checked the name");
                (name, value.clone())
            })
            .collect(),
        inputs: manifest
            .inputs()
            .iter()
            .map(|(key, decl)| {
                let input = NativeInput {
                    description: decl.description.clone(),
                    required: decl.is_required,
                    secret: decl.is_secret,
                    default: decl.default.clone(),
                    choices: Vec::new(),
                    format: decl.format,
                };
                (key.clone(), input)
            })
            .collect(),
    }
}
