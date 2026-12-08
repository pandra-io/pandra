//! The invalid manifests: their form, names, fields, namespaces, provenance, and base.

use pandra_package::{Digest, FieldProblem, JcsError, ManifestError};
use serde_json::{Value, json};

use super::mcp::{clock_entry, clock_manifest, npm_method, registry_of};
use super::{Invalid, MINIMAL, Pair, at, changed, field, manifest, manifests, shape};
use crate::conformance::{Input, Rejection};

/// A full commit, for provenance.
const REVISION: &str = "8d2e4c1b9f0a3e5d7c6b8a9f0e1d2c3b4a596877";

pub(super) fn manifest_form_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "unknown-field",
            rule: "3 closed manifest",
            schema_detects: true,
            generate: || manifests(&json!({}), |m| m["keywords"] = json!(["review"])),
            expect: |r| shape(r, "keywords"),
        },
        Invalid {
            name: "explicit-default",
            rule: "3 defaults and empty collections omitted",
            schema_detects: true,
            generate: || {
                let env = json!({"env": {"LOG_LEVEL": {"description": "How much to log"}}});
                manifests(&env, |m| m["env"]["LOG_LEVEL"]["isRequired"] = json!(false))
            },
            expect: |r| matches!(r, Rejection::Manifest(ManifestError::NotCanonical)),
        },
        Invalid {
            name: "empty-collection",
            rule: "3 empty collections omitted",
            schema_detects: true,
            generate: || manifests(&json!({}), |m| m["authors"] = json!([])),
            expect: |r| matches!(r, Rejection::Manifest(ManifestError::NotCanonical)),
        },
        Invalid {
            name: "unsupported-schema",
            rule: "3 recognized $schema",
            schema_detects: true,
            generate: || {
                manifests(&json!({}), |m| {
                    m["$schema"] =
                        json!("https://pandra.io/schemas/agent-package/0.2.0.schema.json");
                })
            },
            expect: |r| shape(r, "$schema"),
        },
        Invalid {
            name: "non-canonical",
            rule: "3 JCS serialization",
            schema_detects: false,
            generate: || Pair {
                accepted: Input::Manifest(MINIMAL.to_vec()),
                rejected: Input::Manifest([MINIMAL, b"\n"].concat()),
            },
            expect: |r| {
                matches!(
                    r,
                    Rejection::Manifest(ManifestError::Json(JcsError::NotCanonical))
                )
            },
        },
    ]
}

/// Renames the member `from` of the object at `pointer` to `to`, keeping its value.
fn rename_member(value: &mut Value, pointer: &str, from: &str, to: &str) {
    let object = at(value, pointer).as_object_mut().expect("an object");
    let member = object
        .remove(from)
        .unwrap_or_else(|| panic!("no member {from}"));
    object.insert(to.into(), member);
}

pub(super) fn manifest_name_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "bad-name",
            rule: "3 name grammar",
            schema_detects: true,
            generate: || manifests(&json!({}), |m| m["name"] = json!("Minimal")),
            expect: |r| shape(r, "name"),
        },
        Invalid {
            name: "bad-server-name",
            rule: "3 server name grammar",
            schema_detects: true,
            generate: || {
                let accepted = clock_manifest(&[npm_method("@acme/clock", &json!({}))], None);
                changed(accepted, |m| {
                    rename_member(m, "/mcpServers", "clock", "Clock");
                })
            },
            expect: |r| shape(r, "mcpServers.Clock"),
        },
        Invalid {
            name: "device-name-skill",
            rule: "3 skill names are not device names",
            schema_detects: true,
            generate: || {
                manifests(&json!({"skills": ["review"]}), |m| {
                    m["skills"] = json!(["aux"]);
                })
            },
            expect: |r| field(r, "skills[0]", &FieldProblem::DeviceName),
        },
        Invalid {
            name: "device-name-registry-server",
            rule: "3 names of servers with registry are not device names",
            schema_detects: true,
            generate: || {
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                changed(clock_manifest(&[method], Some(&registry_of(&entry))), |m| {
                    rename_member(m, "/mcpServers", "clock", "con");
                })
            },
            expect: |r| field(r, "mcpServers.con", &FieldProblem::DeviceName),
        },
        Invalid {
            name: "bad-env-var-name",
            rule: "5 environment variable name grammar",
            schema_detects: true,
            generate: || {
                let env = json!({"env": {"LOG_LEVEL": {"description": "How much to log"}}});
                manifests(&env, |m| rename_member(m, "/env", "LOG_LEVEL", "LOG-LEVEL"))
            },
            expect: |r| shape(r, "env.LOG-LEVEL"),
        },
        Invalid {
            name: "bad-extension-key",
            rule: "3 reverse-domain extension keys",
            schema_detects: true,
            generate: || {
                let extensions = json!({"extensions": {"com.example.tool": {"enabled": true}}});
                manifests(&extensions, |m| {
                    rename_member(m, "/extensions", "com.example.tool", "tool");
                })
            },
            expect: |r| field(r, "extensions.tool", &FieldProblem::ExtensionKey),
        },
    ]
}

