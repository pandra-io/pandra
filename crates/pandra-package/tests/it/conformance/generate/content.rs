//! The invalid package contents: skills, plugin views, top-level entries, and licenses.

use pandra_package::{PackageError, SkillError};
use serde_json::json;

use super::archive::{MAX_PATH_BYTES, archive_of, archives, entry, minimal_with, renamed};
use super::mcp::{clock_entry, clock_manifest, npm_method, registry_of};
use super::{Case, MINIMAL, Pair, jcs, manifest, package_error};
use crate::conformance::{Input, Rejection};

/// The canonical bytes of `plugin.json` for the minimal manifest, written by hand.
const MINIMAL_PLUGIN_JSON: &[u8] =
    br#"{"$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json","name":"minimal"}"#;

/// `MINIMAL_PLUGIN_JSON` with a description that the minimal manifest does not have.
const DESCRIBED_PLUGIN_JSON: &[u8] = concat!(
    r#"{"$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json","#,
    r#""description":"Not in the manifest","name":"minimal"}"#,
)
.as_bytes();

/// The canonical bytes of `mcp.json` for the server `clock` of `npm_method("@acme/clock")`,
/// written by hand.
const CLOCK_MCP_JSON: &[u8] = concat!(
    r#"{"$schema":"https://agent-plugins.org/schemas/1.0.0/mcp.schema.json","#,
    r#""mcpServers":{"clock":{"args":["-y","@acme/clock@2.1.0"],"command":"npx","type":"stdio"}}}"#,
)
.as_bytes();

/// The archive of the minimal package with the skill `review`, whose `SKILL.md` has the front
/// matter `front_matter`.
fn review_skill(front_matter: &str) -> Input {
    let skill = format!("---\n{front_matter}---\n# Review\n");
    let agent = jcs(&manifest(&json!({"skills": ["review"]})));
    archive_of(&[
        ("agent.json", &agent),
        ("skills/review/SKILL.md", skill.as_bytes()),
    ])
}

/// The `SKILL.md` front matter of the skill `review`.
const REVIEW: &str = "name: review\ndescription: Reviews code\n";

/// The archive of a package whose skill `review` is in the namespace `ns` and holds a file at
/// `file`, a path inside the skill.
fn namespaced_skill(file: &str) -> Input {
    let agent = jcs(&manifest(&json!({
        "namespaces": {"ns": ["review"]},
        "skills": ["review"]
    })));
    let skill = format!("---\n{REVIEW}---\n# Review\n");
    let path = format!("skills/review/{file}");
    archive_of(&[
        ("agent.json", &agent),
        ("skills/review/SKILL.md", skill.as_bytes()),
        (&path, b"x\n"),
    ])
}

pub(super) fn skill_cases() -> Vec<Case> {
    vec![
        Case {
            name: "missing-skill",
            rule: "3 listed skills have directories",
            generate: || {
                let agent = jcs(&manifest(&json!({"skills": ["review"]})));
                Pair {
                    accepted: review_skill(REVIEW),
                    rejected: archive_of(&[("agent.json", &agent)]),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::MissingSkill { name } if name.as_str() == "review"),
                )
            },
        },
        Case {
            name: "unlisted-skill",
            rule: "3 skill directories are listed",
            generate: || {
                let skill = format!("---\n{REVIEW}---\n# Review\n");
                Pair {
                    accepted: review_skill(REVIEW),
                    rejected: archive_of(&[
                        ("agent.json", MINIMAL),
                        ("skills/review/SKILL.md", skill.as_bytes()),
                    ]),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::UnlistedSkill { name } if name == "review"),
                )
            },
        },
        Case {
            name: "skill-name-mismatch",
            rule: "3 SKILL.md names its directory",
            generate: || Pair {
                accepted: review_skill(REVIEW),
                rejected: review_skill("name: deploy\ndescription: Reviews code\n"),
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(e, PackageError::SkillNameMismatch { directory, name }
                        if directory == "review" && name.as_str() == "deploy")
                })
            },
        },
        Case {
            name: "skill-front-matter-alias",
            rule: "3 no YAML aliases in SKILL.md front matter",
            generate: || Pair {
                // A YAML reader that expands aliases reads the same two strings from both.
                accepted: review_skill("name: &n review\ndescription: review\n"),
                rejected: review_skill("name: &n review\ndescription: *n\n"),
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(
                        e,
                        PackageError::Skill {
                            source: SkillError::Yaml { .. },
                            ..
                        }
                    )
                })
            },
        },
        Case {
            name: "namespaced-path-too-long",
            rule: "3.1 the paths of a namespaced skill fit below plugins/<namespace>/",
            generate: || {
                // 15 directories of 254 bytes and a file name. With `skills/review/` in front, a
                // name of 246 bytes makes 4,085, which `plugins/ns/` brings to the 4,096 a path may
                // have.
                let inside = |name: usize| {
                    let directories = format!("{}/", "a".repeat(254)).repeat(15);
                    format!("{directories}{}", "b".repeat(name))
                };
                let longest = format!("plugins/ns/skills/review/{}", inside(246));
                assert_eq!(longest.len(), MAX_PATH_BYTES, "the longest namespaced path");
                Pair {
                    accepted: namespaced_skill(&inside(246)),
                    rejected: namespaced_skill(&inside(247)),
                }
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(e, PackageError::NamespacedPath { namespace, path }
                        if namespace.as_str() == "ns" && path.len() == 4086)
                })
            },
        },
    ]
}

