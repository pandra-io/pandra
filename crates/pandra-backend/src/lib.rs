//! Where a harness runs: the process backend's pieces, the environment that reaches the harness
//! and the agents it runs, the launch of the harness, on pipes, on the terminal, or as a server on
//! pipes with its client on the terminal, and the stop of one a dead Pandra left, the bounded
//! capture of a program's output, and the run of a bash script or of a program.

mod attach;
mod bridge;
mod capture;
mod env;
mod json;
mod launch;
mod script;
mod ssh;
mod terminal;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    attach::launch_attached,
    bridge::{bind_bridge, serve_bridge},
    capture::{CaptureSpec, Captured, Until, capture, capture_bounded, capture_until},
    env::{EnvPlan, Nested, RunAgent, child_env},
    json::apply_json_keys,
    launch::{
        BackendError, ExitInfo, ExitStatus, FileLocations, HarnessProcess, Leftover, ProcessSpec,
        StopSignal, launch, process_spec, process_start_time, stop_leftover,
    },
    script::{
        MAX_LINE_BYTES, ProgramRun, ProgramSpec, ScriptEnd, ScriptRun, ScriptSpec, StderrTo,
        line_cut, run_program, run_script,
    },
    ssh::{
        Forward, GuestChannel, GuestSide, NC_PROGRAM, SSH_KEYGEN_PROGRAM, SSH_MESSAGE_BYTES,
        SSH_PROGRAM,
    },
    terminal::TerminalSession,
};
