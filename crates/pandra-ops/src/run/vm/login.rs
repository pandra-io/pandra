//! The host's login in a VM run: planned in the preflight from the adapter's description, its
//! token read on the host before the run begins and bound in the run's proxy behind a
//! placeholder, and read again when the provider rejects it, at most once per
//! [`REREAD_INTERVAL`]. Pandra never renews a login and never writes the host's store.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use pandra_backend::{CaptureSpec, ExitStatus, capture};
use pandra_config::RunSettings;
use pandra_fs::{CancelToken, find_program};
use pandra_harness::{Adapter, GuestLogin, GuestLoginInput, HostFile, LaunchArg, TokenSource};
use pandra_net::Destination;
use pandra_protocol::{ErrorCode, InteractionMode, Issue, IssueCode, fill_template};
use pandra_proxy::{Binding, Origin, Placeholder, ProxyPlan, StreamProxy};
use pandra_secrets::{SecretError, SecretValue, ValueSource};
use pandra_state::{HomeItem, SessionRecord};
use serde_json::json;

use crate::config::secret::secrets_for;
use crate::problems::{PinnedChange, PinnedStep, Problems, issue};
use crate::remedy::pandra_command;
use crate::run::login_steps::target_step;
use crate::run::plan::{PROMPT_PLACEHOLDER, RunPlan};
use crate::run::prepare::read_host_files;
use crate::run::vm::tokens::GuestToken;
use crate::session::session_selector;
use crate::{Context, OpError, Remediation};

/// How long the harness's command that prints its token may run.
pub(crate) const TOKEN_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// The most bytes of a token's source read: a host file, or the command's output.
pub(crate) const MAX_TOKEN_BYTES: usize = 64 * 1024;

/// The least time between the end of one read of the host's token and the start of the next
/// that a rejected request causes.
pub(crate) const REREAD_INTERVAL: Duration = Duration::from_secs(60);

/// The host's login the guest of a run of `settings` uses, by `adapter`'s description; `None`
/// with a target credential, or when the host has no login for `provider`. A login that cannot
/// be used in a VM, or a login file longer than the adapter reads, is the problem
/// `vm_login_unsupported`. Reads only host files, each bounded, and runs nothing.
///
/// # Errors
///
/// The errors of reading the host files.
pub(crate) fn plan_login(
    cx: &Context,
    adapter: &'static dyn Adapter,
    settings: &RunSettings,
    provider: Option<&str>,
    problems: &mut Problems,
) -> Result<Option<GuestLogin>, OpError> {
    if settings.credential.is_some() {
        return Ok(None);
    }
    let guest = guest_files(cx, adapter);
    let read_whole: Vec<&HostFile> = guest.iter().filter(|file| file.max_bytes > 0).collect();
    // A guest login file of 0 bytes is a fallback the token's read opens when it needs it, so
    // a fallback that cannot be read fails only a run that reads it.
    let reads: Vec<HostFile> = login_files(cx, adapter)
        .iter()
        .filter(|file| file.max_bytes > 0 || guest.iter().all(|own| own.id != file.id))
        // One byte past a whole file's bound tells a file that is longer than it.
        .map(|file| HostFile {
            max_bytes: if read_whole.iter().any(|whole| whole.id == file.id) {
                file.max_bytes.saturating_add(1)
            } else {
                file.max_bytes
            },
            ..file.clone()
        })
        .collect();
    let contents = read_host_files(&reads)?;
    for file in &read_whole {
        if contents
            .get(file.id)
            .is_some_and(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX) > file.max_bytes)
        {
            let name = file
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            add_unsupported(
                cx,
                adapter,
                settings,
                &format!("this computer's {name} is larger than Pandra reads"),
                problems,
            );
            return Ok(None);
        }
    }
    let input = GuestLoginInput {
        host_files: &contents,
        env: cx.env_vars(),
        provider,
    };
    match adapter.guest_login(&input) {
        Ok(login) => Ok(login),
        Err(unsupported) => {
            add_unsupported(cx, adapter, settings, unsupported.reason, problems);
            Ok(None)
        }
    }
}

