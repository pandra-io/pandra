//! Compiling server forms into the package specification's servers: native forms into one
//! producer-written method, registry forms into the entry's methods with the author's
//! adjustments, and the choice of the default method.

use std::collections::{BTreeMap, BTreeSet};

use pandra_package::bundle::{self, BundleError, BundleRef, BundleSpec, EntryProblem, MANIFEST};
use pandra_package::{
    Digest, FileMode, InputDecl, InputProblem, McpError, McpServer, Method, MethodBody, MethodId,
    PackagePath, RegistryRef, Template, Tree, Unsupported, support,
};
use serde_json::{Map, Value, json};

use super::forms::{InputAdjustment, NativeForm, NativeInput, NativeServer, PackageKind};

/// Why a server form does not compile.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompileError {
    /// A declared input no argument, variable, URL, or header refers to.
    #[error("the input is used nowhere")]
    UnusedInput {
        /// The input's name.
        input: String,
    },
    /// The compiled method cannot run, for these reasons.
    #[error("the method cannot run")]
    Unsupported(Vec<Unsupported>),
    /// An adjustment names an input no method of the entry declares.
    #[error("the registry entry does not declare the input")]
    UnknownAdjustment {
        /// The input's name.
        input: String,
    },
    /// An adjustment gives a secret input a default.
    #[error("a secret input cannot have a default")]
    SecretDefault {
        /// The input's name.
        input: String,
    },
    /// The default method cannot be chosen.
    #[error("the execution method cannot be chosen")]
    Method(MethodChoice),
    /// A bundled server breaks a rule of its manifest or its directory.
    #[error(transparent)]
    Bundle(BundleError),
}

/// Why no default method could be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodChoice {
    /// Several methods are supported and none was named.
    Required {
        /// The supported methods, in the entry's order.
        supported: Vec<MethodId>,
    },
    /// The method named is not one of the server's.
    Unknown {
        /// The method as named.
        method: String,
        /// The supported methods.
        supported: Vec<MethodId>,
    },
    /// The short form names several methods of its kind.
    Ambiguous {
        /// The short form.
        short: String,
        /// The methods of that kind.
        matching: Vec<MethodId>,
    },
    /// The method named cannot run.
    Unsupported {
        /// The method.
        method: MethodId,
        /// Why it cannot run.
        reasons: Vec<Unsupported>,
    },
    /// No method of the server can run.
    NoneSupported {
        /// Each method with its reasons.
        reasons: Vec<(MethodId, Vec<Unsupported>)>,
    },
}

/// The short forms of a method, each the text before the first `:` of the ids it matches.
const SHORT_FORMS: [&str; 4] = ["npm", "pypi", "oci", "remote"];

