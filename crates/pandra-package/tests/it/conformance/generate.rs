//! The invalid cases: the rule each breaks, the error it must produce, and the generator of its
//! input.
//!
//! Each generator returns an input that consumers accept and the invalid input that differs from it
//! in exactly the way its case names.

use pandra_package::{
    ArchiveError, FieldProblem, ManifestError, PackageError, SCHEMA_0_1_0, TreeError,
    to_canonical_vec,
};
use serde_json::{Value, json};

use super::{Expected, Input, Rejection};

mod archive;
mod bundle;
mod content;
mod hooks;
mod manifest;
mod mcp;

use archive::{
    archive_cases, entry_cases, escape_cases, header_cases, long_name_cases, oci_cases,
    package_file_cases, path_cases, segment_cases,
};
use bundle::{bundle_cases, bundle_file_cases, bundle_manifest_cases, bundle_value_cases};
use content::{content_cases, licenses_cases, skill_cases, top_level_cases, view_cases};
use hooks::{
    hook_content_cases, hook_layout_cases, hook_manifest_cases, hook_run_cases, hook_value_cases,
};
use manifest::{
    base_cases, manifest_field_cases, manifest_form_cases, manifest_name_cases, namespace_cases,
    namespace_name_cases, provenance_cases,
};
use mcp::{authored_method_cases, method_cases, method_id_cases, registry_cases};

/// Reports whether `r` rejects a manifest whose value at `at` does not have its shape.
fn shape(r: &Rejection, at: &str) -> bool {
    matches!(r, Rejection::Manifest(ManifestError::Shape { path, .. }) if path == at)
}

/// Reports whether `r` rejects a manifest whose field `at` breaks `rule`.
fn field(r: &Rejection, at: &str, rule: &FieldProblem) -> bool {
    matches!(r, Rejection::Manifest(ManifestError::Field { field, problem })
        if field == at && problem == rule)
}

/// Reports whether `r` rejects an archive with a package error that `check` accepts.
fn package_error(r: &Rejection, check: impl Fn(&PackageError) -> bool) -> bool {
    matches!(r, Rejection::Package(error) if check(error))
}

/// Reports whether `r` rejects an archive that cannot be read as a tree.
fn archive_error(r: &Rejection, check: impl Fn(&ArchiveError) -> bool) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::Archive(error) if check(error)),
    )
}

/// Reports whether `r` rejects an archive that is not canonical at byte `at`.
fn not_canonical(r: &Rejection, at: usize) -> bool {
    archive_error(
        r,
        |e| matches!(e, ArchiveError::NotCanonical { offset } if *offset == at),
    )
}

/// Reports whether `r` rejects an archive whose entries do not form a tree.
fn tree_error(r: &Rejection, check: impl Fn(&TreeError) -> bool) -> bool {
    archive_error(
        r,
        |e| matches!(e, ArchiveError::Tree(error) if check(error)),
    )
}

/// An input that consumers accept, and the invalid input that differs from it in exactly the way
/// its case names.
pub(crate) struct Pair {
    pub(crate) accepted: Input,
    pub(crate) rejected: Input,
}

/// An invalid case: its directory, the rule it breaks, whether the schema alone detects it, the
/// generator of its input, and the check that the error is the one the rule produces.
pub(crate) struct Invalid {
    pub(crate) name: &'static str,
    pub(crate) rule: &'static str,
    pub(crate) schema_detects: bool,
    pub(crate) generate: fn() -> Pair,
    pub(crate) expect: fn(&Rejection) -> bool,
}

impl Invalid {
    pub(crate) fn expected(&self) -> Expected {
        Expected {
            rule: self.rule.into(),
            schema_detects: self.schema_detects,
        }
    }
}

/// An invalid case whose input is not an `agent.json`, so the JSON Schema never detects its rule.
struct Case {
    name: &'static str,
    rule: &'static str,
    generate: fn() -> Pair,
    expect: fn(&Rejection) -> bool,
}

impl From<Case> for Invalid {
    fn from(case: Case) -> Self {
        Self {
            name: case.name,
            rule: case.rule,
            schema_detects: false,
            generate: case.generate,
            expect: case.expect,
        }
    }
}

pub(crate) fn invalid_cases() -> Vec<Invalid> {
    let manifests = [
        manifest_form_cases(),
        manifest_name_cases(),
        manifest_field_cases(),
        namespace_cases(),
        namespace_name_cases(),
        provenance_cases(),
        base_cases(),
        method_cases(),
        method_id_cases(),
        authored_method_cases(),
        hook_manifest_cases(),
        hook_run_cases(),
        hook_value_cases(),
        bundle_manifest_cases(),
    ];
    let others = [
        registry_cases(),
        bundle_cases(),
        bundle_file_cases(),
        bundle_value_cases(),
        entry_cases(),
        long_name_cases(),
        escape_cases(),
        segment_cases(),
        path_cases(),
        archive_cases(),
        header_cases(),
        skill_cases(),
        content_cases(),
        view_cases(),
        top_level_cases(),
        licenses_cases(),
        oci_cases(),
        package_file_cases(),
        hook_layout_cases(),
        hook_content_cases(),
    ];
    let others = others.into_iter().flatten().map(Invalid::from);
    manifests.into_iter().flatten().chain(others).collect()
}

/// The canonical bytes of the minimal manifest, written by hand.
const MINIMAL: &[u8] =
    br#"{"$schema":"https://pandra.io/schemas/agent-package/0.1.0.schema.json","name":"minimal"}"#;

/// The JSON object `base` with the members of the object `fields` added.
fn with_fields(mut base: Value, fields: &Value) -> Value {
    let fields = fields.as_object().expect("fields are an object").clone();
    base.as_object_mut()
        .expect("the base is an object")
        .extend(fields);
    base
}

/// The minimal manifest with `fields` added.
fn manifest(fields: &Value) -> Value {
    with_fields(json!({"$schema": SCHEMA_0_1_0, "name": "minimal"}), fields)
}

fn jcs(value: &Value) -> Vec<u8> {
    to_canonical_vec(value).expect("a JSON value serializes")
}

/// The manifest `manifest`, and the same after `change`.
fn changed(mut manifest: Value, change: fn(&mut Value)) -> Pair {
    let accepted = Input::Manifest(jcs(&manifest));
    change(&mut manifest);
    Pair {
        accepted,
        rejected: Input::Manifest(jcs(&manifest)),
    }
}

/// The minimal manifest with `fields`, and the same after `change`.
fn manifests(fields: &Value, change: fn(&mut Value)) -> Pair {
    changed(manifest(fields), change)
}

/// The value at the JSON pointer `pointer`.
fn at<'a>(value: &'a mut Value, pointer: &str) -> &'a mut Value {
    value
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("no {pointer}"))
}