/// The host files a guest login reads: the adapter's `host_files` with its
/// `guest_login_files` in place of those of the same ID.
fn login_files(cx: &Context, adapter: &dyn Adapter) -> Vec<HostFile> {
    let guest = guest_files(cx, adapter);
    let mut files: Vec<HostFile> = adapter
        .host_files(cx.env_vars(), cx.dirs().home())
        .into_iter()
        .filter(|file| guest.iter().all(|own| own.id != file.id))
        .collect();
    files.extend(guest);
    files
}

fn guest_files(cx: &Context, adapter: &dyn Adapter) -> Vec<HostFile> {
    adapter.guest_login_files(cx.env_vars(), cx.dirs().home())
}

/// Adds the problem `vm_login_unsupported` for `reason`, with the steps that give the run a
/// target with an API key: the target, then the run with it.
fn add_unsupported(
    cx: &Context,
    adapter: &dyn Adapter,
    settings: &RunSettings,
    reason: &str,
    problems: &mut Problems,
) {
    let harness = adapter.display_name();
    let issue = issue(
        IssueCode::VmLoginUnsupported,
        format!("the {harness} login cannot be used in a VM: {reason}"),
        json!({ "harness": adapter.kind().as_str() }),
    );
    let target = target_step(cx, adapter, settings);
    problems.add_with_pinned(
        issue,
        vec![target],
        vec![PinnedStep {
            change: PinnedChange::Target,
            needs_user: true,
            description: "run with that target".to_owned(),
        }],
    );
}

/// The destinations a login's tokens go to: the origin of each binding and token endpoint.
///
/// # Panics
///
/// When an origin does not parse, a bug of the adapter.
pub(crate) fn login_destinations(login: &GuestLogin) -> Vec<Destination> {
    login
        .bindings
        .iter()
        .map(|binding| binding.origin_url.as_str())
        .chain(
            login
                .local_endpoints
                .iter()
                .map(|endpoint| endpoint.origin_url.as_str()),
        )
        .map(|url| {
            let origin = Origin::from_url(url).expect("an adapter's login origin parses");
            format!("{}:{}", origin.host(), origin.port())
                .parse()
                .expect("an adapter's login origin is a destination")
        })
        .collect()
}

/// The host program of the harness a VM run's login is read with: the program on `PATH`, else
/// its bare name.
pub(crate) fn host_program(cx: &Context, adapter: &dyn Adapter) -> PathBuf {
    find_program(adapter.program_name(), cx.env_vars())
        .unwrap_or_else(|| PathBuf::from(adapter.program_name()))
}

/// The host's current token, and when it expires, if the login says.
pub(crate) struct CurrentToken {
    pub value: SecretValue,
    pub expires: Option<SystemTime>,
}

/// Shows no byte of the token.
impl fmt::Debug for CurrentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CurrentToken")
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

