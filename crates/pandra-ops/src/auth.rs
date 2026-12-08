//! `pandra auth`: Pandra's own registry logins, checked with the registry before they are stored,
//! and the mapping of registry errors that every registry operation shares, which names the
//! source of a refused login and never its value.

use pandra_fs::NetworkMode;
use pandra_http::HttpError;
use pandra_oci::{
    CREDENTIAL_LOCK, ConfigEntry, Credential, CredentialChain, CredentialError, CredentialKind,
    CredentialSource, DockerConfig, HostError, OciClientError, OwnCredentials, RegistryHost,
};
use pandra_package::{Escaped, OciError, ShownCommand, Untrusted};
use pandra_protocol::{
    AuthLoginDocument, AuthLogoutDocument, AuthStatusDocument, CommandLine, CredentialSourceKind,
    ErrorCode, Login, Logout, RegistryCredentialEntry, SCHEMA_VERSION,
};
use pandra_secrets::SecretValue;
use pandra_state::Store;
use serde_json::json;

use crate::config::home_path;
use crate::net::Net;
use crate::prompt::{Answer, Question, SecretAnswer, TextCheck};
use crate::{Context, Interaction, OpError, Remediation};

/// Where `auth login` takes the password from.
#[derive(Debug)]
pub enum PasswordInput {
    /// Asked for on the terminal, hidden.
    Prompt,
    /// Read from standard input by the caller, with its line ending.
    Stdin(SecretValue),
}

/// What `auth login` is asked for.
#[derive(Debug)]
pub struct LoginRequest {
    /// The registry host as typed.
    pub host: String,
    /// The user name given with `-u`.
    pub username: Option<String>,
    /// Where the password comes from.
    pub password: PasswordInput,
}

/// What `auth logout` is asked for.
#[derive(Debug, Clone)]
pub struct LogoutRequest {
    /// The registry host as typed.
    pub host: String,
}

/// Checks a login with the registry, then stores it in Pandra's own login file.
///
/// # Errors
///
/// `usage_error` for a host that is not a registry and for missing or empty input,
/// `offline_unavailable` with `--offline`, `registry_unauthorized` when the registry refuses the
/// login (nothing is stored), and the errors of reaching the registry and writing the file.
pub async fn auth_login(cx: &Context, request: LoginRequest) -> Result<AuthLoginDocument, OpError> {
    let host = registry_host(&request.host)?;
    if cx.network() == NetworkMode::Offline {
        return Err(OpError::new(
            ErrorCode::OfflineUnavailable,
            "`pandra auth login` checks the login with the registry, which --offline does not allow",
        ));
    }
    if matches!(request.password, PasswordInput::Stdin(_)) && request.username.is_none() {
        return Err(OpError::usage("--password-stdin needs -u USERNAME"));
    }
    let terminal = cx.interaction() == Interaction::Terminal;
    let username = match request.username {
        Some(username) => username,
        None if terminal => match cx.prompter().ask(&Question::Text {
            message: "Username".to_owned(),
            default: None,
            initial: String::new(),
            check: TextCheck::Any,
        })? {
            Answer::Text(username) => username,
            _ => return Err(OpError::new(ErrorCode::Interrupted, "nothing was stored")),
        },
        // Standard input holds no password either, or the check above refused the request.
        None => {
            return Err(OpError::usage(
                "give the username with -u USERNAME and the password on standard input with --password-stdin when standard input is not a terminal",
            ));
        }
    };
    let password = match request.password {
        PasswordInput::Stdin(secret) => {
            let text = secret.expose();
            let text = text
                .strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .unwrap_or(text);
            if text.is_empty() {
                return Err(OpError::usage("the password on standard input is empty"));
            }
            SecretValue::new(text.to_owned())
        }
        PasswordInput::Prompt if terminal => match cx.prompter().ask_secret("Password")? {
            SecretAnswer::Value(secret) => secret,
            SecretAnswer::Cancelled | SecretAnswer::Back => {
                return Err(OpError::new(ErrorCode::Interrupted, "nothing was stored"));
            }
        },
        PasswordInput::Prompt => {
            return Err(OpError::usage(
                "use --password-stdin when standard input is not a terminal",
            ));
        }
    };
    let net = Net::new(cx);
    let checked = net
        .registry()?
        .check_credential(
            &host,
            Credential {
                username: username.clone(),
                secret: password.duplicate(),
                kind: CredentialKind::Password,
                source: CredentialSource::PandraFile,
            },
        )
        .await;
    match checked {
        Ok(()) => {}
        Err(OciClientError::Unauthorized { .. } | OciClientError::Denied { .. }) => {
            return Err(OpError::new(
                ErrorCode::RegistryUnauthorized,
                format!(
                    "{} refused the credentials; nothing was stored",
                    Untrusted(host.as_str())
                ),
            ));
        }
        Err(error) => return Err(oci_error(cx, error, &host, host.as_str())),
    }
    let store = Store::open(cx.dirs())?;
    let mut locks = store.lock_dir()?;
    let lock = locks.named(CREDENTIAL_LOCK, || {}).await?;
    OwnCredentials::open(cx.dirs())
        .set(&lock, &host, &username, &password)
        .map_err(|error| credential_error(cx, error))?;
    Ok(AuthLoginDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        login: Login {
            host: host.as_str().to_owned(),
            username,
        },
        warnings: Vec::new(),
    })
}