/// Compiles a package or remote form into a server with one supported method (mcp.md, Forms);
/// registry forms are compiled by [`compile_registry`] with their entry, and bundled forms with
/// their directory's files.
///
/// # Errors
///
/// [`CompileError::Unsupported`] with the reasons the method cannot run, and
/// [`CompileError::UnusedInput`] for a declared input nothing refers to.
pub fn compile_native(server: &NativeServer) -> Result<McpServer, CompileError> {
    let (body, inputs, texts) = match &server.form {
        NativeForm::Package {
            kind,
            name,
            version,
            args,
            env,
            inputs,
        } => {
            let mut package = Map::from_iter([
                ("registryType".to_owned(), json!(kind.as_str())),
                ("transport".to_owned(), json!({"type": "stdio"})),
            ]);
            if *kind == PackageKind::Oci && version.starts_with("sha256:") {
                package.insert("identifier".into(), json!(format!("{name}@{version}")));
            } else {
                package.insert("identifier".into(), json!(name));
                package.insert("version".into(), json!(version));
            }
            insert_if_non_empty(
                &mut package,
                "packageArguments",
                args.iter()
                    .map(|text| {
                        // A literal argument has no name, so it is no input a user can set.
                        let argument = Map::from_iter([
                            ("type".to_owned(), json!("positional")),
                            ("value".to_owned(), json!(text)),
                        ]);
                        Value::Object(with_variables(argument, text, inputs))
                    })
                    .collect(),
            );
            insert_if_non_empty(
                &mut package,
                "environmentVariables",
                env.iter()
                    .map(|(name, text)| key_value(name.as_str(), text, inputs))
                    .collect(),
            );
            let texts: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .chain(env.iter().map(|(_, text)| text.as_str()))
                .collect();
            (MethodBody::Package(package), inputs, texts)
        }
        NativeForm::Remote {
            url,
            transport,
            headers,
            inputs,
        } => {
            let mut remote = Map::from_iter([
                ("type".to_owned(), json!(transport.as_str())),
                ("url".to_owned(), json!(url)),
            ]);
            insert_if_non_empty(
                &mut remote,
                "headers",
                headers
                    .iter()
                    .map(|(name, text)| key_value(name, text, inputs))
                    .collect(),
            );
            let remote = with_variables(remote, url, inputs);
            let texts: Vec<&str> = std::iter::once(url.as_str())
                .chain(headers.iter().map(|(_, text)| text.as_str()))
                .collect();
            (MethodBody::Remote(remote), inputs, texts)
        }
        NativeForm::Registry { .. } | NativeForm::Bundled { .. } => {
            return Err(CompileError::Method(MethodChoice::NoneSupported {
                reasons: Vec::new(),
            }));
        }
    };
    let id = MethodId::for_body(&body).map_err(underivable)?;
    let method = Method { id, body };
    let checked = support(&method);
    if !checked.is_supported() {
        return Err(CompileError::Unsupported(checked.unsupported().to_vec()));
    }
    let used: BTreeSet<String> = texts.iter().flat_map(|text| placeholders(text)).collect();
    ensure_all_inputs_used(inputs, &used)?;
    Ok(McpServer {
        bundle: None,
        default: method.id.clone(),
        methods: vec![method],
        registry: None,
        required: server.required,
    })
}

/// Compiles a bundled form with `files`, the server's directory as the package will hold it:
/// writes its `manifest.json` at the top of `files`, checks the result as a consumer of the
/// package reads it (section 4.5), and returns the server, whose `bundle.digest` is the digest of
/// the returned tree, with that tree.
///
/// # Errors
///
/// [`CompileError::Unsupported`] for a placeholder no input declares,
/// [`CompileError::UnusedInput`] for a declared input no argument or variable refers to, and
/// [`CompileError::Bundle`] for a rule of section 4.5 the manifest or the files break.
///
/// # Panics
///
/// When `files` holds `manifest.json` at its top, which the caller leaves out.
pub fn compile_bundled(
    server: &NativeServer,
    mut files: Tree,
) -> Result<(McpServer, Tree), CompileError> {
    let NativeForm::Bundled {
        runtime,
        entry,
        args,
        env,
        inputs,
        ..
    } = &server.form
    else {
        return Err(CompileError::Method(MethodChoice::NoneSupported {
            reasons: Vec::new(),
        }));
    };
    let mut used = BTreeSet::new();
    for text in args.iter().chain(env.iter().map(|(_, text)| text)) {
        // The definition refused a value that is no template.
        if let Ok(template) = Template::parse_bundled(text) {
            used.extend(template.placeholders().map(str::to_owned));
        }
    }
    // Named as `pandra.toml` writes them, as a package server's are, before the manifest
    // writes them in MCPB's syntax.
    let unknown: Vec<Unsupported> = used
        .iter()
        .filter(|name| !inputs.contains_key(*name))
        .map(|name| Unsupported::Input(InputProblem::UnknownPlaceholder { name: name.clone() }))
        .collect();
    if !unknown.is_empty() {
        return Err(CompileError::Unsupported(unknown));
    }
    ensure_all_inputs_used(inputs, &used)?;
    let entry_point = PackagePath::try_new(entry).map_err(|error| {
        CompileError::Bundle(BundleError::Entry {
            path: entry.clone(),
            problem: EntryProblem::Path(error.problem),
        })
    })?;
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(name, text)| (name.as_str().to_owned(), text.clone()))
        .collect();
    let inputs: BTreeMap<String, InputDecl> = inputs
        .iter()
        .map(|(name, input)| {
            let decl = InputDecl {
                description: input.description.clone(),
                is_required: input.required,
                is_secret: input.secret,
                default: input.default.clone(),
                format: input.format,
                ..InputDecl::default()
            };
            (name.clone(), decl)
        })
        .collect();
    let bytes = bundle::write(&BundleSpec {
        name: &server.name,
        runtime: *runtime,
        entry: &entry_point,
        arguments: args,
        env: &env,
        inputs: &inputs,
    })
    .map_err(CompileError::Bundle)?;
    let manifest = bundle::parse(&bytes).map_err(CompileError::Bundle)?;
    let path = PackagePath::try_new(MANIFEST).expect("manifest.json is a package path");
    files
        .insert_file(path, bytes, FileMode::Regular)
        .expect("the caller leaves manifest.json out of the files");
    manifest.check_files(&files).map_err(CompileError::Bundle)?;
    let mut compiled = McpServer {
        bundle: Some(BundleRef {
            digest: files.digest(),
        }),
        default: MethodId::from(pandra_package::BUNDLE_METHOD),
        methods: Vec::new(),
        registry: None,
        required: server.required,
    };
    compiled.attach_bundle(manifest);
    Ok((compiled, files))
}

