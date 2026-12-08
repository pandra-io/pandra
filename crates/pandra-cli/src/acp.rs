//! `pandra run --acp`: the agent served to an editor over ACP on standard input and output.

use std::io;
use std::process::ExitCode;

use pandra_fs::EnvVars;
use pandra_ops::EndpointRequest;
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::context;
use crate::render;
use crate::signals::SignalMode;

/// Resolves the agent `request` names, then serves it until the client is gone or the endpoint
/// is interrupted; a package that cannot be resolved or is not approved fails before anything is
/// served, with the error on standard error.
pub(crate) fn serve_agent(
    cli: &Cli,
    runtime: &Runtime,
    env_vars: EnvVars,
    request: EndpointRequest,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let style = context::style(cli, &env_vars);
    let cx = match context::build_endpoint(cli, env_vars, signals) {
        Ok(cx) => cx,
        Err(error) => return render::error(style, &error),
    };
    let endpoint = match runtime.block_on(pandra_ops::resolve_endpoint(&cx, request)) {
        Ok(endpoint) => endpoint,
        Err(error) => return render::error(style, &error),
    };
    // `serve` returns once the output is flushed, or once its connection gave up on a client
    // that stopped reading; the runtime then ends without waiting for the read of the input.
    runtime.block_on(pandra_acp::serve(
        &cx,
        endpoint,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ));
    Ok(ExitCode::SUCCESS)
}