pub(super) fn manifest_field_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "unsorted-skills",
            rule: "3 sorted skills",
            schema_detects: false,
            generate: || {
                manifests(&json!({"skills": ["deploy", "review"]}), |m| {
                    m["skills"] = json!(["review", "deploy"]);
                })
            },
            expect: |r| field(r, "skills[1]", &FieldProblem::NotSorted),
        },
        Invalid {
            name: "invalid-license",
            rule: "3 SPDX license expression",
            schema_detects: false,
            generate: || {
                manifests(&json!({"license": "Apache-2.0"}), |m| {
                    m["license"] = json!("Apache 2.0");
                })
            },
            expect: |r| {
                matches!(
                    r,
                    Rejection::Manifest(ManifestError::Field {
                        problem: FieldProblem::License(_),
                        ..
                    })
                )
            },
        },
        Invalid {
            name: "non-semver-version",
            rule: "3 SemVer version",
            schema_detects: true,
            generate: || {
                // The spelling of a Git tag, which is not a SemVer version.
                manifests(&json!({"version": "1.2.0"}), |m| {
                    m["version"] = json!("v1.2.0");
                })
            },
            expect: |r| field(r, "version", &FieldProblem::NotSemver),
        },
        Invalid {
            name: "env-default",
            rule: "5 declarations carry no value",
            schema_detects: true,
            generate: || {
                let env = json!({"env": {"LOG_LEVEL": {"description": "How much to log"}}});
                manifests(&env, |m| m["env"]["LOG_LEVEL"]["default"] = json!("info"))
            },
            expect: |r| shape(r, "env.LOG_LEVEL.default"),
        },
    ]
}

/// The minimal manifest with the skills `brainstorming` and `review`, the first of them in the
/// namespace `superpowers`.
fn namespaced() -> Value {
    manifest(&json!({
        "namespaces": {"superpowers": ["brainstorming"]},
        "skills": ["brainstorming", "review"]
    }))
}

/// The cases of a namespace's own grammar.
pub(super) fn namespace_name_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "namespace-grammar",
            rule: "3 namespace grammar",
            schema_detects: true,
            generate: || {
                changed(namespaced(), |m| {
                    rename_member(m, "/namespaces", "superpowers", "-superpowers");
                })
            },
            expect: |r| shape(r, "namespaces.-superpowers"),
        },
        Invalid {
            name: "namespace-too-long",
            rule: "3 namespaces have at most 64 characters",
            schema_detects: true,
            generate: || {
                changed(namespaced(), |m| {
                    rename_member(m, "/namespaces", "superpowers", &"a".repeat(65));
                })
            },
            expect: |r| shape(r, &format!("namespaces.{}", "a".repeat(65))),
        },
    ]
}

