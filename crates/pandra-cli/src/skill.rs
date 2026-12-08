//! `pandra skill`: the arguments, the request they make, and how the result is shown.

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use pandra_ops::fields_text;
use pandra_package::Escaped;
use pandra_protocol::{HarnessKind, SkillDocument};

use crate::args::Cli;
use crate::completion;
use crate::execute::execute;
use crate::output;
use crate::render::{Format, Style};

/// The arguments of `pandra skill`.
#[derive(Debug, Args)]
pub(crate) struct SkillArgs {
    /// Install the skill where this harness reads your skills: claude-code, codex, pi, or antigravity.
    #[arg(long, value_name = "NAME", conflicts_with = "dir", add = completion::harnesses())]
    pub(crate) harness: Option<HarnessKind>,

    /// Write the skill's files to DIR/pandra/.
    #[arg(long, value_name = "DIR")]
    pub(crate) dir: Option<PathBuf>,
}

/// `pandra skill`: printing needs no context, as `schema NAME`; only writing builds one.
pub(crate) fn skill(cli: &Cli, args: &SkillArgs) -> io::Result<ExitCode> {
    if let Some(harness) = args.harness {
        return execute(
            cli,
            |cx| pandra_ops::install_skill(cx, harness),
            render_skill_write,
        );
    }
    let Some(dir) = &args.dir else {
        // The bytes as embedded, with --json too: the skill is the document, as a schema is.
        return output::stdout_text(pandra_ops::SKILL_MD).map(|()| ExitCode::SUCCESS);
    };
    execute(
        cli,
        |cx| pandra_ops::write_skill(cx, dir),
        render_skill_write,
    )
}

/// Shows what `pandra skill --dir` or `--harness` did: whether it wrote anything, then `Directory:` and the files
/// written and left unchanged, relative to it, or the document with `--json`.
fn render_skill_write(style: Style, document: &SkillDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    let directory = Path::new(&document.directory);
    let (mut written, mut unchanged) = (Vec::new(), Vec::new());
    for file in &document.files {
        let path = Path::new(&file.path);
        let relative = Escaped(path.strip_prefix(directory).unwrap_or(path).display()).to_string();
        if file.written {
            written.push(relative);
        } else {
            unchanged.push(relative);
        }
    }
    let title = if written.is_empty() {
        "Pandra's skill is unchanged"
    } else {
        "Wrote Pandra's skill"
    };
    let mut rows = vec![("Directory:", Escaped(directory.display()).to_string())];
    for (label, files) in [("Written:", written), ("Unchanged:", unchanged)] {
        if !files.is_empty() {
            rows.push((label, files.join(", ")));
        }
    }
    output::stdout_text(&format!("{title}\n{}\n", fields_text(&rows)))
}
