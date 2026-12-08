//! `pandra serve mcp`: an MCP server on standard input and output whose tools list, run, resume,
//! message, wait for, read the logs of, and stop Pandra's runs; and [`answer`], the answer tool's
//! server, which a run starts for a harness without structured answers of its own.

pub mod answer;
mod command;
mod input;
mod results;
mod server;
mod tasks;
mod tools;

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use pandra_ops::Context;
use rmcp::ServiceExt as _;
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};

use command::{DRAIN, MAX_COMMANDS, STOP_GRACE, Slots};
use input::watch;
use server::{Revisions, Server};

/// How long the server waits, once its input has ended or a signal came, for `rmcp` to write the
/// answers of the calls in flight, which it gives 5 seconds, and to close its output; an output
/// the client no longer reads would hold it there.
const SHUTDOWN: Duration = Duration::from_secs(6);

/// What the server passes on to every command it runs.
#[derive(Debug, Clone, Default)]
pub struct ServeOptions {
    /// The global options the server was given that its commands repeat: `--config-file=FILE`,
    /// `--no-config`, `--offline`.
    pub global_args: Vec<OsString>,
}

/// Serves MCP on `input` and `output` until the input ends or `cx` is cancelled, then stops every
/// running command, and returns once the answers of the calls in flight are written, or 6 seconds
/// after that end when the client stopped reading them, and once every command has ended, which
/// takes at most 25 seconds more: the 15 seconds a stopped command has before SIGKILL, the 5 its
/// output may stay open after it ended, and 5 to spare.
pub async fn serve(
    cx: &Context,
    options: ServeOptions,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
) {
    let stop = cx.cancel().child();
    // `rmcp` reads a message of at most 16 MiB with its newline, and drops a longer one unanswered.
    let transport = AsyncRwTransport::new(watch(input, stop.clone()), output);
    let slots = Arc::new(Slots::new());
    let server = Server::new(cx.clone(), options, Arc::clone(&slots), stop.clone());
    let serving = async {
        let started = tokio::select! {
            started = Box::pin(Revisions(server).serve(transport)) => started,
            // Before a connection starts, a signal leaves nothing to answer.
            () = cx.cancel().cancelled() => return,
        };
        // An input that opens with no request a connection starts with leaves nothing to serve.
        let Ok(running) = started else {
            return;
        };
        let service = running.cancellation_token();
        let waiting = running.waiting();
        tokio::pin!(waiting);
        tokio::select! {
            _ = &mut waiting => return,
            // At the input's end `rmcp` stops by itself; a signal stops it.
            () = cx.cancel().cancelled() => service.cancel(),
        }
        let _ = waiting.await;
    };
    tokio::pin!(serving);
    tokio::select! {
        () = &mut serving => {}
        () = stop.cancelled() => {
            let _ = tokio::time::timeout(SHUTDOWN, serving).await;
        }
    }
    // `rmcp` neither waits for its handlers nor stops them, so the commands they run are stopped
    // here and waited for until every slot is free again: the runtime's end would kill a command
    // in the middle of its grace.
    stop.cancel();
    let _ = tokio::time::timeout(
        STOP_GRACE + DRAIN + Duration::from_secs(5),
        slots.take(MAX_COMMANDS),
    )
    .await;
}
