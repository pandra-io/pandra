//! The effective server an agent's MCP configuration gives: the packaged server with the method
//! the configuration names, or the server that replaces it, and the inputs of a packaged method,
//! which a check of many saved configurations reads without the server's view.

use std::collections::BTreeMap;

use pandra_config::{McpConfiguration, Replacement, ServerChange, ValueSpec};
use pandra_mcp::{
    CommandServer, MethodChoice, NativeForm, NativeInput, NativeServer, choose_method,
    compile_native,
};
use pandra_package::{
    Execution, InputDecl, InputFormat, McpServer, Method, MethodId, ServerIdentity, Support,
    Untrusted, check_bundle_fixed_arguments, check_fixed_arguments,
};

use super::{EffectiveServer, PlannedExecution};

/// Why an MCP configuration does not give a server that can run.
#[derive(Debug, Clone)]
pub(crate) enum EffectiveError {
    /// The method cannot run, for these reasons.
    Unsupported {
        method: String,
        reasons: Vec<String>,
    },
    /// The configuration's `method` names no method of the server, or several.
    UnknownMethod { written: String, why: String },
    /// The replacement does not compile, for these reasons.
    Replacement { reasons: Vec<String> },
}

/// The server `configuration` makes of `package_server`: a replacement compiled as the package's
/// own forms are, keeping the package's `required`; a method switch through the short forms; or
/// the package's default method.
///
/// # Errors
///
/// The [`EffectiveError`] that says why the result cannot run.
pub(crate) fn effective_server(
    package_server: &McpServer,
    configuration: Option<&McpConfiguration>,
) -> Result<EffectiveServer, EffectiveError> {
    let change = configuration.and_then(|configuration| configuration.change.as_ref());
    match change.map(|change| &change.value) {
        Some(ServerChange::Replace(replacement)) => {
            replaced_server(package_server, replacement, configuration)
        }
        Some(ServerChange::Method(written)) => {
            let id = chosen_method(package_server, written)?;
            method_server(package_server, Some(&id))
        }
        None => method_server(package_server, None),
    }
}

/// The method of `server` that a configuration names as `written`, a full ID or a short form.
fn chosen_method(server: &McpServer, written: &str) -> Result<MethodId, EffectiveError> {
    choose_method(server, Some(written)).map_err(|choice| match choice {
        MethodChoice::Unknown { supported, .. } => EffectiveError::UnknownMethod {
            written: written.to_owned(),
            why: format!("the server has {}", id_list(&supported)),
        },
        MethodChoice::Ambiguous { matching, .. } => EffectiveError::UnknownMethod {
            written: written.to_owned(),
            why: format!("it names several methods: {}", id_list(&matching)),
        },
        MethodChoice::Unsupported { method, reasons } => EffectiveError::Unsupported {
            method: method.to_string(),
            reasons: reasons.iter().map(ToString::to_string).collect(),
        },
        MethodChoice::Required { .. } | MethodChoice::NoneSupported { .. } => {
            EffectiveError::UnknownMethod {
                written: written.to_owned(),
                why: "no method of the server can run".to_owned(),
            }
        }
    })
}

/// The inputs of the packaged method of `server` a configuration names as `written`, or of its
/// default, once the checks [`effective_server`] makes on that method pass; without the server's
/// view it builds, so that a check of many configurations copies no server.
pub(crate) fn packaged_inputs(
    server: &McpServer,
    written: Option<&str>,
) -> Result<BTreeMap<String, InputDecl>, EffectiveError> {
    let id = written
        .map(|written| chosen_method(server, written))
        .transpose()?;
    let (_, support, _) = checked_method(server, id.as_ref())?;
    Ok(support.inputs().clone())
}

/// The method `id` of `server`, or its default, with its execution and inputs.
fn method_server(
    server: &McpServer,
    id: Option<&MethodId>,
) -> Result<EffectiveServer, EffectiveError> {
    let (method, support, execution) = checked_method(server, id)?;
    Ok(EffectiveServer {
        execution: PlannedExecution::Method(execution),
        method: method.id.clone(),
        inputs: support.inputs().clone(),
        server_identity: ServerIdentity::of(method),
        replaced: false,
        shown: Some(server.clone()),
    })
}

