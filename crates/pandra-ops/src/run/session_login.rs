//! The warning after a TUI run that a sign-in made inside it holds only for its session: the
//! harness kept the login in the session's home, which later runs do not reuse.

use std::path::Path;

use pandra_fs::{EnvVars, OpenMode, Opened, open_regular};
use pandra_harness::StoredFile;
use pandra_protocol::IssueCode;

use super::plan::RunPlan;
use super::stored_key::{read_bounded, read_stored_files};
use crate::Context;

/// Warns with `harness_login_in_session` when the session's home `home` holds a login that the
/// user's own files do not, on the host. A file that cannot be read, is past its bound, or is not
/// a regular file gives no warning, since the warning is advice after the run.
pub(crate) fn warn(cx: &Context, plan: &RunPlan, home: &Path) {
    if plan.backend.vm().is_some() {
        return;
    }
    let adapter = plan.harness.adapter;
    let Some(file) = adapter.session_login_file(home) else {
        return;
    };
    // The agent can write the session's home, so a link there is not followed, nor a FIFO
    // waited on.
    let Ok(Opened::File(opened)) = open_regular(&file.path, OpenMode::Read) else {
        return;
    };
    let Ok(StoredFile::Contents(session)) = read_bounded(opened, file.max_bytes) else {
        return;
    };
    // Every file that can hold the user's key, whatever login the shell has.
    let user_files = adapter.stored_key_files(cx.env_vars(), &EnvVars::default(), cx.dirs().home());
    let Ok(user) = read_stored_files(&user_files) else {
        return;
    };
    if !adapter.session_only_login(&session, &user) {
        return;
    }
    let steps = plan.login_steps.steps(
        adapter.sign_in().description,
        None,
        &plan.pinned.after_start(),
    );
    let message = format!(
        "the {} sign-in made in this session holds only for this session",
        adapter.display_name()
    );
    plan.login_steps
        .warn(cx, IssueCode::HarnessLoginInSession, message, &steps);
}