/// Reads the host's current token of `login`: the keychain item and else the host file, a host
/// file, or the output of `program` with the host's environment, parsed by the login's parser;
/// `None` when the store has no login.
///
/// # Errors
///
/// `vm_login_expired` saying whether the token could not be read or not parsed, without a byte
/// of what was read, and without steps, which the caller adds.
pub(crate) async fn read_token(
    cx: &Context,
    adapter: &dyn Adapter,
    login: &GuestLogin,
    program: &Path,
) -> Result<Option<CurrentToken>, OpError> {
    let harness = adapter.display_name();
    let unreadable = |cause: &str| {
        expired_error(
            adapter,
            format!("the {harness} login on this computer could not be read: {cause}"),
        )
    };
    let file = |id: &str| -> Result<Option<Vec<u8>>, OpError> {
        let Some(entry) = login_files(cx, adapter)
            .into_iter()
            .find(|file| file.id == id)
        else {
            return Ok(None);
        };
        // One byte past the bound tells a file that is longer than it, which is refused whole.
        let entry = HostFile {
            max_bytes: u64::try_from(MAX_TOKEN_BYTES + 1).unwrap_or(u64::MAX),
            ..entry
        };
        let mut read = read_host_files(std::slice::from_ref(&entry))
            .map_err(|error| unreadable(&error.to_string()))?;
        let bytes = read.remove(entry.id);
        if bytes
            .as_ref()
            .is_some_and(|bytes| bytes.len() > MAX_TOKEN_BYTES)
        {
            return Err(unreadable(&too_long()));
        }
        Ok(bytes)
    };
    let bytes = match &login.token {
        TokenSource::KeychainThenFile {
            service,
            account,
            file: id,
        } => {
            let source = ValueSource::Keychain {
                service: service.clone(),
                account: account.clone(),
            };
            match secrets_for(cx, None)?.resolve(&source).await {
                Ok(value) => Some(value.expose().as_bytes().to_vec()),
                Err(SecretError::Missing { .. }) => file(id)?,
                Err(error) => return Err(unreadable(&error.to_string())),
            }
        }
        TokenSource::HostFile(id) => file(id)?,
        TokenSource::Command { args } => Some(
            token_command(cx, program, args)
                .await
                .map_err(|cause| unreadable(&cause))?,
        ),
    };
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let token = (login.parse)(&bytes).map_err(|error| {
        expired_error(
            adapter,
            format!("the {harness} login on this computer could not be parsed: {error}"),
        )
    })?;
    let expires = token.expires;
    Ok(Some(CurrentToken {
        value: SecretValue::new(token.into_access()),
        expires,
    }))
}

/// The standard output of the harness's `program` on the host with `args` and the host's
/// environment, in the home.
///
/// # Errors
///
/// Why it gives no token: a program that is not absolute, one that cannot run or does not end
/// with 0, and output longer than [`MAX_TOKEN_BYTES`]; never a byte of the output.
async fn token_command(cx: &Context, program: &Path, args: &[String]) -> Result<Vec<u8>, String> {
    // Only a program found on an absolute entry of `PATH` runs: a bare name would be searched in
    // the relative entries too, such as the workspace the guest writes.
    if !program.is_absolute() {
        return Err(format!("{} is not on PATH", program.display()));
    }
    let spec = CaptureSpec {
        program: program.to_owned(),
        args: args.iter().map(Into::into).collect(),
        env: cx
            .env_vars()
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        // The home, never the workspace, so a relative entry of `PATH` that the program's own
        // lookups use, such as `env node`'s, finds nothing the guest wrote.
        dir: Some(cx.dirs().home().to_owned()),
        timeout: TOKEN_COMMAND_TIMEOUT,
        max_output: MAX_TOKEN_BYTES + 1,
    };
    let captured = capture(&spec).await.map_err(|error| error.to_string())?;
    match captured.status {
        ExitStatus::Code(0) => {}
        ExitStatus::Code(code) => {
            return Err(format!("{} exited with {code}", program.display()));
        }
        ExitStatus::Signal(signal) => {
            return Err(format!(
                "{} was killed by signal {signal}",
                program.display()
            ));
        }
    }
    if captured.stdout.len() > MAX_TOKEN_BYTES {
        return Err(too_long());
    }
    Ok(captured.stdout)
}

/// Why a token's source is refused when it is longer than [`MAX_TOKEN_BYTES`].
fn too_long() -> String {
    format!("it is longer than {MAX_TOKEN_BYTES} bytes")
}

/// A login with the token the preflight read.
#[derive(Debug)]
pub(crate) struct ReadyLogin {
    pub login: GuestLogin,
    pub token: CurrentToken,
}

/// Reads the host's token of `login` before the run begins; `None` when the store has no login,
/// so the guest's harness reports itself not logged in.
///
/// # Errors
///
/// `vm_login_expired` for a token whose known expiry has passed, and [`read_token`]'s errors,
/// without steps, which the caller adds.
pub(crate) async fn read_guest_login(
    cx: &Context,
    adapter: &'static dyn Adapter,
    login: GuestLogin,
    program: &Path,
) -> Result<Option<ReadyLogin>, OpError> {
    let Some(token) = read_token(cx, adapter, &login, program).await? else {
        return Ok(None);
    };
    if token.expires.is_some_and(|at| at <= cx.clock().now()) {
        return Err(has_expired(adapter));
    }
    Ok(Some(ReadyLogin { login, token }))
}

