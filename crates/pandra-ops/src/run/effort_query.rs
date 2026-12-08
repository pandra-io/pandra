//! The query a run makes, before a launch whose harness cannot report its effort, for the effort
//! levels the model offers, so the launch asks for one the model has.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, symlink};
use std::path::Path;
use std::time::Duration;

use pandra_backend::{CaptureSpec, ExitStatus, FileLocations, capture_bounded};
use pandra_harness::{EffortLevels, EffortQuery};

use crate::Context;
use crate::run::prepare::PreparedRun;

/// How long the query may run before its process group is killed.
const QUERY_WAIT: Duration = Duration::from_secs(15);

/// The most bytes of the query's answer that are read; a longer answer is no answer.
const MAX_ANSWER: usize = 64 * 1024;

/// What the folder the query runs in adds to the name of the run's launch directory, beside it,
/// since the launch makes that directory itself.
const QUERY_SUFFIX: &str = ".effort-query";

/// The levels the harness offers for the run's model, from the adapter's query, run on the host
/// in `<launch dir>.effort-query`, made afresh and removed once the query ends, with the run's
/// environment `env` and the query's variables over it; `None` at once in a VM, with a target's
/// credential, or for an adapter with no query, and `None` when the query cannot run, does not
/// end within 15 seconds, exits with another status than 0, or prints more than 64 KiB, which
/// stops it at once, or what its parser refuses, so the effort never fails the run.
pub(crate) async fn levels(
    cx: &Context,
    prepared: &PreparedRun<'_>,
    locations: &FileLocations,
    mut env: Vec<(OsString, OsString)>,
) -> Option<EffortLevels> {
    let plan = prepared.plan;
    if plan.backend.vm().is_some() || plan.settings.credential.is_some() {
        return None;
    }
    let mut name = locations.run.file_name()?.to_owned();
    name.push(QUERY_SUFFIX);
    let dir = locations.run.with_file_name(name);
    let query = plan.harness.adapter.effort_query(
        &dir,
        &prepared.assets.home,
        cx.dirs().home(),
        plan.model.as_deref(),
        plan.interaction,
    )?;
    if make_folder(&dir, &query).is_err() {
        let _ = fs::remove_dir_all(&dir);
        return None;
    }
    for (name, value) in &query.env {
        env.retain(|(have, _)| have != name.as_str());
        env.push((name.into(), value.into()));
    }
    let spec = CaptureSpec {
        program: plan.harness.path.clone(),
        args: query.args,
        env,
        dir: Some(dir.clone()),
        timeout: wait(cx),
        max_output: MAX_ANSWER,
    };
    let captured = capture_bounded(&spec).await;
    let _ = fs::remove_dir_all(&dir);
    let captured = captured.ok()?;
    // An answer cut at the bound is no answer, even from a program that exited 0 before the
    // capture's signal reached it.
    if captured.status != ExitStatus::Code(0) || captured.overflowed {
        return None;
    }
    (query.parse)(&captured.stdout).ok()
}

/// Makes the query's folder `dir` afresh, with its files and links.
fn make_folder(dir: &Path, query: &EffortQuery) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::create_dir_all(dir)?;
    for (path, contents) in &query.files {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents)?;
    }
    for (path, target) in &query.links {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        symlink(target, path)?;
    }
    Ok(())
}

/// The query's time limit: 15 seconds, or what a test asked for.
fn wait(cx: &Context) -> Duration {
    #[cfg(feature = "failpoints")]
    if let Some(wait) = cx.effort_query_wait() {
        return wait;
    }
    let _ = cx;
    QUERY_WAIT
}