/// Removes Pandra's own login for a registry, and says whether Docker's credentials for it still
/// apply. Nothing is revoked on the registry, and no helper runs.
///
/// # Errors
///
/// `usage_error` for a host that is not a registry, and the errors of reading Docker's
/// configuration and writing Pandra's login file.
pub async fn auth_logout(
    cx: &Context,
    request: LogoutRequest,
) -> Result<AuthLogoutDocument, OpError> {
    let host = registry_host(&request.host)?;
    // Docker's configuration is read first, so a damaged file refuses before anything changes.
    let docker = DockerConfig::load(cx.env_vars(), cx.dirs().home())
        .map_err(|error| credential_error(cx, error))?;
    let entry = match &docker {
        Some(docker) => docker
            .entry(&host)
            .map_err(|error| credential_error(cx, error))?,
        None => None,
    };
    let (docker_still_applies, docker_may_apply) = match entry {
        // A helper named for this host applies; `credsStore` may hold no login for it.
        Some(ConfigEntry::Helper { key, .. }) if key == pandra_oci::CREDS_STORE_KEY => {
            (false, true)
        }
        Some(ConfigEntry::Static(_) | ConfigEntry::Helper { .. }) => (true, false),
        None => (false, false),
    };
    let store = Store::open(cx.dirs())?;
    let mut locks = store.lock_dir()?;
    let lock = locks.named(CREDENTIAL_LOCK, || {}).await?;
    let removed = OwnCredentials::open(cx.dirs())
        .remove(&lock, &host)
        .map_err(|error| credential_error(cx, error))?;
    Ok(AuthLogoutDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        logout: Logout {
            host: host.as_str().to_owned(),
            removed,
            docker_still_applies,
            docker_may_apply,
        },
        warnings: Vec::new(),
    })
}

/// Lists the registries with a login and where each comes from, from the files alone: no helper
/// runs and no request is sent.
///
/// # Errors
///
/// A damaged login file or Docker configuration, naming the file.
pub async fn auth_status(cx: &Context) -> Result<AuthStatusDocument, OpError> {
    let described = credential_chain(cx)
        .describe()
        .map_err(|error| credential_error(cx, error))?;
    let registries = described
        .registries
        .into_iter()
        .filter_map(|login| {
            let (source, helper) = match login.source {
                CredentialSource::PandraFile => (CredentialSourceKind::PandraFile, None),
                CredentialSource::DockerHelper { helper, .. } => {
                    (CredentialSourceKind::DockerHelper, Some(helper))
                }
                CredentialSource::DockerAuths { .. } => (CredentialSourceKind::DockerAuths, None),
                CredentialSource::Anonymous => return None,
            };
            Some(RegistryCredentialEntry {
                host: login.host,
                source,
                helper,
                username: login.username,
            })
        })
        .collect();
    Ok(AuthStatusDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        registries,
        helpers_not_listed: described.helpers_not_listed,
        warnings: Vec::new(),
    })
}