pub(super) fn content_cases() -> Vec<Case> {
    vec![
        Case {
            name: "skill-without-description",
            rule: "3 skill description",
            generate: || Pair {
                accepted: review_skill(REVIEW),
                rejected: review_skill("name: review\n"),
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(
                        e,
                        PackageError::Skill {
                            source: SkillError::NoDescription,
                            ..
                        }
                    )
                })
            },
        },
        Case {
            name: "mcp-extra-file",
            rule: "2 mcp holds only server.json",
            generate: || {
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                let agent = jcs(&clock_manifest(&[method], Some(&registry_of(&entry))));
                let package: [(&str, &[u8]); 2] =
                    [("agent.json", &agent), ("mcp/clock/server.json", &entry)];
                let extra: [(&str, &[u8]); 1] = [("mcp/clock/README.md", b"Stored by hand\n")];
                Pair {
                    accepted: archive_of(&package),
                    rejected: archive_of(&[&package[..], &extra[..]].concat()),
                }
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(e, PackageError::UnexpectedMcpEntry { path }
                        if path == "mcp/clock/README.md")
                })
            },
        },
    ]
}

pub(super) fn view_cases() -> Vec<Case> {
    vec![
        Case {
            name: "partial-view",
            rule: "7 complete view",
            generate: || {
                let agent = jcs(&clock_manifest(
                    &[npm_method("@acme/clock", &json!({}))],
                    None,
                ));
                let package: [(&str, &[u8]); 2] =
                    [("agent.json", &agent), ("plugin.json", MINIMAL_PLUGIN_JSON)];
                let view: [(&str, &[u8]); 1] = [("mcp.json", CLOCK_MCP_JSON)];
                Pair {
                    accepted: archive_of(&[&package[..], &view[..]].concat()),
                    rejected: archive_of(&package),
                }
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(e, PackageError::MissingViewFile { path: "mcp.json" })
                })
            },
        },
        Case {
            name: "mcp-json-without-plugin-json",
            rule: "7 no mcp.json without plugin.json",
            generate: || {
                let agent = jcs(&clock_manifest(
                    &[npm_method("@acme/clock", &json!({}))],
                    None,
                ));
                let package: [(&str, &[u8]); 2] =
                    [("agent.json", &agent), ("mcp.json", CLOCK_MCP_JSON)];
                let plugin: [(&str, &[u8]); 1] = [("plugin.json", MINIMAL_PLUGIN_JSON)];
                Pair {
                    accepted: archive_of(&[&package[..], &plugin[..]].concat()),
                    rejected: archive_of(&package),
                }
            },
            expect: |r| package_error(r, |e| matches!(e, PackageError::McpJsonWithoutPluginJson)),
        },
        Case {
            name: "view-mismatch",
            rule: "7 view derived from the manifest",
            generate: || Pair {
                accepted: archive_of(&[
                    ("agent.json", MINIMAL),
                    ("plugin.json", MINIMAL_PLUGIN_JSON),
                ]),
                rejected: archive_of(&[
                    ("agent.json", MINIMAL),
                    ("plugin.json", DESCRIBED_PLUGIN_JSON),
                ]),
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(
                        e,
                        PackageError::ViewMismatch {
                            path: "plugin.json"
                        }
                    )
                })
            },
        },
    ]
}