/// Compiles a registry form from its entry's `server` object: one method per element of
/// `packages` and `remotes`, copied as served, with the author's adjustments applied to every
/// occurrence of an input, and the default chosen from the form's `method`.
///
/// # Errors
///
/// [`CompileError::Unsupported`] for an element with no id, [`CompileError::UnknownAdjustment`],
/// [`CompileError::SecretDefault`], and [`CompileError::Method`] when no default can be chosen.
pub fn compile_registry(
    server: &NativeServer,
    entry_server: &Value,
    registry_url: &str,
    version: &str,
    digest: &Digest,
) -> Result<McpServer, CompileError> {
    let NativeForm::Registry {
        name,
        method,
        adjustments,
        ..
    } = &server.form
    else {
        return compile_native(server);
    };
    let mut methods = Vec::new();
    for key in ["packages", "remotes"] {
        let elements = entry_server
            .get(key)
            .and_then(Value::as_array)
            .map_or_default(Vec::as_slice);
        for (index, element) in elements.iter().enumerate() {
            let Some(map) = element.as_object() else {
                return Err(CompileError::Unsupported(vec![Unsupported::Malformed(
                    format!("{key}[{index}]"),
                )]));
            };
            let body = if key == "packages" {
                MethodBody::Package(map.clone())
            } else {
                MethodBody::Remote(map.clone())
            };
            let id = MethodId::for_body(&body).map_err(underivable)?;
            methods.push(Method { id, body });
        }
    }
    apply_adjustments(&mut methods, adjustments)?;
    let Some(first) = methods.first() else {
        return Err(CompileError::Method(MethodChoice::NoneSupported {
            reasons: Vec::new(),
        }));
    };
    let mut compiled = McpServer {
        bundle: None,
        default: first.id.clone(),
        methods,
        registry: Some(RegistryRef {
            digest: *digest,
            name: name.clone(),
            url: registry_url.to_owned(),
            version: version.to_owned(),
        }),
        required: server.required,
    };
    compiled.default = choose_method(&compiled, method.as_deref()).map_err(CompileError::Method)?;
    Ok(compiled)
}

