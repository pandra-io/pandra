//! `pandra __answer-tool --schema FILE --answer FILE`: the answer tool's MCP server, which a run
//! starts for a harness without structured answers of its own. It serves on standard input and
//! output until its input ends, and exits 1 with the reason on standard error when it cannot
//! read the schema or ends early.

use std::io::{self, Read as _, Write as _};
use std::path::Path;
use std::process::ExitCode;

use pandra_fs::{OpenMode, Opened, open_regular};
use pandra_mcp_server::answer::{AnswerToolLimits, serve_answer_tool};
use pandra_ops::{OUTPUT_SCHEMA_MAX, OutputSchema, parse_output_schema};
use pandra_package::Escaped;

/// Serves the answer tool for the schema at `schema`, recording calls in `answer`.
pub(crate) fn answer_tool(schema: &Path, answer: &Path) -> ExitCode {
    let served = read_schema(schema).and_then(|schema| {
        serve_answer_tool(
            schema,
            answer,
            AnswerToolLimits::RUN,
            io::stdin().lock(),
            io::stdout().lock(),
        )
        .map_err(|error| error.to_string())
    });
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // The exit code is the report when standard error cannot be written.
            let _ = writeln!(io::stderr(), "error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the schema at `path`, a regular file of at most 1 MiB, as `--output-schema` reads it.
fn read_schema(path: &Path) -> Result<OutputSchema, String> {
    let cannot = |why: &str| format!("the output schema {} {why}", Escaped(path.display()));
    let file = match open_regular(path, OpenMode::Read) {
        Ok(Opened::File(file)) => file,
        Ok(Opened::Missing) => return Err(cannot("does not exist")),
        Ok(Opened::NotRegular) => return Err(cannot("is not a regular file")),
        Err(error) => return Err(error.to_string()),
    };
    // One byte past the limit tells a file of exactly the limit from a larger one.
    let limit = u64::try_from(OUTPUT_SCHEMA_MAX + 1).expect("1 MiB fits in a u64");
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| cannot(&format!("cannot be read: {error}")))?;
    parse_output_schema(path, &bytes).map_err(|issue| issue.message)
}