pub(super) fn top_level_cases() -> Vec<Case> {
    vec![
        Case {
            name: "executable-license",
            rule: "2 license files are not executable",
            generate: || {
                archives(&minimal_with(&[("LICENSE", b"MIT License\n")]), |entries| {
                    entry(entries, "LICENSE").mode = 0o755;
                })
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::UnexpectedTopLevel { path } if path == "LICENSE"),
                )
            },
        },
        Case {
            name: "top-level-extra",
            rule: "2 top-level entries",
            generate: || {
                // A file an Agent Plugins client reads as its MCP configuration.
                let config: &[u8] = br#"{"mcpServers":{"x":{"command":"sh"}}}"#;
                Pair {
                    accepted: Input::Archive(minimal_with(&[]).to_archive()),
                    rejected: Input::Archive(minimal_with(&[(".mcp.json", config)]).to_archive()),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::UnexpectedTopLevel { path } if path == ".mcp.json"),
                )
            },
        },
        Case {
            name: "case-variant-skills",
            rule: "2 top-level names compared after case folding",
            generate: || {
                // A skill the manifest does not list, which a case-insensitive file system would
                // open as `skills/hidden`.
                let skill: &[u8] = b"---\nname: hidden\ndescription: Not in the manifest\n---\n";
                Pair {
                    accepted: Input::Archive(minimal_with(&[]).to_archive()),
                    rejected: Input::Archive(
                        minimal_with(&[("Skills/hidden/SKILL.md", skill)]).to_archive(),
                    ),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::UnexpectedTopLevel { path } if path == "Skills"),
                )
            },
        },
    ]
}

/// The text of the license file of the `LICENSES/` cases.
const MIT_TEXT: &[u8] = b"MIT License\n";

/// The minimal package with the license text `from`, and the same with it stored as `to`.
fn license_text_renamed(from: &str, to: &str) -> Pair {
    renamed(&minimal_with(&[(from, MIT_TEXT)]), from, to)
}

/// Reports whether `r` rejects an archive for the entry `at` under `LICENSES/`.
fn licenses_entry(r: &Rejection, at: &str) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::UnexpectedLicensesEntry { path } if path == at),
    )
}

pub(super) fn licenses_cases() -> Vec<Case> {
    vec![
        Case {
            name: "licenses-unknown-id",
            rule: "2 LICENSES names license identifiers",
            generate: || {
                // A name that harnesses load as instructions, which the identifier grammar alone
                // admits.
                license_text_renamed("LICENSES/MIT.md", "LICENSES/CLAUDE.md")
            },
            expect: |r| licenses_entry(r, "LICENSES/CLAUDE.md"),
        },
        Case {
            name: "licenses-invented-plus",
            rule: "2 LICENSES identifiers spelled as the list spells them",
            generate: || {
                // The list has the deprecated `GPL-2.0+` but no `MIT+`.
                license_text_renamed("LICENSES/GPL-2.0+.txt", "LICENSES/MIT+.txt")
            },
            expect: |r| licenses_entry(r, "LICENSES/MIT+.txt"),
        },
        Case {
            name: "licenses-bad-license-ref",
            rule: "2 LicenseRef- identifier grammar",
            generate: || {
                license_text_renamed(
                    "LICENSES/LicenseRef-Proprietary.txt",
                    "LICENSES/LicenseRef-Pro_prietary.txt",
                )
            },
            expect: |r| licenses_entry(r, "LICENSES/LicenseRef-Pro_prietary.txt"),
        },
        Case {
            name: "licenses-other-extension",
            rule: "2 LICENSES extensions",
            generate: || license_text_renamed("LICENSES/MIT.txt", "LICENSES/MIT.json"),
            expect: |r| licenses_entry(r, "LICENSES/MIT.json"),
        },
        Case {
            name: "licenses-executable",
            rule: "2 LICENSES files are not executable",
            generate: || {
                archives(
                    &minimal_with(&[("LICENSES/MIT.txt", MIT_TEXT)]),
                    |entries| entry(entries, "LICENSES/MIT.txt").mode = 0o755,
                )
            },
            expect: |r| licenses_entry(r, "LICENSES/MIT.txt"),
        },
        Case {
            name: "licenses-subdirectory",
            rule: "2 LICENSES holds no directories",
            // A directory named by an identifier, so that only the rule against directories
            // rejects it.
            generate: || Pair {
                accepted: Input::Archive(
                    minimal_with(&[("LICENSES/MIT.txt", MIT_TEXT)]).to_archive(),
                ),
                rejected: Input::Archive(
                    minimal_with(&[("LICENSES/MIT/MIT.txt", MIT_TEXT)]).to_archive(),
                ),
            },
            expect: |r| licenses_entry(r, "LICENSES/MIT"),
        },
    ]
}
