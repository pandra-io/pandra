//! Untrusted text, such as names, paths, and templates from a package, written into messages.
//!
//! Every message that shows text a package author or a user chose goes through [`Untrusted`] (or
//! [`Escaped`] for local paths), so that the text can neither control a terminal, start a line of
//! its own, reorder what follows it, nor make a message unbounded.

use std::fmt::{self, Write as _};

use icu_properties::props::{DefaultIgnorableCodePoint, GeneralCategory};
use icu_properties::{CodePointMapData, CodePointSetData};

/// The most links a message names; the error's field keeps them all.
const MAX_LINKS_SHOWN: usize = 10;

/// Untrusted link paths, showing at most ten followed by the count of any remaining paths.
pub struct LinkList<'a>(pub &'a [String]);

impl fmt::Debug for LinkList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for LinkList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, path) in self.0.iter().take(MAX_LINKS_SHOWN).enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}", Untrusted(path))?;
        }
        if self.0.len() > MAX_LINKS_SHOWN {
            write!(f, ", and {} more", self.0.len() - MAX_LINKS_SHOWN)?;
        }
        Ok(())
    }
}

/// The most characters of untrusted text a message shows; longer text is cut.
const MAX_SHOWN_CHARS: usize = 200;

/// Text from an untrusted source, written inert and bounded.
///
/// Control characters, format characters, default-ignorable characters, the line and paragraph
/// separators (U+2028 and U+2029), the backslash, and the double quote are written as
/// [`char::escape_debug`] writes them, such as `\u{1b}`, `\n`, `\u{202e}`, `\\`, and `\"`, and
/// every other character as it is. Escaping the backslash and the quote makes the output
/// injective: two different texts never display alike, and a text cannot close the quotes a
/// message puts around it. Text longer than 200 characters is cut after the 200th and followed
/// by a marker with its full length in bytes.
pub struct Untrusted<T>(pub T);

impl<T: fmt::Display> fmt::Display for Untrusted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.0.to_string();
        let mut chars = text.chars();
        write_escaped(f, chars.by_ref().take(MAX_SHOWN_CHARS))?;
        if chars.next().is_some() {
            write!(f, "...[{} bytes in all]", text.len())?;
        }
        Ok(())
    }
}

/// Text escaped as [`Untrusted`] escapes it but never cut: a local file system path, whose length
/// the operating system already bounds and whose end, which a cut would drop, names what failed,
/// or a cell of a listing, which a pipe gets whole and a terminal's table shortens itself.
pub struct Escaped<T>(pub T);

impl<T: fmt::Display> fmt::Display for Escaped<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_escaped(f, self.0.to_string().chars())
    }
}

/// A command line already quoted for a shell, such as `CommandLine::render` writes, escaped as
/// [`Escaped`] escapes text except for the backslash and the double quote: the shell's quoting
/// already keeps the arguments apart, and doubling the backslash of a quoted `'\''` would end the
/// quotes early. A control character is shown escaped, which a shell reads as other text but
/// never as syntax; [`ShownCommand`] shows a command line so that a shell reads it back.
pub struct ShellCommand<T>(pub T);

impl<T: fmt::Display> fmt::Display for ShellCommand<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.to_string().chars() {
            if shell_command_escapes(c) {
                write!(f, "{}", c.escape_debug())?;
            } else {
                f.write_char(c)?;
            }
        }
        Ok(())
    }
}

/// A command line as `CommandLine::render` writes it, shown so that it cannot act on the terminal
/// and still reads back as the same arguments: each run of characters that [`ShellCommand`] would
/// escape inside single quotes is written as its UTF-8 bytes in `$'\xHH'`, as bash's `printf %q`
/// writes it, which bash and zsh read back. The line `render` gives is kept as it is for a caller
/// that runs it through `sh`, which reads `$'...'` only since POSIX's 2024 edition.
pub struct ShownCommand<T>(pub T);

