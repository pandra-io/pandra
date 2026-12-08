//! A stand-in for fnox, `security`, `op`, and `bw`: installed under one of those names, it reads
//! `<name>.scenario.json` beside itself, appends what it received to `<name>.record.jsonl`, and
//! answers with the first answer whose arguments are a prefix of its own, after fnox's global
//! flags. It keeps no state and never sleeps, but reads standard input to its end first. A call
//! that finds no scenario is not recorded; without an answer it exits 97.

mod fake_program;

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::process::ExitCode;

use pandra_test_support::{RECORD_SUFFIX, SCENARIO_SUFFIX, ToolCall, ToolScenario};

/// The exit code when no answer matches.
const NO_ANSWER: u8 = 97;

fn main() -> ExitCode {
    match play() {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            let _ = writeln!(io::stderr(), "fake tool: {message}");
            ExitCode::from(NO_ANSWER)
        }
    }
}

fn play() -> Result<u8, String> {
    let exe = fake_program::executable()?;
    let argv = fake_program::arguments();
    let (rest, config_path) = strip_globals(argv.get(1..).unwrap_or_default());
    let mut stdin = Vec::new();
    io::stdin()
        .read_to_end(&mut stdin)
        .map_err(|e| format!("read standard input: {e}"))?;
    // The scenario first: a start without one, such as the fixture's warm-up run, records
    // nothing, so the test process's environment is never written beside the binary.
    let scenario: ToolScenario =
        fake_program::read_scenario(&fake_program::beside(&exe, SCENARIO_SUFFIX))?;
    let call = ToolCall {
        argv: argv.clone(),
        cwd: std::env::current_dir().map_err(|e| format!("find the working directory: {e}"))?,
        env: fake_program::environment(),
        stdin: String::from_utf8_lossy_owned(stdin),
        config: config_path.and_then(|path| fs::read_to_string(path).ok()),
        observed: scenario
            .observe
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok()),
    };
    fake_program::append_record(&fake_program::beside(&exe, RECORD_SUFFIX), &call, "write")?;

    let Some(answer) = scenario.answers.iter().find(|answer| {
        rest.starts_with(&answer.args)
            && answer
                .stdin_contains
                .as_ref()
                .is_none_or(|text| call.stdin.contains(text.as_str()))
    }) else {
        return Err(format!("no answer for {rest:?}"));
    };
    io::stdout()
        .write_all(answer.stdout.as_bytes())
        .and_then(|()| io::stderr().write_all(answer.stderr.as_bytes()))
        .map_err(|e| e.to_string())?;
    // Exit codes are 0 to 255 on Unix; the scenario's code is truncated as the shell would.
    Ok(answer.exit.to_le_bytes()[0])
}

/// The arguments after fnox's global flags `-c FILE`, `--non-interactive`, and `--no-daemon`, and
/// the file `-c` named.
fn strip_globals(args: &[String]) -> (&[String], Option<&str>) {
    let mut rest = args;
    let mut config = None;
    loop {
        match rest {
            [flag, file, tail @ ..] if flag == "-c" => {
                config = Some(file.as_str());
                rest = tail;
            }
            [flag, tail @ ..] if flag == "--non-interactive" || flag == "--no-daemon" => {
                rest = tail;
            }
            _ => return (rest, config),
        }
    }
}
