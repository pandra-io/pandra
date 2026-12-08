//! Checking an MCP configuration against the server it configures: the server runs, the inputs
//! it names are declared, open, and of the right kind, its secrets are defined, and every
//! required input has a value.

use pandra_config::{Configuration, McpConfiguration, ValueSpec};
use pandra_package::{McpServer, ServerName, Untrusted};
use pandra_protocol::{ErrorCode, Issue, IssueCode};

use crate::agent::CodeCompared;
use crate::config::secret::define_secret_step;
use crate::run::mcp::{
    EffectiveError, PlannedExecution, PlannedServer, Secrecy, effective_server, planned_inputs,
    secrecy_problems, whole_header,
};
use crate::{Context, OpError};

/// Checks the configuration `name` against the package's server `server_name`: it gives a server
/// that can run, names only inputs that server declares and does not fix, gives secrets only to
/// secret inputs and literals only to the others, names only defined secrets, and supplies every
/// required input. Returns the server as runs will use it and its record, which compares a
/// bundled server's code as `code` says; a value the input does not take (a choice, a number, a
/// secret in an argument) is refused here too.
pub(crate) fn check_configuration(
    cx: &Context,
    server_name: &ServerName,
    package_server: &McpServer,
    name: &str,
    configuration: &McpConfiguration,
    config: Option<&Configuration>,
    code: CodeCompared,
) -> Result<(PlannedServer, pandra_config::AllowedServer), OpError> {
    let server = server_name.as_str();
    let effective = effective_server(package_server, Some(configuration))
        .map_err(|error| effective_error(server, error))?;
    let declared: Vec<String> = effective
        .inputs
        .keys()
        .map(|input| Untrusted(input).to_string())
        .collect();
    for input in configuration.inputs.keys() {
        let message = match effective.inputs.get(input) {
            None => format!(
                "MCP server \"{}\" does not declare input \"{}\"; it declares: {}",
                Untrusted(server),
                Untrusted(input),
                if declared.is_empty() {
                    "none".to_owned()
                } else {
                    declared.join(", ")
                }
            ),
            Some(decl) if decl.fixed.is_some() => format!(
                "MCP server \"{}\": its author fixes \"{}\"",
                Untrusted(server),
                Untrusted(input)
            ),
            Some(_) => continue,
        };
        return Err(OpError::new(ErrorCode::InputUnknown, message));
    }
    let specs = configuration
        .inputs
        .iter()
        .map(|(name, spec)| (name, &spec.value));
    if let Some(problem) = secrecy_problems(&effective.inputs, specs).first() {
        let (code, message) = match problem {
            Secrecy::NotSecret { input, secret } => (
                IssueCode::InputNotSecret,
                format!(
                    "MCP server \"{}\": input \"{}\" is not secret, so it cannot take the logical secret \"{}\"; give it with --value",
                    Untrusted(server),
                    Untrusted(input),
                    secret.as_str()
                ),
            ),
            Secrecy::Literal { input } => (
                IssueCode::InputInvalid,
                format!(
                    "\"{}\" is secret; give a logical secret with --secret",
                    Untrusted(input)
                ),
            ),
        };
        return Err(
            OpError::new(ErrorCode::UsageError, message.clone()).with_issues([Issue {
                code,
                message,
                details: None,
            }]),
        );
    }
    check_secrets_defined(cx, configuration, config)?;
    check_formats(&effective.execution, configuration)?;
    let missing: Vec<String> = effective
        .inputs
        .iter()
        .filter(|(input, decl)| {
            decl.is_required
                && decl.fixed.is_none()
                && decl.default.is_none()
                && !configuration.inputs.contains_key(*input)
        })
        .map(|(input, _)| Untrusted(input).to_string())
        .collect();
    if !missing.is_empty() {
        return Err(OpError::new(
            ErrorCode::InputUnknown,
            format!(
                "MCP server \"{}\" has required inputs without a value: {}",
                Untrusted(server),
                missing.join(", ")
            ),
        ));
    }
    let inputs = planned_inputs(&effective.inputs, Some((name, configuration)), config);
    effective
        .planned(server_name, package_server, inputs, name, code)
        .map_err(|error| {
            OpError::new(
                ErrorCode::ConfigurationInvalid,
                format!("MCP server \"{}\": {error}", Untrusted(server)),
            )
        })
}

/// Refuses a header template on an input that is not a whole header value of `execution`, which
/// nothing would apply.
fn check_formats(
    execution: &PlannedExecution,
    configuration: &McpConfiguration,
) -> Result<(), OpError> {
    for (input, spec) in &configuration.inputs {
        if let ValueSpec::Secret {
            format: Some(_), ..
        } = &spec.value
            && !whole_header(execution, input)
        {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!(
                    "--format applies to an input that is a whole header value, and \"{}\" is not one",
                    Untrusted(input)
                ),
            ));
        }
    }
    Ok(())
}

/// Refuses a logical secret the file does not define.
fn check_secrets_defined(
    cx: &Context,
    configuration: &McpConfiguration,
    config: Option<&Configuration>,
) -> Result<(), OpError> {
    for spec in configuration.inputs.values() {
        if let ValueSpec::Secret { name, .. } = &spec.value
            && config.and_then(|config| config.secret(name)).is_none()
        {
            return Err(OpError::new(
                ErrorCode::ConfigurationInvalid,
                format!("secret \"{}\" is not defined", name.as_str()),
            )
            .with_remediation(define_secret_step(cx, name)));
        }
    }
    Ok(())
}

/// The error of a configuration whose server cannot run.
fn effective_error(server: &str, error: EffectiveError) -> OpError {
    match error {
        EffectiveError::Unsupported { method, reasons } => OpError::new(
            ErrorCode::ConfigurationInvalid,
            format!(
                "MCP server \"{}\": its method {} cannot run: {}",
                Untrusted(server),
                Untrusted(&method),
                reasons.join("; ")
            ),
        ),
        EffectiveError::UnknownMethod { written, why } => {
            let message = format!(
                "MCP server \"{}\": method {} is not one it can use: {why}",
                Untrusted(server),
                Untrusted(&written)
            );
            OpError::new(ErrorCode::UsageError, message.clone()).with_issues([Issue {
                code: IssueCode::McpMethodUnknown,
                message,
                details: None,
            }])
        }
        EffectiveError::Replacement { reasons } => OpError::new(
            ErrorCode::ConfigurationInvalid,
            format!(
                "MCP server \"{}\": the replacement cannot run: {}",
                Untrusted(server),
                reasons.join("; ")
            ),
        ),
    }
}