/// The `vm_login_expired` error of a token whose known expiry has passed.
fn has_expired(adapter: &dyn Adapter) -> OpError {
    expired_error(
        adapter,
        format!(
            "the {} login on this computer has expired",
            adapter.display_name()
        ),
    )
}

/// The `vm_login_expired` error with `message`, an issue of the same code, and no steps.
fn expired_error(adapter: &dyn Adapter, message: String) -> OpError {
    OpError::new(ErrorCode::VmLoginExpired, message.clone()).with_issue(Issue {
        code: IssueCode::VmLoginExpired,
        message,
        details: Some(json!({ "harness": adapter.kind().as_str() })),
    })
}

/// `error` with `steps`, the ways to sign in again and go on.
pub(crate) fn with_login_steps(error: OpError, steps: Vec<Remediation>) -> OpError {
    error.with_remediations(steps)
}

/// A login bound in a run's proxy: its placeholder, the login, and the bound token's expiry.
pub(crate) struct BoundLogin {
    pub placeholder: Placeholder,
    login: GuestLogin,
    value: SecretValue,
    expires: Option<SystemTime>,
}

/// Shows neither the login nor the token.
impl fmt::Debug for BoundLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundLogin").finish_non_exhaustive()
    }
}

/// Binds `ready`'s token in `plan`: at the first binding's origin with the login's prefix, at
/// every other binding's origin, and behind each token endpoint the login lists.
///
/// # Errors
///
/// The proxy's refusal of a binding, an internal error of the adapter's description.
pub(crate) fn bind_login(plan: &mut ProxyPlan, ready: ReadyLogin) -> Result<BoundLogin, OpError> {
    let ReadyLogin { login, token } = ready;
    let origin = |url: &str| Origin::from_url(url).map_err(OpError::from);
    let first = login.bindings.first().expect("a guest login has a binding");
    let placeholder = plan.add_prefixed(
        Binding {
            origin: origin(&first.origin_url)?,
            header: first.header.to_owned(),
            form: first.form,
            value: token.value.duplicate(),
        },
        login.prefix,
    )?;
    for binding in &login.bindings[1..] {
        plan.add_origin(&placeholder, origin(&binding.origin_url)?)?;
    }
    for endpoint in &login.local_endpoints {
        plan.answer_locally(endpoint.clone(), &placeholder)?;
    }
    Ok(BoundLogin {
        placeholder,
        login,
        value: token.value,
        expires: token.expires,
    })
}

/// Keeps a VM run's login current: reads the host's token again when the provider rejected a
/// request that carried it, one read at a time and none within [`REREAD_INTERVAL`] of the end of
/// the last, and stops the run when the token read has expired. A read that runs when it is
/// dropped ends within its own time limit.
pub(crate) struct LoginKeeper {
    keeper: Arc<Keeper>,
}

struct Keeper {
    cx: Context,
    adapter: &'static dyn Adapter,
    login: GuestLogin,
    placeholder: Placeholder,
    program: PathBuf,
    proxy: Weak<StreamProxy>,
    steps: Vec<Remediation>,
    state: Mutex<KeeperState>,
}

struct KeeperState {
    /// The value bound now.
    current: SecretValue,
    /// When the value bound now expires, when its login says.
    expires: Option<SystemTime>,
    /// Whether a read runs.
    reading: bool,
    /// When the last read ended; the preflight's does not count.
    last_read: Option<SystemTime>,
    /// The run's stop token, which an expiry cancels.
    stop: Option<CancelToken>,
    /// The error that stopped the run.
    error: Option<OpError>,
}

/// Shows nothing: the keeper holds the token.
impl fmt::Debug for LoginKeeper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginKeeper").finish_non_exhaustive()
    }
}

