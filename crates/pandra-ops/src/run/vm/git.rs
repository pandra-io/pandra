//! Git's configuration in the guest: the host's identity, the shared repositories as safe
//! directories, and for each token host a credential helper that prints the token's placeholder
//! and the rewrite of the host's SSH URLs to HTTPS.

use std::fmt::Write as _;
use std::path::Path;

use pandra_git::GitIdentity;
use pandra_guest::boot::GuestFile;

use super::tokens::GuestToken;

/// The guest's `/etc/gitconfig`, which replaces an image's own on every boot.
const GITCONFIG: &str = "/etc/gitconfig";

/// The guest's `/etc/gitconfig`: `[user]` with the keys of `identity` that are set and fit a
/// value, `[safe]` with each of `repositories` that is UTF-8, then for each host of each
/// token, tokens in name order and hosts in the configuration's, its credential helper and its
/// URL rewrites; empty when there is nothing to write, so the file of an earlier run never stays.
///
/// `repositories` are the shared directories whose owner Git checks, the workspace and a linked
/// worktree's Git directory: the guest sees the root of a share as root's, and Git refuses a
/// repository whose work tree or Git directory another user owns.
pub(crate) fn guest_gitconfig(
    identity: &GitIdentity,
    tokens: &[GuestToken],
    repositories: &[&Path],
) -> GuestFile {
    let mut text = String::new();
    let user: Vec<(&str, String)> = [("name", &identity.name), ("email", &identity.email)]
        .into_iter()
        .filter_map(|(key, value)| Some((key, quoted(value.as_deref()?)?)))
        .collect();
    if !user.is_empty() {
        text.push_str("[user]\n");
        for (key, value) in user {
            let _ = writeln!(text, "\t{key} = {value}");
        }
    }
    let safe: Vec<String> = repositories
        .iter()
        .filter_map(|path| quoted_path(path.to_str()?))
        .collect();
    if !safe.is_empty() {
        text.push_str("[safe]\n");
        for path in safe {
            let _ = writeln!(text, "\tdirectory = {path}");
        }
    }
    let mut ordered: Vec<&GuestToken> = tokens.iter().collect();
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    for token in ordered {
        // A placeholder is `pandra-ph-` and hexadecimal digits, safe in the shell's single
        // quotes and in Git's double quotes; a host is a name a token's rule allows.
        let placeholder = token.placeholder.as_str();
        for host in &token.hosts {
            let _ = write!(
                text,
                "[credential \"https://{host}\"]\n\thelper = \"!f() {{ test \\\"$1\\\" = get && printf 'username=x-access-token\\\\npassword=%s\\\\n' '{placeholder}'; }}; f\"\n[url \"https://{host}/\"]\n\tinsteadOf = \"git@{host}:\"\n\tinsteadOf = \"ssh://git@{host}/\"\n"
            );
        }
    }
    GuestFile {
        path: GITCONFIG.into(),
        mode: 0o644,
        contents: text,
    }
}

/// `path` as a double-quoted value of Git's configuration: a backslash, a double quote, a line
/// feed, and a tab escaped, and a carriage return as it is, which Git keeps inside quotes;
/// `None` for a NUL, which Git's files cannot hold.
fn quoted_path(path: &str) -> Option<String> {
    if path.contains('\0') {
        return None;
    }
    let mut text = String::with_capacity(path.len() + 2);
    text.push('"');
    for c in path.chars() {
        match c {
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            '\n' => text.push_str("\\n"),
            '\t' => text.push_str("\\t"),
            c => text.push(c),
        }
    }
    text.push('"');
    Some(text)
}

/// `value` as a double-quoted value of Git's configuration, a backslash and a double quote
/// escaped; `None` for a value with a line end or a NUL, which no quoting carries.
fn quoted(value: &str) -> Option<String> {
    if value.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[cfg(test)]
mod tests;