/// Resolves `method` against a server's methods: a full id, or a short form (`npm`, `pypi`,
/// `oci`, `remote`) that names exactly one method of that kind; without `method`, the one
/// supported method.
///
/// # Errors
///
/// The [`MethodChoice`] that says why no method was chosen.
pub fn choose_method(server: &McpServer, method: Option<&str>) -> Result<MethodId, MethodChoice> {
    let reasons: Vec<(MethodId, Vec<Unsupported>)> = server
        .methods
        .iter()
        .map(|candidate| {
            let support = server.support_of(candidate);
            (candidate.id.clone(), support.unsupported().to_vec())
        })
        .collect();
    let supported: Vec<MethodId> = reasons
        .iter()
        .filter(|(_, reasons)| reasons.is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    let Some(method) = method else {
        return match supported.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(MethodChoice::NoneSupported { reasons }),
            _ => Err(MethodChoice::Required { supported }),
        };
    };
    let chosen = if SHORT_FORMS.contains(&method) {
        let matching: Vec<MethodId> = reasons
            .iter()
            .filter(|(id, _)| kind_of(id) == method)
            .map(|(id, _)| id.clone())
            .collect();
        match matching.as_slice() {
            [only] => only.clone(),
            [] => {
                return Err(MethodChoice::Unknown {
                    method: method.to_owned(),
                    supported,
                });
            }
            _ => {
                return Err(MethodChoice::Ambiguous {
                    short: method.to_owned(),
                    matching,
                });
            }
        }
    } else {
        match reasons.iter().find(|(id, _)| id.as_str() == method) {
            Some((id, _)) => id.clone(),
            None => {
                return Err(MethodChoice::Unknown {
                    method: method.to_owned(),
                    supported,
                });
            }
        }
    };
    match reasons.into_iter().find(|(id, _)| *id == chosen) {
        Some((id, reasons)) if !reasons.is_empty() => Err(MethodChoice::Unsupported {
            method: id,
            reasons,
        }),
        _ => Ok(chosen),
    }
}

/// The kind of a method id: the text before its first `:`.
fn kind_of(id: &MethodId) -> &str {
    id.as_str().split(':').next().unwrap_or_default()
}

/// The method is malformed at the field its id could not be derived from.
fn underivable(error: McpError) -> CompileError {
    let field = match error {
        McpError::IdUnderivable { field } => field.to_owned(),
        other => other.to_string(),
    };
    CompileError::Unsupported(vec![Unsupported::Malformed(field)])
}

/// The placeholders of `text`, or none when it is not a well-formed template (`support` reports
/// those).
fn placeholders(text: &str) -> Vec<String> {
    Template::parse(text)
        .map_or_default(|template| template.placeholders().map(str::to_owned).collect())
}

/// Inserts `key` as a JSON array when `items` is non-empty.
fn insert_if_non_empty(map: &mut Map<String, Value>, key: &str, items: Vec<Value>) {
    if !items.is_empty() {
        map.insert(key.to_owned(), Value::Array(items));
    }
}

/// Refuses any declared input that no template refers to.
fn ensure_all_inputs_used(
    inputs: &BTreeMap<String, NativeInput>,
    used: &BTreeSet<String>,
) -> Result<(), CompileError> {
    if let Some(unused) = inputs.keys().find(|name| !used.contains(*name)) {
        return Err(CompileError::UnusedInput {
            input: unused.clone(),
        });
    }
    Ok(())
}

/// An environment variable or header `{"name", "value"}` with its variables.
fn key_value(name: &str, text: &str, inputs: &BTreeMap<String, NativeInput>) -> Value {
    let map = Map::from_iter([
        ("name".to_owned(), json!(name)),
        ("value".to_owned(), json!(text)),
    ]);
    Value::Object(with_variables(map, text, inputs))
}

/// `map` with `variables` for each declared input `text` refers to, when it refers to any.
fn with_variables(
    mut map: Map<String, Value>,
    text: &str,
    inputs: &BTreeMap<String, NativeInput>,
) -> Map<String, Value> {
    let variables: Map<String, Value> = placeholders(text)
        .into_iter()
        .filter_map(|name| {
            let fields = input_fields(inputs.get(&name)?);
            Some((name, fields))
        })
        .collect();
    if !variables.is_empty() {
        map.insert("variables".into(), Value::Object(variables));
    }
    map
}