impl LoginKeeper {
    /// A keeper of `login`, bound in `proxy`, whose reads run `program`; `steps` are the steps
    /// of the error that stops the run after an expiry. Reads nothing.
    pub(crate) fn start(
        cx: &Context,
        adapter: &'static dyn Adapter,
        login: BoundLogin,
        program: &Path,
        proxy: &Arc<StreamProxy>,
        steps: Vec<Remediation>,
    ) -> LoginKeeper {
        let BoundLogin {
            placeholder,
            login,
            value,
            expires,
        } = login;
        LoginKeeper {
            keeper: Arc::new(Keeper {
                cx: cx.clone(),
                adapter,
                login,
                placeholder,
                program: program.to_owned(),
                proxy: Arc::downgrade(proxy),
                steps,
                state: Mutex::new(KeeperState {
                    current: value,
                    expires,
                    reading: false,
                    last_read: None,
                    stop: None,
                    error: None,
                }),
            }),
        }
    }

    /// A handle for the proxy's reports of requests rejected with `401`, which does not keep the
    /// keeper.
    pub(crate) fn handle(&self) -> KeeperHandle {
        KeeperHandle(Arc::downgrade(&self.keeper))
    }

    /// Cancels `stop`, the run's stop token, when the login expires.
    pub(crate) fn watch(&self, stop: CancelToken) {
        self.keeper.lock().stop = Some(stop);
    }

    /// The `vm_login_expired` error that stopped the run, if one did.
    pub(crate) fn take_error(&self) -> Option<OpError> {
        self.keeper.lock().error.take()
    }
}

/// A keeper as the proxy's reports reach it, without keeping it alive.
#[derive(Clone)]
pub(crate) struct KeeperHandle(Weak<Keeper>);

impl KeeperHandle {
    /// What the run's proxy reports of a request rejected with `401`, when the keeper still
    /// lives; another placeholder than the login's is ignored.
    pub(crate) fn rejected(&self, placeholder: &Placeholder) {
        if let Some(keeper) = self.0.upgrade() {
            Keeper::rejected(&keeper, placeholder);
        }
    }
}

impl fmt::Debug for KeeperHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeeperHandle").finish_non_exhaustive()
    }
}

impl Keeper {
    fn lock(&self) -> std::sync::MutexGuard<'_, KeeperState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a read, unless one runs or the last ended within the interval.
    fn rejected(keeper: &Arc<Keeper>, placeholder: &Placeholder) {
        if *placeholder != keeper.placeholder {
            return;
        }
        let mut state = keeper.lock();
        if state.reading || state.error.is_some() {
            return;
        }
        let now = keeper.cx.clock().now();
        let recent = state.last_read.is_some_and(|end| {
            now.duration_since(end)
                .map_or(true, |since| since < REREAD_INTERVAL)
        });
        if recent {
            return;
        }
        state.reading = true;
        let task = Arc::clone(keeper);
        // The read's future stays on one thread: a keychain read borrows stores that are not
        // shared between threads.
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let read = runtime.block_on(read_token(
                &task.cx,
                task.adapter,
                &task.login,
                &task.program,
            ));
            task.finish(read);
        });
    }

    /// Takes the result of a read: a token whose known expiry passed stops the run, another
    /// token replaces the bound one, and the same token changes nothing. A read that failed or
    /// found no login stops the run once the bound token's own expiry passed, since the host
    /// did not renew it, and else changes nothing.
    fn finish(&self, read: Result<Option<CurrentToken>, OpError>) {
        let now = self.cx.clock().now();
        let mut state = self.lock();
        state.reading = false;
        state.last_read = Some(now);
        let expired = |at: Option<SystemTime>| at.is_some_and(|at| at <= now);
        let token = match read {
            Ok(Some(token)) if !expired(token.expires) => token,
            Ok(Some(_)) => return self.stop(&mut state, has_expired(self.adapter)),
            Ok(None) if expired(state.expires) => {
                return self.stop(&mut state, has_expired(self.adapter));
            }
            Err(error) if expired(state.expires) => return self.stop(&mut state, error),
            Ok(None) | Err(_) => return,
        };
        if token.value.expose() == state.current.expose() {
            return;
        }
        let replaced = self
            .proxy
            .upgrade()
            .map(|proxy| proxy.replace(&self.placeholder, token.value.duplicate()));
        if matches!(replaced, Some(Ok(()))) {
            state.current = token.value;
            state.expires = token.expires;
        }
    }

    /// Stops the run with `error` and the steps that renew the login and go on.
    fn stop(&self, state: &mut KeeperState, error: OpError) {
        let error = with_login_steps(error, self.steps.clone());
        state.error = Some(error);
        if let Some(stop) = &state.stop {
            stop.cancel();
        }
    }
}