/// The registry host `input` names for `auth`.
///
/// The message never repeats `input`, which may hold user information with a password.
pub(crate) fn registry_host(input: &str) -> Result<RegistryHost, OpError> {
    RegistryHost::parse(input).map_err(|error| match error {
        HostError::GitHost { .. } => OpError::usage(
            "Git credentials come from your Git and SSH setup; `pandra auth` manages registry logins only",
        ),
        HostError::NotAHost { .. } => OpError::usage(
            "not a registry host: give a host name with an optional port, such as ghcr.io or localhost:5000",
        ),
    })
}

/// Where the operation `cx` looks for registry credentials.
pub(crate) fn credential_chain(cx: &Context) -> CredentialChain<'_> {
    CredentialChain {
        env: cx.env_vars(),
        dirs: cx.dirs(),
        cancel: cx.cancel(),
    }
}

/// The error a registry operation on `host` reports for `error`; `subject` is the repository or
/// reference it was about, for the 403 and 404 messages.
pub(crate) fn oci_error(
    cx: &Context,
    error: OciClientError,
    host: &RegistryHost,
    subject: &str,
) -> OpError {
    let host_text = Untrusted(host.as_str()).to_string();
    let subject_text = Untrusted(subject).to_string();
    match error {
        OciClientError::Unauthorized { credential_source } => {
            unauthorized(cx, &credential_source, host)
        }
        OciClientError::Denied { credential_source } => {
            let (words, login) = match LoginSource::of(cx, &credential_source) {
                Some(source) => (source.words, source.tool.command("login", host)),
                None => ("anonymous access".to_owned(), pandra_auth("login", host)),
            };
            OpError::new(
                ErrorCode::RegistryDenied,
                format!("{words} cannot access {subject_text}"),
            )
            .with_remediation(step("To use an account that has access", login))
        }
        OciClientError::NotFound { credential_source } => {
            match LoginSource::of(cx, &credential_source) {
                None => OpError::new(
                    ErrorCode::RegistryNotFound,
                    format!("{subject_text} was not found, or it is private and needs a login"),
                )
                .with_remediation(step(
                    "If it is private, sign in",
                    pandra_auth("login", host),
                )),
                Some(source) => OpError::new(
                    ErrorCode::RegistryNotFound,
                    format!(
                        "{subject_text} was not found, or {} cannot see it",
                        source.words
                    ),
                )
                .with_remediation(step(
                    "To use an account that has access",
                    source.tool.command("login", host),
                )),
            }
        }
        OciClientError::Unreachable { reason } => OpError::new(
            ErrorCode::RegistryUnreachable,
            format!("{host_text} cannot be reached: {}", Untrusted(&reason)),
        ),
        OciClientError::Rejected { status, message } => OpError::new(
            ErrorCode::RegistryRejected,
            format!(
                "{host_text} rejected the request with HTTP status {status}: {}",
                Untrusted(&message)
            ),
        )
        .with_details(json!({ "status": status, "message": message })),
        OciClientError::NotAnAgentPackage { media_type } => OpError::new(
            ErrorCode::NotAnAgentPackage,
            format!(
                "{subject_text} is not an agent package: its media type is {}",
                Untrusted(&media_type)
            ),
        ),
        OciClientError::ImageUnsupported(problem) => OpError::new(
            ErrorCode::NotAnAgentPackage,
            format!("{subject_text} is not an agent package: {problem}"),
        ),
        OciClientError::Manifest(
            error @ OciError::Field {
                field: "artifactType" | "mediaType",
            },
        ) => OpError::new(
            ErrorCode::NotAnAgentPackage,
            format!("{subject_text} is not an agent package: {error}"),
        ),
        OciClientError::Manifest(error) => OpError::new(
            ErrorCode::PackageInvalid,
            format!("{subject_text} is not a valid package: {error}"),
        ),
        OciClientError::TooLarge { what, size, max } => OpError::new(
            ErrorCode::PackageTooLarge,
            format!("the {what} of {subject_text} is {size} bytes, more than the {max} allowed"),
        ),
        error @ (OciClientError::DigestMismatch { .. } | OciClientError::SizeMismatch { .. }) => {
            OpError::new(
                ErrorCode::PackageInvalid,
                format!("{subject_text} is not a valid package: {error}"),
            )
        }
        OciClientError::RealmInsecure { realm } => OpError::new(
            ErrorCode::RegistryUnreachable,
            format!(
                "{host_text} names a token service that is not https: {}",
                Untrusted(&realm)
            ),
        ),
        OciClientError::Credential(error) => credential_error(cx, error),
        OciClientError::Http(error) => http_error(&host_text, error),
        OciClientError::Offline => OpError::new(
            ErrorCode::OfflineUnavailable,
            format!("cannot reach {host_text} with --offline"),
        ),
        OciClientError::Cancelled => OpError::new(ErrorCode::Interrupted, "cancelled"),
    }
}