/// The method `id` of `server`, or its default, with its support and its execution, once the
/// checks a run makes on it pass.
fn checked_method<'a>(
    server: &'a McpServer,
    id: Option<&MethodId>,
) -> Result<(&'a Method, Support, Execution), EffectiveError> {
    let method = server
        .select(id)
        .map_err(|error| EffectiveError::Unsupported {
            method: id.map_or_else(|| server.default.to_string(), ToString::to_string),
            reasons: vec![error.to_string()],
        })?;
    let support = server.support_of(method);
    let Some(execution) = support.execution().cloned() else {
        return Err(EffectiveError::Unsupported {
            method: method.id.to_string(),
            reasons: support
                .unsupported()
                .iter()
                .map(ToString::to_string)
                .collect(),
        });
    };
    // The record's fixed arguments are made when a record is, so that every planned server does
    // not hold them; this check keeps that from failing whatever the user supplies.
    let checked = match &execution {
        Execution::Package(package) => check_fixed_arguments(package),
        Execution::Bundle(bundle) => check_bundle_fixed_arguments(bundle),
        Execution::Remote(_) => Ok(()),
    };
    checked.map_err(|error| EffectiveError::Unsupported {
        method: method.id.to_string(),
        reasons: vec![error.to_string()],
    })?;
    Ok((method, support, execution))
}

/// The server a replacement makes: a package or remote compiled as the package's forms are, with
/// each configured input declared required, secret when it takes a logical secret; or a command.
fn replaced_server(
    package_server: &McpServer,
    replacement: &Replacement,
    configuration: Option<&McpConfiguration>,
) -> Result<EffectiveServer, EffectiveError> {
    let configured: BTreeMap<String, bool> = configuration.map_or_default(|configuration| {
        configuration
            .inputs
            .iter()
            .map(|(name, spec)| (name.clone(), matches!(spec.value, ValueSpec::Secret { .. })))
            .collect()
    });
    let native_inputs = || -> BTreeMap<String, NativeInput> {
        configured
            .iter()
            .map(|(name, secret)| {
                let input = NativeInput {
                    required: true,
                    secret: *secret,
                    ..NativeInput::default()
                };
                (name.clone(), input)
            })
            .collect()
    };
    let form = match replacement {
        Replacement::Package {
            kind,
            name,
            version,
            args,
            env,
        } => NativeForm::Package {
            kind: *kind,
            name: name.clone(),
            version: version.clone(),
            args: args.clone(),
            env: env.clone(),
            inputs: native_inputs(),
        },
        Replacement::Remote {
            url,
            transport,
            headers,
        } => NativeForm::Remote {
            url: url.clone(),
            transport: *transport,
            headers: headers.clone(),
            inputs: native_inputs(),
        },
        Replacement::Command(command) => return command_server(command, &configured),
    };
    let compiled = compile_native(&NativeServer {
        // Any valid name: the compiled server is used for its method alone.
        name: "replacement".parse().expect("a valid server name"),
        required: package_server.required,
        form,
    })
    .map_err(|error| EffectiveError::Replacement {
        reasons: match error {
            pandra_mcp::CompileError::Unsupported(reasons) => {
                reasons.iter().map(ToString::to_string).collect()
            }
            pandra_mcp::CompileError::UnusedInput { input } => {
                vec![format!("input {} is used nowhere", Untrusted(&input))]
            }
            other => vec![other.to_string()],
        },
    })?;
    Ok(EffectiveServer {
        replaced: true,
        ..method_server(&compiled, None)?
    })
}

/// The server a command replacement makes, each configured input declared required, secret when
/// it takes a logical secret.
fn command_server(
    command: &CommandServer,
    configured: &BTreeMap<String, bool>,
) -> Result<EffectiveServer, EffectiveError> {
    // As for a package, the record's fixed arguments must fit the bound.
    command
        .fixed_arguments()
        .map_err(|error| EffectiveError::Replacement {
            reasons: vec![error.to_string()],
        })?;
    let inputs = configured
        .iter()
        .map(|(name, secret)| {
            let decl = InputDecl {
                description: None,
                is_required: true,
                is_secret: *secret,
                default: None,
                choices: Vec::new(),
                format: InputFormat::String,
                fixed: None,
            };
            (name.clone(), decl)
        })
        .collect();
    let method = MethodId::from(format!("command:{}", command.program));
    Ok(EffectiveServer {
        execution: PlannedExecution::Command(command.clone()),
        server_identity: ServerIdentity {
            method: method.clone(),
            url: None,
            defaults: BTreeMap::new(),
            fixed: BTreeMap::new(),
            arguments: Vec::new(),
            bundle: None,
        },
        method,
        inputs,
        replaced: true,
        shown: None,
    })
}

/// Method ids for a message, each escaped.
fn id_list(ids: &[MethodId]) -> String {
    if ids.is_empty() {
        return "no method that can run".to_owned();
    }
    ids.iter()
        .map(|id| Untrusted(id.as_str()).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}
