//! The prompt of a run, composed from its parts: the package's prompt or `--prompt`
//! (which may be standard input, read by the CLI as bytes), then each `--prompt-append`.

use pandra_package::Package;
use pandra_protocol::{Issue, IssueCode, PromptSource};
use serde_json::json;

use super::PromptChoice;
use crate::limits::PROMPT_STDIN_MAX;

/// The package file that holds the prompt.
pub(super) const PROMPT_FILE: &str = "prompt.md";

/// What separates two parts of a prompt: one blank line.
const PART_SEPARATOR: &str = "\n\n";

/// The one message the parts of a prompt make: `base` (the package's prompt or `--prompt`) and
/// then each of `appends` in order. An empty part is dropped, each part loses its trailing line
/// breaks and nothing else, and the parts are joined with one blank line; `None` when nothing
/// is left to send.
pub(crate) fn compose_prompt(base: Option<&str>, appends: &[String]) -> Option<String> {
    let parts: Vec<&str> = base
        .into_iter()
        .chain(appends.iter().map(String::as_str))
        .map(|part| part.trim_end_matches(['\n', '\r']))
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(PART_SEPARATOR))
}

/// The base part of a run's prompt as `choice` names it: `packaged`, the package's prompt,
/// when the choice is the package's prompt; the text of `--prompt`; or the bytes the CLI read from
/// standard input, which must be UTF-8 and at most [`PROMPT_STDIN_MAX`] bytes
/// (`prompt_input_invalid` otherwise). `None` when the choice is the package's prompt and the
/// package has none.
pub(crate) fn read_prompt_choice(
    choice: &PromptChoice,
    packaged: Option<&str>,
) -> Result<Option<String>, Issue> {
    match choice {
        PromptChoice::Package => Ok(packaged.map(str::to_owned)),
        PromptChoice::Text(text) => Ok(Some(text.clone())),
        PromptChoice::Stdin(bytes) if bytes.len() > PROMPT_STDIN_MAX => Err(Issue {
            code: IssueCode::PromptInputInvalid,
            message: format!(
                "the prompt read from standard input is larger than the {} MiB allowed",
                PROMPT_STDIN_MAX / (1024 * 1024)
            ),
            details: Some(json!({ "max_bytes": PROMPT_STDIN_MAX })),
        }),
        PromptChoice::Stdin(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Ok(Some(text.to_owned())),
            Err(error) => Err(Issue {
                code: IssueCode::PromptInputInvalid,
                message: format!(
                    "the prompt read from standard input is not valid UTF-8 (at byte {})",
                    error.valid_up_to()
                ),
                details: Some(json!({ "valid_up_to": error.valid_up_to() })),
            }),
        },
    }
}

/// The bytes of `package`'s prompt; `None` when it has none.
pub(super) fn package_prompt(package: &Package) -> Option<&[u8]> {
    package
        .tree()
        .file(PROMPT_FILE)
        .map(pandra_package::File::contents)
}

/// Where the prompt of a run with `choice` comes from, read from the parts the run composes: a
/// base part that is empty once its trailing line breaks go sends nothing, so it is `None`.
/// Standard input, which a dry run never reads, stays `Stdin`.
pub(super) fn prompt_source(choice: &PromptChoice, package: &Package) -> PromptSource {
    let (base, source) = match choice {
        PromptChoice::Stdin(_) => return PromptSource::Stdin,
        PromptChoice::Text(text) => (text.as_bytes(), PromptSource::Text),
        PromptChoice::Package => (
            package_prompt(package).unwrap_or_default(),
            PromptSource::Package,
        ),
    };
    if base.iter().all(|byte| matches!(byte, b'\n' | b'\r')) {
        PromptSource::None
    } else {
        source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prompt a run sends for `choice`, `packaged`, and `appends`, as the preflight composes
    /// it, or the code of the issue that stops it.
    fn prompt_of(
        choice: &PromptChoice,
        packaged: Option<&str>,
        appends: &[&str],
    ) -> Result<Option<String>, IssueCode> {
        let appends: Vec<String> = appends.iter().map(|part| (*part).to_owned()).collect();
        let base = read_prompt_choice(choice, packaged).map_err(|issue| issue.code)?;
        Ok(compose_prompt(base.as_deref(), &appends))
    }

    /// A choice, the package's prompt, the appends, and the prompt they make.
    type Case<'a> = (
        PromptChoice,
        Option<&'a str>,
        &'a [&'a str],
        Result<Option<&'a str>, IssueCode>,
    );

    #[test]
    fn parts_compose_into_one_message() {
        let text = |text: &str| PromptChoice::Text(text.to_owned());
        let cases: Vec<Case<'_>> = vec![
            (
                text("Review.\n\n"),
                None,
                &["Focus on auth.\r\n"],
                Ok(Some("Review.\n\nFocus on auth.")),
            ),
            (text(""), None, &["X"], Ok(Some("X"))),
            (text(""), None, &[], Ok(None)),
            (
                PromptChoice::Package,
                None,
                &["a", "", "b\n"],
                Ok(Some("a\n\nb")),
            ),
            (text("  lead\n"), None, &[], Ok(Some("  lead"))),
            (PromptChoice::Package, Some("Hi.\n"), &[], Ok(Some("Hi."))),
            (text("Bye."), Some("Hi.\n"), &[], Ok(Some("Bye."))),
            (
                PromptChoice::Package,
                Some("Hi.\n"),
                &["More."],
                Ok(Some("Hi.\n\nMore.")),
            ),
            (
                PromptChoice::Stdin(b"\xff".to_vec()),
                None,
                &[],
                Err(IssueCode::PromptInputInvalid),
            ),
            (
                PromptChoice::Stdin(vec![b'a'; PROMPT_STDIN_MAX + 1]),
                None,
                &[],
                Err(IssueCode::PromptInputInvalid),
            ),
            (
                PromptChoice::Stdin(b"diff\n".to_vec()),
                None,
                &[],
                Ok(Some("diff")),
            ),
        ];
        for (choice, packaged, appends, expected) in cases {
            let short = match &choice {
                PromptChoice::Stdin(bytes) if bytes.len() > 16 => {
                    format!("Stdin({} bytes)", bytes.len())
                }
                other => format!("{other:?}"),
            };
            let found = prompt_of(&choice, packaged, appends);
            assert_eq!(
                found.as_ref().map(Option::as_deref).map_err(|code| *code),
                expected,
                "{short}, packaged {packaged:?}, appends {appends:?}"
            );
        }
    }
}