impl<T: fmt::Display> fmt::Display for ShownCommand<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = self.0.to_string();
        let mut shown = String::with_capacity(line.len());
        let mut quoted = false;
        // Where the text of the quotes opened last starts, so a run right after the opening quote
        // takes the quote back instead of leaving `''` before it.
        let mut opened = None;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if shell_command_escapes(c) {
                if !quoted {
                    let _ = write!(shown, "{}", c.escape_debug());
                    continue;
                }
                if opened == Some(shown.len()) {
                    shown.pop();
                } else {
                    shown.push('\'');
                }
                shown.push_str("$'");
                let mut next = Some(c);
                while let Some(c) = next {
                    let mut bytes = [0; 4];
                    for byte in c.encode_utf8(&mut bytes).bytes() {
                        let _ = write!(shown, "\\x{byte:02x}");
                    }
                    next = chars.next_if(|&c| shell_command_escapes(c));
                }
                shown.push('\'');
                if chars.next_if_eq(&'\'').is_some() {
                    quoted = false;
                } else {
                    shown.push('\'');
                    opened = Some(shown.len());
                }
                continue;
            }
            shown.push(c);
            match c {
                '\'' => {
                    quoted = !quoted;
                    opened = quoted.then_some(shown.len());
                }
                // `'\''` writes a quote outside the quotes, which opens none.
                '\\' if !quoted => {
                    if let Some(quote) = chars.next_if_eq(&'\'') {
                        shown.push(quote);
                    }
                }
                _ => {}
            }
        }
        f.write_str(&shown)
    }
}

/// Whether [`ShellCommand`] shows `c` escaped, so that a shell would read other text.
pub fn shell_command_escapes(c: char) -> bool {
    needs_escape(c) && !matches!(c, '\\' | '"')
}

/// Text from a harness's record of a conversation, escaped as [`Escaped`] escapes text except for
/// the newline, the tab, the backslash, and the double quote: a message keeps its lines and its
/// layout, and the log puts no quotes around it that a quote could close. A single emoji variation
/// selector (U+FE0E or U+FE0F) or joiner (U+200C or U+200D) whose neighbours are both written as
/// they are is kept too, so emoji such as `⚠️` and `👨‍💻` and Persian or Hindi words stay
/// readable; a run of them, which could hide data, is escaped. Never cut, since the log shows a
/// message whole.
pub struct LogText<T>(pub T);

impl<T: fmt::Display> fmt::Display for LogText<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let escaped = |c: char| needs_escape(c) && !matches!(c, '\n' | '\t' | '\\' | '"');
        let text = self.0.to_string();
        let mut chars = text.chars().peekable();
        let mut previous = None;
        while let Some(c) = chars.next() {
            // The four are themselves `escaped`, so the neighbour checks also escape a run of them.
            let kept = matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{200C}' | '\u{200D}')
                && !previous.is_some_and(escaped)
                && !chars.peek().copied().is_some_and(escaped);
            if escaped(c) && !kept {
                write!(f, "{}", c.escape_debug())?;
            } else {
                f.write_char(c)?;
            }
            previous = Some(c);
        }
        Ok(())
    }
}

/// `Debug` writes the same inert text as `Display`, so a stray `{:?}` cannot leak raw characters.
macro_rules! debug_as_display {
    ($($wrapper:ident),*) => {$(
        impl<T: fmt::Display> fmt::Debug for $wrapper<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }
    )*};
}

debug_as_display!(Untrusted, Escaped, ShellCommand, ShownCommand, LogText);

/// Writes `chars`, each that [`needs_escape`] as [`char::escape_debug`] writes it.
fn write_escaped(f: &mut fmt::Formatter<'_>, chars: impl Iterator<Item = char>) -> fmt::Result {
    for c in chars {
        if needs_escape(c) {
            write!(f, "{}", c.escape_debug())?;
        } else {
            f.write_char(c)?;
        }
    }
    Ok(())
}

/// Reports whether `c` would act on what shows it, or vanish in it, rather than be shown: a
/// control, format (general category Cf), or default-ignorable character, a line or paragraph separator, or one of the
/// two characters that would make the escaping ambiguous. The two Unicode properties come from the
/// data compiled into `icu_properties`, so they follow that crate's version, not the Unicode 16.0.0
/// that package paths pin.
pub fn needs_escape(c: char) -> bool {
    // No ASCII character is a format or default-ignorable code point, so the common case skips
    // the property lookups, which a long log line would make for each of its characters.
    if c.is_ascii() {
        return c.is_ascii_control() || matches!(c, '\\' | '"');
    }
    by_properties(c)
}

