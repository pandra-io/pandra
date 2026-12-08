//! `pandra schema`: the arguments, the requests they make, and how the results are shown.

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use pandra_fs::EnvVars;
use pandra_ops::fields_text;
use pandra_package::Escaped;
use pandra_protocol::SchemaListDocument;

use crate::args::Cli;
use crate::completion;
use crate::execute::execute;
use crate::render::{self, Format, Style, lines};
use crate::{context, output};

/// The arguments of `pandra schema`.
#[derive(Debug, Args)]
pub(crate) struct SchemaArgs {
    /// The schema to print, such as `config`; without it, the names are listed.
    #[arg(value_name = "NAME", add = completion::schemas())]
    pub(crate) name: Option<String>,

    /// Write every schema into DIR as `<name>.schema.json`, creating DIR.
    #[arg(long, value_name = "DIR", conflicts_with = "name")]
    pub(crate) dir: Option<PathBuf>,
}

/// `pandra schema`: listing and printing need no context, as `version`; only writing builds one.
pub(crate) fn schema(cli: &Cli, args: &SchemaArgs) -> io::Result<ExitCode> {
    if let Some(dir) = &args.dir {
        return execute(
            cli,
            |cx| pandra_ops::schema_write(cx, dir),
            |style, ()| render_schema_write(style, dir, &pandra_ops::schema_list()),
        );
    }
    let Some(name) = &args.name else {
        return render_schema_list(cli.format(), &pandra_ops::schema_list())
            .map(|()| ExitCode::SUCCESS);
    };
    match pandra_ops::schema_json(name) {
        // The bytes as embedded, in both formats: they are JSON already, and re-serializing them
        // would change them.
        Ok(json) => output::stdout_text(json).map(|()| ExitCode::SUCCESS),
        Err(error) => {
            let env_vars = EnvVars::from_vars(env::vars_os());
            render::error(context::style(cli, &env_vars), &error)
        }
    }
}

/// Shows `pandra schema`'s list: one name per line, or the document with `--json`.
pub(crate) fn render_schema_list(format: Format, document: &SchemaListDocument) -> io::Result<()> {
    match format {
        Format::Json => output::stdout_json(document),
        Format::Text => output::stdout_text(&lines(
            document.schemas.iter().map(|entry| entry.name.clone()),
        )),
    }
}

/// Shows what `pandra schema --dir` wrote: the count, then `Directory:` as typed, or the list
/// document with `--json`.
pub(crate) fn render_schema_write(
    style: Style,
    dir: &Path,
    document: &SchemaListDocument,
) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&format!(
        "Wrote {} schemas\n{}\n",
        document.schemas.len(),
        fields_text(&[("Directory:", Escaped(dir.display()).to_string())])
    ))
}
