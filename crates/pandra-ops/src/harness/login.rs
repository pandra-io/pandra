//! `pandra harness login`: the harness's own sign-in, started on the user's terminal with the
//! installation a run would use, after every check and question.

use std::ffi::OsString;
use std::fs;

use pandra_backend::{ExitStatus, FileLocations, TerminalSession, process_spec};
use pandra_fs::{FsError, random_bytes, to_hex};
use pandra_harness::managed::Selected;
use pandra_harness::{
    FileRole, LaunchArg, LaunchDescription, SignIn, SignInMethod, SignInProvider, StdioMode,
};
use pandra_package::ShownCommand;
use pandra_protocol::{CommandLine, ErrorCode, Event, HarnessKind};

use crate::config::load::load;
use crate::harness::{adapter_for, configured_selection};
use crate::problems::Problems;
use crate::prompt::{self, Answer, Choice, PromptError, Question};
use crate::run::installation::{InstallConsent, downloads_of, install_pending, plan_harness};
use crate::run::{PlannedHarness, PreflightMode};
use crate::session::ancestry::is_nested;
use crate::{Context, Interaction, OpError};

/// What `pandra harness login` signs in to.
#[derive(Debug, Clone)]
pub struct HarnessLoginRequest {
    /// The harness.
    pub harness: HarnessKind,
    /// `--provider`, for a harness whose sign-in names a provider.
    pub provider: Option<String>,
    /// The arguments after `--`, added at the end of the sign-in's command.
    pub args: Vec<OsString>,
}

/// How the harness's sign-in ended: its exit code, or 128 plus the signal that ended it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessLoginOutcome {
    /// The exit code `pandra harness login` exits with.
    pub exit_code: u8,
}

/// Starts the sign-in of `request`'s harness on the terminal, with the installation a run would
/// use, and waits for it. Every check, the question of how to sign in, and the install offer of a
/// harness that is not installed come before the first process starts and the first file is
/// written.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` for `--provider` given to a harness
/// that takes none or left out for one that needs it; `configuration_invalid` for a pin no run
/// can use; `interrupted` when the question is cancelled; `preflight_failed` when no installation
/// can run, with the steps that install one; and `io_error` when the harness cannot be started
/// or waited for.
///
/// # Panics
///
/// Never: every harness has an adapter, and a harness plan without a problem has a harness.
pub async fn harness_login(
    cx: &Context,
    request: &HarnessLoginRequest,
) -> Result<HarnessLoginOutcome, OpError> {
    if is_nested(cx) {
        return Err(OpError::new(
            ErrorCode::NestedRefused,
            "a nested run cannot sign in to a harness; ask the user to run this command",
        ));
    }
    let kind = request.harness;
    let adapter = adapter_for(kind).expect("every harness has an adapter");
    let sign_in = adapter.sign_in();
    match (sign_in.provider, &request.provider) {
        (SignInProvider::Required, None) => {
            return Err(OpError::usage(format!(
                "`harness login {kind}` needs --provider PROVIDER"
            )));
        }
        (SignInProvider::None, Some(_)) => {
            return Err(OpError::usage(format!(
                "`harness login {kind}` takes no --provider"
            )));
        }
        _ => {}
    }
    let config = load(cx)?;
    let config = config.configuration();
    let selection = configured_selection(cx, adapter, config).map_err(|issue| {
        OpError::new(ErrorCode::ConfigurationInvalid, issue.message.clone()).with_issue(issue)
    })?;
    // Before the installation is planned, whose `--version` starts the program.
    let method = choose_method(cx, kind, &sign_in, request)?;
    let pinned = selection.pin_at.is_some();
    let on_path = match &selection.result {
        Ok(Selected::SearchPath { path }) => Some(path.clone()),
        _ => None,
    };
    let env = cx.env_vars().to_pairs();
    let plan = plan_harness(
        cx,
        adapter,
        selection,
        (downloads_of(config), InstallConsent::Ask),
        PreflightMode::Run,
        &env,
    )
    .await?;
    let subject = format!("the {kind} sign-in");
    let refused = |(issue, steps)| {
        let mut problems = Problems::default();
        problems.add(issue, steps);
        problems.into_error(&subject, Vec::new())
    };
    let harness = match (plan.harness, plan.problem, plan.pending) {
        (_, _, Some(pending)) => install_pending(cx, &pending).await?.map_err(refused)?,
        (Some(harness), None, None) => harness,
        (_, Some(problem), None) => return Err(refused(problem)),
        (None, None, None) => unreachable!("a harness plan has a harness or a problem"),
    };
    let reason = if pinned {
        "(pinned)"
    } else if on_path.as_ref() == Some(&harness.path) {
        "on PATH"
    } else {
        "(managed)"
    };
    let args: Vec<OsString> = sign_in
        .args
        .iter()
        .map(OsString::from)
        .chain(request.provider.iter().map(OsString::from))
        .chain(method.args.iter().map(OsString::from))
        .chain(request.args.iter().cloned())
        .collect();
    let shown = CommandLine::new(
        std::iter::once(harness.path.to_string_lossy().into_owned())
            .chain(args.iter().map(|arg| arg.to_string_lossy().into_owned())),
    );
    cx.emit(Event::Notice(vec![
        format!("Signing in with {kind} {} {reason}", harness.version),
        format!("  {}", ShownCommand(shown.render())),
    ]));
    cx.emit(Event::HarnessTakesTerminal);
    run_sign_in(cx, &harness, args).await
}