/// A 401: the login `source` was rejected, or there was none.
fn unauthorized(cx: &Context, source: &CredentialSource, host: &RegistryHost) -> OpError {
    let host_text = Untrusted(host.as_str());
    let Some(source) = LoginSource::of(cx, source) else {
        return OpError::new(
            ErrorCode::RegistryUnauthorized,
            format!("{host_text} requires a login, and Pandra has none for it"),
        )
        .with_remediation(step("To sign in", pandra_auth("login", host)));
    };
    let expired = match source.tool {
        LoginTool::Pandra => " (it may have expired or been revoked)",
        LoginTool::Docker => "",
    };
    // Removing the login is another way to the same fix, for a public package: a step after the
    // login would undo it, so the message names it.
    let logout = ShownCommand(source.tool.command("logout", host).render());
    OpError::new(
        ErrorCode::RegistryUnauthorized,
        format!(
            "{host_text} rejected {}{expired}; if the package is public, `{logout}` removes that login to pull it anonymously",
            source.words
        ),
    )
    .with_remediation(step("To sign in again", source.tool.command("login", host)))
}

/// A failure below HTTP: the operation's own codes for the network setup, and
/// `registry_unreachable` for a failed request.
fn http_error(host: &str, error: HttpError) -> OpError {
    match error {
        HttpError::Offline { .. }
        | HttpError::TrustStore { .. }
        | HttpError::Proxy { .. }
        | HttpError::Cancelled => OpError::from(error),
        error => {
            let detail = OpError::from(error).to_error_object().message;
            OpError::new(
                ErrorCode::RegistryUnreachable,
                format!("{host} cannot be reached: {detail}"),
            )
        }
    }
}

