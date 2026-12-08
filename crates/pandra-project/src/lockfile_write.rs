//! Writing `pandra.lock`: one canonical text per lockfile, so a write that changes nothing leaves
//! the bytes as they were.

use std::fmt::Write as _;

use pandra_package::Digest;

use crate::definition::Source;
use crate::lockfile::{
    LOCKFILE_VERSION, LockedInstructions, LockedPlugin, LockedPrompt, LockedSkill, Lockfile,
};
use crate::staleness::ref_entry;

impl Lockfile {
    /// Writes the lockfile's canonical text: `version` at [`LOCKFILE_VERSION`], whatever version
    /// it was read in, then `[base]` (the source keys,
    /// `revision`, and `digest`), then `[[plugin]]` sorted by name
    /// (keys `name`, `version`, the source keys, `ref`, `revision`, and `skills`, one inline table per
    /// skill with `name` and `digest`), `[[skill]]` sorted by name,
    /// `[[instructions]]` by index, `[prompt]`, and `[[mcp-server]]` by name;
    /// keys in the order name or index, `git` or `url`, `path`, `tag`, `branch`, or `rev`,
    /// `sha256`, `revision`, `digest`, and for MCP servers `name`, `registry`, `version`,
    /// `registry-url`, `digest`, `method`; TOML basic strings; one blank line between tables, and a
    /// final newline. A lockfile without entries is `version = 1` alone.
    pub fn to_text(&self) -> String {
        let mut text = format!("version = {LOCKFILE_VERSION}\n");
        if let Some(base) = &self.base {
            text.push_str("\n[base]\n");
            pinned(
                &mut text,
                &base.source,
                base.revision.as_deref(),
                &base.digest,
            );
        }
        let mut plugins: Vec<&LockedPlugin> = self.plugins.iter().collect();
        plugins.sort_by(|a, b| a.name.cmp(&b.name));
        for plugin in plugins {
            text.push_str("\n[[plugin]]\n");
            key(&mut text, "name", plugin.name.as_str());
            if let Some(version) = &plugin.version {
                key(&mut text, "version", version);
            }
            if let Some(digest) = &plugin.digest {
                key(&mut text, "digest", &digest.to_string());
            }
            source_keys(&mut text, &plugin.source);
            if let Some(git_ref) = &plugin.git_ref {
                key(&mut text, "ref", git_ref);
            }
            if let Some(revision) = &plugin.revision {
                key(&mut text, "revision", revision);
            }
            if plugin.skills.is_empty() {
                text.push_str("skills = []\n");
            } else {
                text.push_str("skills = [\n");
                // A skill name and a digest hold no character a TOML basic string escapes.
                for skill in &plugin.skills {
                    let _ = writeln!(
                        text,
                        "  {{ name = \"{}\", digest = \"{}\" }},",
                        skill.name, skill.digest
                    );
                }
                text.push_str("]\n");
            }
        }
        let mut skills: Vec<&LockedSkill> = self.skills.iter().collect();
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        for skill in skills {
            text.push_str("\n[[skill]]\n");
            key(&mut text, "name", skill.name.as_str());
            pinned(
                &mut text,
                &skill.source,
                skill.revision.as_deref(),
                &skill.digest,
            );
        }
        let mut instructions: Vec<&LockedInstructions> = self.instructions.iter().collect();
        instructions.sort_by_key(|entry| entry.index);
        for entry in instructions {
            let _ = write!(text, "\n[[instructions]]\nindex = {}\n", entry.index);
            pinned(
                &mut text,
                &entry.source,
                entry.revision.as_deref(),
                &entry.digest,
            );
        }
        if let Some(LockedPrompt {
            source,
            revision,
            digest,
            ..
        }) = &self.prompt
        {
            text.push_str("\n[prompt]\n");
            pinned(&mut text, source, revision.as_deref(), digest);
        }
        let mut servers: Vec<_> = self.mcp_servers.iter().collect();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        for server in servers {
            text.push_str("\n[[mcp-server]]\n");
            key(&mut text, "name", server.name.as_str());
            key(&mut text, "registry", &server.registry);
            key(&mut text, "version", &server.version);
            key(&mut text, "registry-url", &server.registry_url);
            key(&mut text, "digest", &server.digest.to_string());
            key(&mut text, "method", server.method.as_str());
        }
        text
    }
}

/// Writes an entry's source keys, `revision`, and `digest`.
pub(crate) fn pinned(text: &mut String, source: &Source, revision: Option<&str>, digest: &Digest) {
    source_keys(text, source);
    if let Some(revision) = revision {
        key(text, "revision", revision);
    }
    key(text, "digest", &digest.to_string());
}

/// Writes a source's keys: `path`, `oci`, or `git` or `url` with the keys that go with it.
pub(crate) fn source_keys(text: &mut String, source: &Source) {
    match source {
        Source::Local { path } => key(text, "path", path),
        Source::Git { url, path, git_ref } => {
            key(text, "git", url.as_written());
            if let Some(path) = path {
                key(text, "path", path);
            }
            if let Some(git_ref) = git_ref {
                let (name, value) = ref_entry(git_ref);
                key(text, name, value);
            }
        }
        Source::Https { url, path, sha256 } => {
            key(text, "url", url);
            if let Some(path) = path {
                key(text, "path", path);
            }
            if let Some(sha256) = sha256 {
                key(text, "sha256", sha256);
            }
        }
        Source::Oci { written, .. } => key(text, "oci", written),
    }
}

/// Writes `name = "value"` with `value` as a TOML basic string.
pub(crate) fn key(text: &mut String, name: &str, value: &str) {
    text.push_str(name);
    text.push_str(" = \"");
    for c in value.chars() {
        match c {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\n' => text.push_str("\\n"),
            '\t' => text.push_str("\\t"),
            '\r' => text.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(text, "\\u{:04X}", u32::from(c));
            }
            c => text.push(c),
        }
    }
    text.push_str("\"\n");
}
