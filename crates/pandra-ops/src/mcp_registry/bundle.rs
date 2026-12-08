//! The steps that add an MCP Registry entry's MCP Bundle, which no runner runs, by downloading it
//! and converting it with `pandra add --mcp ./<file>.mcpb`.

use std::fs;
use std::io::ErrorKind;

use pandra_package::{ServerName, Untrusted};
use pandra_protocol::CommandLine;
use serde_json::Value;

use crate::remedy::add_command;
use crate::{Context, Remediation};

/// The file name the steps use when the URL's last segment is not a plain name, or names a file
/// that exists.
const FILE: &str = "FILE.mcpb";

/// The table name the steps use when a table holds the server already.
const OTHER_NAME: &str = "OTHER";

/// The table the converted bundle goes into.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Table<'a> {
    /// The one the command found free: `--name`, or the name it took from the registry name, so
    /// the bundle's manifest, which its publisher wrote, picks no table.
    Free(&'a ServerName),
    /// One the user chooses, since a table of the server's name holds another form.
    Taken,
}

/// The steps for the first package of registry type `mcpb` of the entry's `server` whose
/// identifier is an `https` URL: download it, print its SHA-256 to compare with the registry's
/// `fileSha256` when there is one, and convert it into `table`. None when the entry has no such
/// package.
pub(super) fn bundle_steps(cx: &Context, server: &Value, table: Table<'_>) -> Vec<Remediation> {
    let packages = server.get("packages").and_then(Value::as_array);
    let Some((url, package)) = packages.into_iter().flatten().find_map(|package| {
        let url = package.get("identifier").and_then(Value::as_str)?;
        // Another scheme, or a value curl would read as an option, gets no step.
        let is_bundle = package.get("registryType").and_then(Value::as_str) == Some("mcpb");
        (is_bundle && url.starts_with("https://")).then_some((url, package))
    }) else {
        return Vec::new();
    };
    // curl replaces a file of the name, so one that exists, or cannot be looked up, is left to
    // the user.
    let plain = plain_name(url).filter(|name| {
        let found = fs::symlink_metadata(cx.current_dir().join(name));
        matches!(found, Err(error) if error.kind() == ErrorKind::NotFound)
    });
    let file = plain.unwrap_or(FILE);
    // A placeholder is a name the user chooses.
    let needs_user = plain.is_none();
    let mut steps = vec![Remediation {
        command: CommandLine::new(["curl", "-fL", "--globoff", "-o", file, url]),
        needs_user,
        description: "download the server's MCP Bundle".to_owned(),
    }];
    if let Some(digest) = package.get("fileSha256").and_then(Value::as_str) {
        steps.push(Remediation {
            command: CommandLine::new(["shasum", "-a", "256", file]),
            needs_user,
            description: format!(
                "check that the SHA-256 it prints is the registry's, {}",
                Untrusted(digest)
            ),
        });
    }
    let path = format!("./{file}");
    let mut args = vec!["add", "--mcp", &path];
    let (name, description) = match table {
        Table::Free(name) => (name.as_str(), "convert it"),
        Table::Taken => (
            OTHER_NAME,
            "convert it into a table of a name no table holds",
        ),
    };
    args.extend(["--name", name]);
    steps.push(Remediation {
        command: add_command(cx, args),
        needs_user: needs_user || matches!(table, Table::Taken),
        description: description.to_owned(),
    });
    steps
}

/// The last segment of the path of the `https` URL `url`, before any query or fragment, when it
/// is a plain file name of an MCP Bundle: ASCII letters, digits, `.`, `_`, and `-`, starting with
/// a letter or a digit and ending in `.mcpb` in any letter case. None for a URL with no path.
fn plain_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    // The authority ends at the path's first `/`; without one there is no path.
    let (_, path) = rest.split_once('/')?;
    let name = path.rsplit('/').next()?;
    let is_plain = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && name.starts_with(|c: char| c.is_ascii_alphanumeric());
    let suffix = name.len().checked_sub(".mcpb".len())?;
    (is_plain && suffix > 0 && name[suffix..].eq_ignore_ascii_case(".mcpb")).then_some(name)
}
