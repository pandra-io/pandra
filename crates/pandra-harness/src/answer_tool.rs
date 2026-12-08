//! Pandra's answer tool: the MCP server a run adds for a harness without structured answers of
//! its own, whose one tool takes the final answer, and the instruction that tells the agent to
//! call it.

use pandra_package::ServerName;
use pandra_protocol::RunId;

/// What the name of a run's answer server starts with; a package's server cannot take a name
/// that starts with `pandra-answer` or `pandra_answer`.
pub const ANSWER_SERVER_PREFIX: &str = "pandra-answer-";

/// The answer server's one tool.
pub const ANSWER_TOOL: &str = "submit";

/// How many characters of the run's ID the answer server's name holds.
const RUN_ID_CHARS: usize = 8;

/// The name of the answer server of the run `run`: [`ANSWER_SERVER_PREFIX`] and the first 8
/// characters of its ID, so a resume, a new run, names a server of its own, and a workspace's
/// server, written before the run, cannot know it.
pub fn answer_server_name(run: &RunId) -> String {
    let id = run.to_string();
    format!("{ANSWER_SERVER_PREFIX}{}", &id[..RUN_ID_CHARS])
}

/// The instruction a launch gives the agent with the run's answer server `server`, wherever the
/// harness takes the launch's own instructions: it names the server whole, so no other server
/// whose name shares the prefix is taken for it.
pub fn answer_instruction(server: &ServerName) -> String {
    format!(
        "When your work is done, call the `{ANSWER_TOOL}` tool of the `{server}` MCP server once, with your final answer as its arguments. Do not write the answer as text."
    )
}
