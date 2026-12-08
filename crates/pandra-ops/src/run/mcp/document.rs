//! The JSON documents of the servers: the dry run's view of each planned server, a secret's
//! document, and what `pandra agent inspect` shows.

use pandra_config::HeaderTemplate;
use pandra_package::{Execution, Manifest, check_bundle_fixed_arguments, check_fixed_arguments};
use pandra_protocol::{
    InputSourceDocument, InputSourceKind, InspectedInput, InspectedMcpServer, InspectedMethod,
    PlannedInput as InputDocument, PlannedMcpServer, SecretName, ValueOrigin,
};
use pandra_secrets::ValueSource;

use super::{
    InputValueSource, PlannedServer, destination_of, expand_in, identity_document, method_identity,
};
use crate::agent::InspectForm;
use crate::approval::server_summary;
use crate::run::mcp::whole_header;

/// The dry run's view of `planned`: what it is, where it runs or connects (with `${WORKSPACE}`
/// left as written in a local command, since no workspace exists yet), and where each input's
/// value comes from; a value is shown only when it is not secret.
pub(crate) fn planned_document(planned: &PlannedServer) -> PlannedMcpServer {
    let identity = identity_document(planned.registry.as_ref(), Some(&planned.execution));
    let expanded = expand_in(&planned.execution, &planned.inputs, WORKSPACE).ok();
    let mut destination = destination_of(
        &planned.execution,
        planned.method.as_str(),
        expanded.as_ref(),
        &planned.inputs,
    )
    .place;
    destination.origin = destination.url.as_deref().and_then(origin_of);
    // The runner the plan found, in place of the program's bare name.
    if let (Some(program), Some([first, ..])) =
        (&planned.program, destination.command.as_deref_mut())
    {
        first.clone_from(program);
    }
    let inputs = input_documents(planned);
    PlannedMcpServer {
        name: planned.name.as_str().to_owned(),
        identity,
        method: planned.method.as_str().to_owned(),
        destination,
        required: planned.required,
        configuration: planned.configuration.clone(),
        inputs,
        replaced: planned.replaced,
    }
}

/// Where each input of `planned` takes its value from, as the documents show it.
fn input_documents(planned: &PlannedServer) -> Vec<InputDocument> {
    planned
        .inputs
        .iter()
        .map(|(name, input)| {
            let plain = |kind, value: Option<String>| InputSourceDocument {
                kind,
                value: value.filter(|_| !input.decl.is_secret),
                secret: None,
                store: None,
                reference: None,
                format: None,
                delivery: None,
                origin: None,
            };
            let secret =
                |document: InputSourceDocument,
                 format: Option<&HeaderTemplate>,
                 origin: Option<&ValueOrigin>| InputSourceDocument {
                    format: format.map(|format| format.as_str().to_owned()),
                    delivery: planned.delivery,
                    origin: origin.cloned(),
                    ..document
                };
            let source = match &input.source {
                InputValueSource::Fixed => plain(InputSourceKind::Fixed, input.decl.fixed.clone()),
                InputValueSource::Default => {
                    plain(InputSourceKind::Default, input.decl.default.clone())
                }
                InputValueSource::Literal { value, origin } => InputSourceDocument {
                    origin: origin.clone(),
                    ..plain(InputSourceKind::Literal, Some(value.clone()))
                },
                InputValueSource::Secret {
                    name,
                    format,
                    source,
                    origin,
                } => secret(
                    secret_document(name, Some(source)),
                    format.as_ref(),
                    Some(origin),
                ),
                InputValueSource::Provided { name, format } => {
                    secret(secret_document(name, None), format.as_ref(), None)
                }
                InputValueSource::Missing => plain(InputSourceKind::Missing, None),
            };
            InputDocument {
                name: name.clone(),
                secret: input.decl.is_secret,
                required: input.decl.is_required,
                source,
                whole_header: whole_header(&planned.execution, name),
                declared: Some(input.decl.clone()),
            }
        })
        .collect()
}

/// A logical secret as documents show a source: its name, and its store and reference when it is
/// configured; never a value.
pub(crate) fn secret_document(
    name: &SecretName,
    source: Option<&ValueSource>,
) -> InputSourceDocument {
    InputSourceDocument {
        kind: InputSourceKind::Secret,
        value: None,
        secret: Some(name.as_str().to_owned()),
        store: source.map(|source| source.kind().as_str().to_owned()),
        reference: source.map(ValueSource::reference),
        format: None,
        delivery: None,
        origin: None,
    }
}

/// The scheme, host, and non-default port of `url`, as the proxy compares origins.
fn origin_of(url: &str) -> Option<String> {
    pandra_proxy::Origin::from_url(url)
        .ok()
        .map(|origin| origin.to_string())
}

/// `${WORKSPACE}`, as a dry run shows it in a local command.
const WORKSPACE: &str = "${WORKSPACE}";

/// The environment variables `pandra agent inspect` shows of `manifest`: each declaration the
/// author wrote, in name order, with no value.
pub(crate) fn inspected_environment(manifest: &Manifest) -> Vec<InspectedInput> {
    manifest
        .env
        .iter()
        .map(|(name, decl)| InspectedInput {
            name: name.as_str().to_owned(),
            description: decl.description.clone(),
            required: decl.is_required,
            secret: decl.is_secret,
        })
        .collect()
}

/// What `pandra agent inspect` shows of the servers of `manifest` in `form`: each server's
/// identity and every method with whether it can run, and for the text form the destination of
/// its default method as the approval summary has it.
pub(crate) fn inspected_servers(manifest: &Manifest, form: InspectForm) -> Vec<InspectedMcpServer> {
    manifest
        .mcp_servers
        .iter()
        .map(|(name, server)| {
            let default = server
                .select(None)
                .ok()
                .map(|method| server.support_of(method));
            // The inputs of the default method that the user can give a value, also when that
            // method cannot run; a server whose default is not among its methods shows none.
            let inputs = default.as_ref().map_or_default(|support| {
                support
                    .inputs()
                    .iter()
                    .filter(|(_, decl)| decl.fixed.is_none())
                    .map(|(name, decl)| InspectedInput {
                        name: name.clone(),
                        description: decl.description.clone(),
                        required: decl.is_required,
                        secret: decl.is_secret,
                    })
                    .collect()
            });
            // Only the human layout shows a destination, so only it expands one.
            let shown = (form == InspectForm::Text && default.is_some())
                .then(|| server_summary(name, server, None).0);
            let identity = method_identity(
                server.registry.as_ref(),
                default.as_ref().and_then(|s| s.execution()),
            );
            InspectedMcpServer {
                name: name.as_str().to_owned(),
                identity,
                shown,
                required: server.required,
                inputs,
                methods: server
                    .methods
                    .iter()
                    .map(|method| {
                        let support = server.support_of(method);
                        let mut reasons: Vec<String> = support
                            .unsupported()
                            .iter()
                            .map(ToString::to_string)
                            .collect();
                        // Fixed arguments past the bound make the method one the run refuses.
                        let bound = match support.execution() {
                            Some(Execution::Package(package)) => check_fixed_arguments(package),
                            Some(Execution::Bundle(bundle)) => check_bundle_fixed_arguments(bundle),
                            Some(Execution::Remote(_)) | None => Ok(()),
                        };
                        if let Err(error) = bound {
                            reasons.push(error.to_string());
                        }
                        InspectedMethod {
                            id: method.id.as_str().to_owned(),
                            default: method.id == server.default,
                            supported: reasons.is_empty(),
                            reasons,
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}