pub(super) fn namespace_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "namespace-unlisted-skill",
            rule: "3 namespaced skills are listed in skills",
            schema_detects: false,
            generate: || {
                changed(namespaced(), |m| {
                    m["namespaces"]["superpowers"] = json!(["brainstorming", "plan"]);
                })
            },
            expect: |r| field(r, "namespaces.superpowers[1]", &FieldProblem::SkillUnlisted),
        },
        Invalid {
            name: "namespace-skill-twice",
            rule: "3 a skill is in one namespace",
            schema_detects: false,
            generate: || {
                // `other` sorts before `superpowers`, so the second listing is the one reported.
                changed(namespaced(), |m| {
                    m["namespaces"]["other"] = json!(["brainstorming"]);
                })
            },
            expect: |r| {
                let second = "namespaces.superpowers[0]";
                field(r, second, &FieldProblem::SkillInTwoNamespaces)
            },
        },
        Invalid {
            name: "namespace-empty",
            rule: "3 a namespace lists a skill",
            schema_detects: true,
            generate: || changed(namespaced(), |m| m["namespaces"]["superpowers"] = json!([])),
            expect: |r| field(r, "namespaces.superpowers", &FieldProblem::NamespaceEmpty),
        },
        Invalid {
            name: "namespaces-not-sorted",
            rule: "3 sorted namespace lists",
            schema_detects: false,
            generate: || {
                let both = json!({
                    "namespaces": {"superpowers": ["brainstorming", "review"]},
                    "skills": ["brainstorming", "review"]
                });
                manifests(&both, |m| {
                    m["namespaces"]["superpowers"] = json!(["review", "brainstorming"]);
                })
            },
            expect: |r| field(r, "namespaces.superpowers[1]", &FieldProblem::NotSorted),
        },
        Invalid {
            name: "namespace-repeated-skill",
            rule: "3 a namespace lists a skill once",
            schema_detects: true,
            generate: || {
                // A repeat is out of order too, and the schema's `uniqueItems` finds it.
                changed(namespaced(), |m| {
                    m["namespaces"]["superpowers"] = json!(["brainstorming", "brainstorming"]);
                })
            },
            expect: |r| field(r, "namespaces.superpowers[1]", &FieldProblem::NotSorted),
        },
        Invalid {
            name: "namespace-device-name",
            rule: "3 namespaces are not device names",
            schema_detects: true,
            generate: || {
                // A namespace may contain dots, and Windows reads the part before the first one.
                changed(namespaced(), |m| {
                    rename_member(m, "/namespaces", "superpowers", "aux.tools");
                })
            },
            expect: |r| field(r, "namespaces.aux.tools", &FieldProblem::DeviceName),
        },
        Invalid {
            name: "namespace-case",
            rule: "3 namespaces differ in more than ASCII case",
            schema_detects: false,
            generate: || {
                // `Superpowers` sorts before `superpowers`, so the lowercase one is the repeat.
                changed(namespaced(), |m| {
                    m["namespaces"]["Superpowers"] = json!(["review"]);
                })
            },
            expect: |r| field(r, "namespaces.superpowers", &FieldProblem::NamespaceCase),
        },
    ]
}

/// The digest that the provenance dependencies of these cases record.
fn content_digest() -> String {
    Digest::sha256(b"content").to_string()
}

/// An instructions dependency from an HTTP source.
fn instructions_dependency() -> Value {
    json!({
        "component": "instructions",
        "digest": content_digest(),
        "index": 0,
        "uri": "https://example.com/instructions.md"
    })
}

/// The minimal manifest with the instructions dependency, and the same after `change`.
fn dependencies(change: fn(&mut Value)) -> Pair {
    let dependencies = json!([instructions_dependency()]);
    manifests(
        &json!({"provenance": {"dependencies": dependencies}}),
        change,
    )
}

/// The pointer of the instructions dependency.
const DEPENDENCY: &str = "/provenance/dependencies/0";

/// The minimal manifest whose base is the package `ghcr.io/acme/reviewer`.
fn oci_base() -> Value {
    let base = json!({"digest": content_digest(), "uri": "oci://ghcr.io/acme/reviewer"});
    manifest(&json!({"provenance": {"base": base}}))
}

/// The cases of `provenance.base`, and of an `oci://` URI where only a base may have one.
pub(super) fn base_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "base-oci-with-revision",
            rule: "6 an oci base has no revision or path",
            schema_detects: true,
            generate: || {
                changed(oci_base(), |m| {
                    at(m, "/provenance/base")["revision"] = json!(REVISION);
                })
            },
            expect: |r| field(r, "provenance.base.revision", &FieldProblem::OciBaseField),
        },
        Invalid {
            name: "base-oci-with-path",
            rule: "6 an oci base has no revision or path",
            schema_detects: true,
            generate: || {
                changed(oci_base(), |m| {
                    at(m, "/provenance/base")["path"] = json!("reviewer");
                })
            },
            expect: |r| field(r, "provenance.base.path", &FieldProblem::OciBaseField),
        },
        Invalid {
            name: "base-uri-with-tag",
            rule: "6 an oci URI has no tag or digest",
            schema_detects: false,
            generate: || {
                changed(oci_base(), |m| {
                    at(m, "/provenance/base")["uri"] = json!("oci://ghcr.io/acme/reviewer:1.2.0");
                })
            },
            expect: |r| field(r, "provenance.base.uri", &FieldProblem::NotOciUri),
        },
        Invalid {
            name: "base-git-without-revision",
            rule: "6 a git base has its commit",
            schema_detects: true,
            generate: || {
                let base = json!({
                    "digest": content_digest(),
                    "revision": REVISION,
                    "uri": "git+https://example.com/x.git"
                });
                manifests(&json!({"provenance": {"base": base}}), |m| {
                    let base = at(m, "/provenance/base")
                        .as_object_mut()
                        .expect("an object");
                    base.remove("revision");
                })
            },
            expect: |r| {
                field(
                    r,
                    "provenance.base.revision",
                    &FieldProblem::RevisionMismatch,
                )
            },
        },
        Invalid {
            name: "dependency-oci-uri",
            rule: "6 dependency URIs are Git or HTTP sources",
            schema_detects: true,
            generate: || {
                // Only a base may be `oci://`, although the URI check now knows the form.
                let skill = json!({
                    "component": "skill",
                    "digest": content_digest(),
                    "name": "review",
                    "uri": "https://example.com/review.tar"
                });
                manifests(&json!({"provenance": {"dependencies": [skill]}}), |m| {
                    at(m, DEPENDENCY)["uri"] = json!("oci://ghcr.io/acme/reviewer");
                })
            },
            expect: |r| {
                field(
                    r,
                    "provenance.dependencies[0].uri",
                    &FieldProblem::NotHttpsUri,
                )
            },
        },
    ]
}