/// The way to sign in: the one the person picks on a terminal, else the default. Arguments after
/// `--` choose the way themselves, and a harness with one way leaves nothing to pick, so nothing is
/// asked then.
fn choose_method(
    cx: &Context,
    kind: HarnessKind,
    sign_in: &SignIn,
    request: &HarnessLoginRequest,
) -> Result<SignInMethod, OpError> {
    let default = sign_in.methods[0];
    if cx.interaction() != Interaction::Terminal
        || !request.args.is_empty()
        || sign_in.methods.len() == 1
    {
        return Ok(default);
    }
    let label = |method: &SignInMethod| match &request.provider {
        Some(provider) => format!("{provider} {}", method.label),
        None => method.label.to_owned(),
    };
    let question = Question::Select {
        message: format!("How do you sign in to {kind}?"),
        header: Vec::new(),
        choices: sign_in
            .methods
            .iter()
            .map(|method| Choice {
                cells: vec![label(method)],
            })
            .collect(),
        selection: prompt::Selection::One,
        cuttable: Vec::new(),
        checked: Vec::new(),
        kept: 0,
    };
    match cx.prompter().ask(&question) {
        Ok(Answer::Selected(picked)) => Ok(picked
            .first()
            .and_then(|index| sign_in.methods.get(*index))
            .copied()
            .unwrap_or(default)),
        Ok(Answer::Cancelled | Answer::Back) => Err(OpError::new(
            ErrorCode::Interrupted,
            "cancelled; nothing was started",
        )),
        Ok(_) | Err(PromptError::NotInteractive) => Ok(default),
        Err(error) => Err(error.into()),
    }
}

/// Runs `harness` with `args` on the terminal, as `config edit` runs the editor, with the user's
/// environment, the build's variables, and the sign-in's own over them, in the current directory;
/// how it ended.
async fn run_sign_in(
    cx: &Context,
    harness: &PlannedHarness,
    args: Vec<OsString>,
) -> Result<HarnessLoginOutcome, OpError> {
    let description = LaunchDescription {
        args: args.into_iter().map(LaunchArg::Text).collect(),
        env: Vec::new(),
        files: Vec::new(),
        cwd: FileRole::Workspace,
        home_updates: Vec::new(),
        sign_in: None,
        credential_variable: None,
    };
    // The launch makes a private directory of its own, which the sign-in does not use.
    let tmp = cx.dirs().data_dir().join("tmp");
    pandra_fs::create_private_dirs(&tmp).map_err(|source| {
        OpError::from(FsError::Io {
            operation: "create the directory",
            path: tmp.clone(),
            source,
        })
    })?;
    let run = tmp.join(format!("harness-login-{}", to_hex(&random_bytes::<8>()?)));
    let locations = FileLocations {
        generation: None,
        home: cx.current_dir().to_owned(),
        workspace: cx.current_dir().to_owned(),
        pandra_bin: cx.pandra_bin().to_owned(),
        run: run.clone(),
        socket: None,
    };
    let failed = |error: pandra_backend::BackendError| {
        OpError::new(
            ErrorCode::IoError,
            format!(
                "cannot start the {} sign-in: {error}",
                harness.adapter.kind()
            ),
        )
    };
    // `process_spec` starts the child with this environment alone, so the build's variables and
    // the sign-in's join it, the later of two values of a variable winning.
    let sign_in_env = harness.adapter.sign_in().env;
    let env = cx
        .env_vars()
        .to_pairs()
        .into_iter()
        .chain(
            harness
                .extra_env
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
        )
        .chain(
            sign_in_env
                .iter()
                .map(|&(name, value)| (name.into(), value.into())),
        )
        .collect();
    let spec = process_spec(
        &harness.path,
        &description,
        &locations,
        env,
        StdioMode::Terminal,
    )
    .map_err(failed)?;
    let started = TerminalSession::start(&spec);
    let exit = match started {
        Ok(mut process) => process.wait().await.map_err(failed),
        Err(error) => Err(failed(error)),
    };
    let _ = fs::remove_dir(&run);
    let exit_code = match exit?.status {
        ExitStatus::Code(code) => u8::try_from(code).unwrap_or(1),
        ExitStatus::Signal(signal) => u8::try_from(128 + signal).unwrap_or(1),
    };
    Ok(HarnessLoginOutcome { exit_code })
}

#[cfg(test)]
mod tests {
    use pandra_harness::HarnessVersion;
    use pandra_test_support::{HarnessFixture, Scenario, Step, TempDir, hermetic_env};

    use super::*;
    use crate::testing::ContextBuilder;

    // Below `harness_login`, since only a musl host plans a build with variables of its own.
    #[tokio::test]
    async fn the_builds_variables_reach_the_sign_in() {
        let temp = TempDir::new();
        let scenario = Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: vec![Step::Exit(0)],
        };
        let fake = HarnessFixture::install(temp.path(), &scenario);
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let harness = PlannedHarness::new(
            adapter_for(HarnessKind::ClaudeCode).expect("an adapter"),
            temp.path().join("claude"),
            HarnessVersion::new(2, 1, 285),
            vec![("USE_BUILTIN_RIPGREP".to_owned(), "0".to_owned())],
        );

        let args = vec![OsString::from("auth"), OsString::from("login")];
        run_sign_in(&cx, &harness, args).await.expect("signed in");

        let invocations = fake.invocations();
        let start = invocations.last().expect("the sign-in");
        assert_eq!(
            start.env.get("USE_BUILTIN_RIPGREP").map(String::as_str),
            Some("0")
        );
    }
}
