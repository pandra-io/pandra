//! What `pandra init` writes: the name derived from a directory and the `pandra.toml` template.

use std::ffi::OsStr;

use pandra_package::AgentName;

use crate::PANDRA_TOML_SCHEMA_URL;

/// The most characters of an agent name.
const MAX_NAME_CHARS: usize = 64;

/// The text of a new `instructions.md`.
pub const INSTRUCTIONS_PLACEHOLDER: &str = "Describe what the agent does and how.\n";

/// Derives an agent name from a directory's name as `uv init` derives a project name:
/// lowercased, every run of characters outside `[a-z0-9]` replaced by `-`, `-` trimmed from both
/// ends, cut at 64 characters, and `-` trimmed from the end again. Returns `None` when nothing
/// remains.
pub fn derive_name(directory_name: &OsStr) -> Option<AgentName> {
    let mut name = String::new();
    for c in directory_name.to_string_lossy().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    let name = &name[..name.len().min(MAX_NAME_CHARS)];
    // The name is ASCII, so the cut cannot split a character.
    name.trim_end_matches('-').parse().ok()
}

/// The `pandra.toml` that `pandra init` writes for `name`.
pub fn init_template(name: &AgentName) -> String {
    format!(
        "#:schema {PANDRA_TOML_SCHEMA_URL}\nname = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"Add your description here\"\n\n[[instructions]]\npath = \"instructions.md\"\n"
    )
}

#[cfg(test)]
mod tests {
    use pandra_protocol::ReservedEnv;

    use super::*;

    #[test]
    fn derives_names() {
        let long = "a".repeat(70);
        let cut = format!("{}-b", "a".repeat(63));
        let rows: [(&str, Option<&str>); 11] = [
            ("My Agent", Some("my-agent")),
            ("Foo_Bar.baz", Some("foo-bar-baz")),
            ("--x--", Some("x")),
            ("Reviewer", Some("reviewer")),
            ("a--b", Some("a-b")),
            ("x86_64", Some("x86-64")),
            (&long, Some(&long[..64])),
            (&cut, Some(&cut[..63])),
            ("\u{65e5}\u{672c}\u{8a9e}", None),
            ("", None),
            ("caf\u{e9}", Some("caf")),
        ];
        for (input, want) in rows {
            let got = derive_name(OsStr::new(input));
            assert_eq!(got.as_ref().map(AgentName::as_str), want, "input {input:?}");
        }
    }

    #[test]
    fn template_is_a_valid_definition() {
        let name: AgentName = "reviewer".parse().expect("valid name");
        let template = init_template(&name);
        assert_eq!(
            template,
            "#:schema https://pandra.io/schemas/agent-definition/v0.schema.json\nname = \"reviewer\"\nversion = \"0.1.0\"\ndescription = \"Add your description here\"\n\n[[instructions]]\npath = \"instructions.md\"\n"
        );
        let definition = crate::Definition::parse(&template, &ReservedEnv::pandra())
            .expect("the template is valid");
        assert_eq!(definition.name(), &name);
    }
}