/// What a VM run binds in its proxy for the guest beyond the target's and the servers'
/// credentials: the host's login and the tokens for named hosts.
#[derive(Debug, Default)]
pub(crate) struct GuestCredentials {
    pub login: Option<BoundLogin>,
    pub tokens: Vec<GuestToken>,
}

/// Reads the host's token of `plan`'s VM login and binds it in `proxy_plan`, whatever
/// `secret-proxy` says: the login is always injected on the host. A host run, and a VM run
/// without a login, bind nothing.
///
/// # Errors
///
/// [`read_guest_login`]'s, with the step that renews the login and the run's own command after
/// it, which an ACP client, without a command line of its own, does not get.
pub(crate) async fn prepare_login(
    cx: &Context,
    plan: &RunPlan,
    proxy_plan: &mut ProxyPlan,
) -> Result<GuestCredentials, OpError> {
    let Some(vm) = plan.backend.vm() else {
        return Ok(GuestCredentials::default());
    };
    let Some(login) = vm.login.clone() else {
        return Ok(GuestCredentials::default());
    };
    let adapter = plan.harness.adapter;
    let ready = read_guest_login(cx, adapter, login, &vm.host_program)
        .await
        .map_err(|error| {
            let again = (plan.interaction != InteractionMode::Acp).then(|| Remediation {
                command: plan.pinned.command(),
                needs_user: false,
                description: plan.pinned.describe("run it again"),
            });
            let steps = plan
                .login_steps
                .steps(&sign_in_again(adapter), again, &plan.pinned);
            with_login_steps(error, steps)
        })?;
    Ok(GuestCredentials {
        login: ready
            .map(|ready| bind_login(proxy_plan, ready))
            .transpose()?,
        tokens: Vec::new(),
    })
}

/// What the step that signs in again on the host says to do.
pub(crate) fn sign_in_again(adapter: &dyn Adapter) -> String {
    format!(
        "sign in to {} again on this computer",
        adapter.display_name()
    )
}

/// The guest's variables that hold the login's placeholder.
pub(crate) fn login_env(login: &BoundLogin) -> Vec<(OsString, LaunchArg)> {
    let placeholder = login.placeholder.as_str();
    login
        .login
        .variables
        .iter()
        .map(|name| (OsString::from(name), LaunchArg::Text(placeholder.into())))
        .collect()
}

/// The login's files of the session's harness home, each filled with its placeholder.
pub(crate) fn login_home(login: &BoundLogin) -> Vec<HomeItem> {
    let placeholder = login.placeholder.as_str();
    login
        .login
        .home_files
        .iter()
        .map(|file| HomeItem::File {
            path: file.path.clone(),
            contents: fill_template(&file.template, placeholder).into_bytes(),
            mode: file.mode,
        })
        .collect()
}

/// The step that goes on with `session` once the user renewed the host's login.
pub(crate) fn resume_step(cx: &Context, session: &SessionRecord) -> Remediation {
    Remediation {
        command: pandra_command(
            cx,
            [
                "resume".to_owned(),
                session_selector(session),
                "--prompt".to_owned(),
                PROMPT_PLACEHOLDER.to_owned(),
            ],
        ),
        needs_user: false,
        description: "go on with the session, with a prompt to write".to_owned(),
    }
}

#[cfg(test)]
mod tests;