/// [`needs_escape`] for any character, through the Unicode property data.
fn by_properties(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\\' | '"')
        || GeneralCategory::Format == CodePointMapData::<GeneralCategory>::new().get(c)
        || CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ascii_character_needs_escape_as_its_properties_say() {
        for c in '\0'..='\u{7f}' {
            assert_eq!(needs_escape(c), by_properties(c), "{c:?}");
        }
    }

    #[test]
    fn a_shell_command_keeps_its_quoting() {
        // A package's input name with a quote, as `CommandLine::render` quotes it: the shell must
        // read it back as one argument, so the backslash of `'\''` stays single.
        let rendered = r#"pandra config mcp set x --value '--x'\'';echo INJECTED;'\''="V"'"#;
        assert_eq!(ShellCommand(rendered).to_string(), rendered);
        assert_eq!(ShellCommand("x '\u{1b}[2J'").to_string(), r"x '\u{1b}[2J'");
    }

    #[test]
    fn escapes_what_acts_on_a_terminal_and_cuts_long_text() {
        for (text, want) in [
            (r#"a\b "q""#, r#"a\\b \"q\""#),
            (
                "\u{34F}\u{115F}\u{180B}\u{3164}\u{FE0F}\u{FFA0}\u{E0100}",
                r"\u{34f}\u{115f}\u{180b}\u{3164}\u{fe0f}\u{ffa0}\u{e0100}",
            ),
            // Cf but not Default_Ignorable, so only the category lookup escapes it.
            ("\u{600}", r"\u{600}"),
            ("caf\u{E9}", "caf\u{E9}"),
            (
                "\u{1B}[2J\r\n\t\u{85}\u{202E}\u{2066}\u{200B}\u{2028}\u{2029}\u{E0041}",
                r"\u{1b}[2J\r\n\t\u{85}\u{202e}\u{2066}\u{200b}\u{2028}\u{2029}\u{e0041}",
            ),
        ] {
            assert_eq!(Untrusted(text).to_string(), want, "{text:?}");
        }
        let long = format!("{}\u{E9}", "a".repeat(200));
        assert_eq!(
            Untrusted(&long).to_string(),
            format!("{}...[202 bytes in all]", "a".repeat(200))
        );
        let limit = "a".repeat(200);
        assert_eq!(Untrusted(&limit).to_string(), limit);
        // A local path is escaped but kept whole, since its end names what failed.
        assert_eq!(
            Escaped(format!("{long}/\u{1B}.md")).to_string(),
            format!(r"{long}/\u{{1b}}.md")
        );
    }

    #[test]
    fn log_text_keeps_lines_tabs_and_quotes_and_escapes_the_rest() {
        for (text, want) in [
            ("a\n\tb \\ \"q\"", "a\n\tb \\ \"q\""),
            (
                "\u{1B}[31m\r\u{7F}\u{85}\u{202E}\u{2066}\u{200B}\u{2028}",
                r"\u{1b}[31m\r\u{7f}\u{85}\u{202e}\u{2066}\u{200b}\u{2028}",
            ),
            // A single variation selector or joiner between characters shown as they are stays.
            (
                "\u{26A0}\u{FE0F} \u{2603}\u{FE0E}",
                "\u{26A0}\u{FE0F} \u{2603}\u{FE0E}",
            ),
            ("\u{1F468}\u{200D}\u{1F4BB}", "\u{1F468}\u{200D}\u{1F4BB}"),
            (
                "\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}",
                "\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}",
            ),
            // A run of them could hide data, and one beside an escaped character is escaped too.
            ("\u{26A0}\u{FE0F}\u{FE0F}", "\u{26A0}\\u{fe0f}\\u{fe0f}"),
            ("a\u{200D}\u{200B}b", r"a\u{200d}\u{200b}b"),
            ("\u{1B}\u{200C}a", r"\u{1b}\u{200c}a"),
            // Only those four: the other variation selectors stay escaped when single.
            (
                "\u{26A0}\u{FE00} \u{26A0}\u{FE0D}",
                "\u{26A0}\\u{fe00} \u{26A0}\\u{fe0d}",
            ),
        ] {
            assert_eq!(LogText(text).to_string(), want, "{text:?}");
        }
        // Never cut: a message is shown whole.
        let long = "a".repeat(300);
        assert_eq!(LogText(&long).to_string(), long);
    }

    #[test]
    fn error_messages_show_package_text_inert_and_bounded() {
        use std::error::Error;

        use crate::archive::ArchiveError;
        use crate::layout::LayoutError;
        use crate::manifest::{FieldProblem, Manifest, ManifestError};
        use crate::mcp::input::InputProblem;
        use crate::mcp::method::BodyProblem;
        use crate::mcp::support::{RegistryType, Unsupported};
        use crate::mcp::template::{ExpandError, TemplateError};
        use crate::mcp::{McpError, RegistryEntryError};
        use crate::names::{NameError, NameKind};
        use crate::oci::OciError;
        use crate::package::PackageError;
        use crate::path::PackagePath;
        use crate::skill::SkillError;
        use crate::tree::TreeError;

        // A terminal title, a forged line, a right-to-left override, and a long tail.
        let hostile = format!("\u{1B}]0;t\u{7}\r\nfix: \u{202E}{}", "x".repeat(300));
        let text = || hostile.clone();
        let unknown_field = serde_json::json!({
            "$schema": crate::SCHEMA_0_1_0,
            "name": "a",
            hostile.clone(): 1
        });
        let shape = Manifest::from_bytes(&crate::jcs::to_canonical_vec(&unknown_field).unwrap())
            .expect_err("an unknown field");
        assert!(matches!(shape, ManifestError::Shape { .. }), "{shape:?}");
        // Errors that wrap another are checked along their whole source chain, which callers
        // print too.
        let errors: Vec<Box<dyn Error>> = vec![
            Box::new(PackagePath::try_new(&text()).expect_err("an invalid path")),
            Box::new(TreeError::CaseCollision {
                path: text(),
                existing: text(),
            }),
            Box::new(ArchiveError::EntryType {
                path: text(),
                typeflag: 0x1B,
            }),
            Box::new(PackageError::UnexpectedTopLevel { path: text() }),
            Box::new(PackageError::Skill {
                name: text(),
                source: SkillError::Yaml { reason: text() },
            }),
            Box::new(NameError {
                kind: NameKind::Agent,
                value: text(),
            }),
            Box::new(PackageError::Manifest(shape)),
            Box::new(ManifestError::Field {
                field: text(),
                problem: FieldProblem::License(text()),
            }),
            Box::new(McpError::Invalid {
                id: text().into(),
                problem: BodyProblem::Unsupported(Unsupported::Malformed(text())),
            }),
            Box::new(InputProblem::MalformedTemplate {
                text: text(),
                error: TemplateError::Unclosed { offset: 0 },
            }),
            Box::new(ExpandError::NotAChoice {
                name: text(),
                value: Some(text()),
            }),
            Box::new(PackageError::RegistryEntry {
                name: text(),
                source: RegistryEntryError::Name {
                    expected: text(),
                    actual: text(),
                },
            }),
            Box::new(OciError::Shape {
                path: text(),
                message: text(),
            }),
            Box::new(LayoutError::Tag { tag: text() }),
        ];
        let marker = format!("...[{} bytes in all]", hostile.len());
        let check = |message: String| {
            assert!(
                !message.chars().any(|c| c.is_control() || c == '\u{202E}'),
                "{message:?}"
            );
            assert!(
                message.contains(&marker) && !message.contains(&"x".repeat(201)),
                "{message:?}"
            );
        };
        // A reason a method cannot run is shown like an error but is not one.
        check(
            Unsupported::Identifier {
                registry_type: RegistryType::Npm,
                identifier: text(),
            }
            .to_string(),
        );
        for error in &errors {
            let mut next: Option<&dyn Error> = Some(error.as_ref());
            while let Some(error) = next {
                check(error.to_string());
                next = error.source();
            }
        }
    }
}