pub(super) fn provenance_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "provenance-credentials",
            rule: "6 no credentials in URIs",
            schema_detects: false,
            generate: || {
                let source = json!({"revision": REVISION, "uri": "git+https://example.com/x.git"});
                manifests(&json!({"provenance": {"source": source}}), |m| {
                    *at(m, "/provenance/source/uri") =
                        json!("git+https://user:token@example.com/x.git");
                })
            },
            expect: |r| field(r, "provenance.source.uri", &FieldProblem::NotGitUri),
        },
        Invalid {
            name: "provenance-uri-host",
            rule: "6 hosts are DNS names or IPv6 addresses",
            schema_detects: false,
            generate: || {
                let source = json!({"revision": REVISION, "uri": "git+https://example.com/x.git"});
                manifests(&json!({"provenance": {"source": source}}), |m| {
                    // An `IPvFuture` literal, which RFC 3986 allows.
                    *at(m, "/provenance/source/uri") = json!("git+https://[v1.example]/x.git");
                })
            },
            expect: |r| field(r, "provenance.source.uri", &FieldProblem::NotGitUri),
        },
        Invalid {
            name: "dependencies-unsorted",
            rule: "6 sorted dependencies",
            schema_detects: false,
            generate: || {
                let skill = json!({
                    "component": "skill",
                    "digest": content_digest(),
                    "name": "review",
                    "uri": "https://example.com/review.tar"
                });
                let dependencies = json!([instructions_dependency(), skill]);
                manifests(
                    &json!({"provenance": {"dependencies": dependencies}}),
                    |m| {
                        at(m, "/provenance/dependencies")
                            .as_array_mut()
                            .expect("an array")
                            .reverse();
                    },
                )
            },
            expect: |r| field(r, "provenance.dependencies[1]", &FieldProblem::NotSorted),
        },
        Invalid {
            name: "dependency-name-or-index",
            rule: "6 name for skills, index for instructions",
            schema_detects: true,
            generate: || dependencies(|m| at(m, DEPENDENCY)["name"] = json!("review")),
            expect: |r| field(r, "provenance.dependencies[0]", &FieldProblem::NameOrIndex),
        },
        Invalid {
            name: "dependency-hooks-without-plugin",
            rule: "6 plugin for hooks",
            schema_detects: true,
            generate: || {
                dependencies(|m| {
                    let dependency = at(m, DEPENDENCY);
                    dependency["component"] = json!("hooks");
                    dependency
                        .as_object_mut()
                        .expect("an object")
                        .remove("index");
                })
            },
            expect: |r| field(r, "provenance.dependencies[0]", &FieldProblem::NameOrIndex),
        },
        Invalid {
            name: "dependency-revision-mismatch",
            rule: "6 revision exactly for Git sources",
            schema_detects: true,
            generate: || dependencies(|m| at(m, DEPENDENCY)["revision"] = json!(REVISION)),
            expect: |r| {
                let revision = "provenance.dependencies[0].revision";
                field(r, revision, &FieldProblem::RevisionMismatch)
            },
        },
        Invalid {
            name: "bad-digest",
            rule: "6 sha256 digests",
            schema_detects: true,
            generate: || {
                dependencies(|m| {
                    at(m, DEPENDENCY)["digest"] = json!(format!("sha512:{}", "ab".repeat(64)));
                })
            },
            expect: |r| shape(r, "provenance.dependencies[0].digest"),
        },
    ]
}
