//! How `pandra config path` and `pandra config validate` show the file they name.

use std::io;

use pandra_package::Escaped;
use pandra_protocol::ConfigFileDocument;

use crate::output;
use crate::render::{Shown, Style, json_or_warnings};

/// The path on standard output, for a script to read, also with `--quiet`.
pub(crate) fn render_path(style: Style, document: &ConfigFileDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&format!("{}\n", Escaped(&document.file)))
}

/// One line on standard error that names the file checked, and nothing with `--quiet`.
pub(crate) fn render_validate(style: Style, document: &ConfigFileDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        return Ok(());
    }
    let file = Escaped(&document.file);
    let line = if document.exists {
        format!("{file} is valid")
    } else {
        format!("{file} does not exist, so the defaults apply")
    };
    output::stderr_text(&format!("{line}\n"))
}