/// An input's fields as a producer writes them: false flags, empty choices, and the `string`
/// format omitted.
fn input_fields(input: &NativeInput) -> Value {
    let mut fields = Map::new();
    if let Some(description) = &input.description {
        fields.insert("description".into(), json!(description));
    }
    if input.required {
        fields.insert("isRequired".into(), json!(true));
    }
    if input.secret {
        fields.insert("isSecret".into(), json!(true));
    }
    if let Some(default) = &input.default {
        fields.insert("default".into(), json!(default));
    }
    if !input.choices.is_empty() {
        fields.insert("choices".into(), json!(input.choices));
    }
    if input.format != pandra_package::InputFormat::String {
        fields.insert("format".into(), json!(input.format.as_str()));
    }
    Value::Object(fields)
}

/// Applies each adjustment to every occurrence of its input in every method.
fn apply_adjustments(
    methods: &mut [Method],
    adjustments: &BTreeMap<String, InputAdjustment>,
) -> Result<(), CompileError> {
    for (input, adjustment) in adjustments {
        let declared: Vec<bool> = methods
            .iter()
            .filter_map(|method| {
                support(method)
                    .inputs()
                    .get(input)
                    .map(|decl| decl.is_secret)
            })
            .collect();
        if declared.is_empty() {
            return Err(CompileError::UnknownAdjustment {
                input: input.clone(),
            });
        }
        if adjustment.default.is_some() && declared.contains(&true) {
            return Err(CompileError::SecretDefault {
                input: input.clone(),
            });
        }
        for method in methods.iter_mut() {
            // A registry entry's methods are packages and remotes; a bundle has no such inputs.
            let (MethodBody::Package(body) | MethodBody::Remote(body)) = &mut method.body else {
                continue;
            };
            for occurrence in occurrences(body, input) {
                if let Some(description) = &adjustment.description {
                    occurrence.insert("description".into(), json!(description));
                }
                if let Some(default) = &adjustment.default {
                    occurrence.insert("default".into(), json!(default));
                }
            }
        }
    }
    Ok(())
}

/// The input objects named `input` in a body: variables of that name, and arguments,
/// environment variables, and headers that are themselves that input (agent-package-spec.md 4.3).
fn occurrences<'a>(
    body: &'a mut Map<String, Value>,
    input: &str,
) -> Vec<&'a mut Map<String, Value>> {
    let mut found = Vec::new();
    let mut elements = Vec::new();
    for (key, value) in body.iter_mut() {
        match key.as_str() {
            "packageArguments" | "environmentVariables" | "headers" => {
                if let Some(items) = value.as_array_mut() {
                    elements.extend(items.iter_mut());
                }
            }
            "variables" => {
                if let Some(variables) = value.as_object_mut() {
                    found.extend(variable_named(variables, input));
                }
            }
            _ => {}
        }
    }
    for element in elements {
        let Some(map) = element.as_object_mut() else {
            continue;
        };
        let name = map
            .get("name")
            .or_else(|| map.get("valueHint"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let direct = map
            .get("value")
            .and_then(Value::as_str)
            .is_none_or(|value| {
                Template::parse(value)
                    .is_ok_and(|template| template.placeholders().next().is_none())
            });
        if direct && name.as_deref() == Some(input) {
            found.push(map);
            continue;
        }
        if let Some(variables) = map.get_mut("variables").and_then(Value::as_object_mut) {
            found.extend(variable_named(variables, input));
        }
    }
    found
}

/// The variable named `input` of a `variables` object, when it has one.
fn variable_named<'a>(
    variables: &'a mut Map<String, Value>,
    input: &str,
) -> Option<&'a mut Map<String, Value>> {
    variables.get_mut(input).and_then(Value::as_object_mut)
}