/// The error a credential source reports.
pub(crate) fn credential_error(cx: &Context, error: CredentialError) -> OpError {
    match error {
        CredentialError::HelperMissing { helper, file, key } => {
            let file = home_path(cx, &file);
            let helper = Untrusted(&helper).to_string();
            // The key as the file nests it: `credsStore`, or a host's entry of `credHelpers`.
            let key = if key == pandra_oci::CREDS_STORE_KEY {
                key
            } else {
                format!("credHelpers.\"{}\"", Untrusted(&key))
            };
            OpError::new(
                ErrorCode::CredentialHelperMissing,
                format!(
                    "credential helper {helper} is not installed ({key} in {file}); to stop using it instead, remove {key} from {file}"
                ),
            )
            .with_remediation(step(
                &format!("install {helper}"),
                CommandLine::new(Vec::<String>::new()),
            ))
        }
        CredentialError::HelperFailed {
            helper,
            status,
            stderr_tail,
        } => {
            let status = status.map_or_else(|| "a signal".to_owned(), |code| code.to_string());
            OpError::new(
                ErrorCode::CredentialHelperFailed,
                format!(
                    "credential helper {} failed (exit {status}): {}",
                    Untrusted(&helper),
                    Untrusted(&stderr_tail)
                ),
            )
        }
        CredentialError::HelperTimeout { helper } => OpError::new(
            ErrorCode::CredentialHelperFailed,
            format!(
                "credential helper {} did not answer within 30 s",
                Untrusted(&helper)
            ),
        ),
        CredentialError::ConfigInvalid { file, reason } => OpError::new(
            ErrorCode::IoError,
            format!(
                "cannot read {}: {}",
                home_path(cx, &file),
                Untrusted(&reason)
            ),
        ),
        CredentialError::Own { reason } => OpError::new(
            ErrorCode::IoError,
            format!("cannot use pandra's own credentials: {}", Escaped(&reason)),
        ),
        CredentialError::Cancelled => OpError::new(ErrorCode::Interrupted, "cancelled"),
    }
}

/// A login that a registry refused, as messages name it.
struct LoginSource {
    words: String,
    tool: LoginTool,
}

/// The tool whose commands sign in to or out of a source.
#[derive(Clone, Copy)]
enum LoginTool {
    Pandra,
    Docker,
}

impl LoginTool {
    fn command(self, verb: &str, host: &RegistryHost) -> CommandLine {
        match self {
            LoginTool::Pandra => pandra_auth(verb, host),
            LoginTool::Docker => CommandLine::new(["docker", verb, host.as_str()]),
        }
    }
}

impl LoginSource {
    /// `None` for anonymous access.
    fn of(cx: &Context, source: &CredentialSource) -> Option<LoginSource> {
        Some(match source {
            CredentialSource::PandraFile => LoginSource {
                words: "the login stored in Pandra".to_owned(),
                tool: LoginTool::Pandra,
            },
            CredentialSource::DockerHelper { helper, .. } => LoginSource {
                words: format!(
                    "the login from Docker's credential helper ({})",
                    Untrusted(helper)
                ),
                tool: LoginTool::Docker,
            },
            CredentialSource::DockerAuths { file } => LoginSource {
                words: format!(
                    "the login from Docker's configuration ({})",
                    home_path(cx, file)
                ),
                tool: LoginTool::Docker,
            },
            CredentialSource::Anonymous => return None,
        })
    }
}

/// `pandra auth <verb> <host>`.
/// A registry on a recognized Git host is named `oci://<host>`, as `auth` needs it.
fn pandra_auth(verb: &str, host: &RegistryHost) -> CommandLine {
    let arg = match RegistryHost::parse(host.as_str()) {
        Err(HostError::GitHost { .. }) => format!("oci://{}", host.as_str()),
        _ => host.as_str().to_owned(),
    };
    CommandLine::new(["pandra".to_owned(), "auth".to_owned(), verb.to_owned(), arg])
}

/// A step a user runs, described by its purpose.
fn step(purpose: &str, command: CommandLine) -> Remediation {
    Remediation {
        command,
        needs_user: true,
        description: purpose.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use pandra_test_support::{TempDir, hermetic_env};

    use super::*;
    use crate::testing::ContextBuilder;

    #[test]
    fn commands_for_a_registry_on_a_git_host_keep_oci() {
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let host = registry_host("oci://codeberg.org").expect("a registry on a Git host");

        let error = oci_error(
            &cx,
            OciClientError::Unauthorized {
                credential_source: CredentialSource::PandraFile,
            },
            &host,
            "codeberg.org/acme/x:1",
        );

        let commands: Vec<String> = error
            .to_error_object()
            .remediation
            .into_iter()
            .map(|step| step.command.unwrap_or_default())
            .collect();
        assert_eq!(commands, ["pandra auth login oci://codeberg.org"]);
    }
}
