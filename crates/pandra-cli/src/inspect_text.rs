//! What `agent inspect` shows of an agent as text, and the block of what a base contributes,
//! which `add` and `lock` show too.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use pandra_console::display::{
    approval_parts, approval_word, base_part_label, base_part_name, base_skill_namespaces,
    component_source, dependency_source, identity_text, inherited_instructions_note, input_cells,
    method_parts, skill_rows, text_head_lines,
};
use pandra_package::{Component, Dependency, Manifest, ShellCommand, Untrusted};
use pandra_protocol::{
    BasePart, BasePartKind, BaseReportDocument, InspectDocument, InspectedInput,
    InspectedMcpServer, PartFate, RegistryNameState, SkillSummary,
};
use serde::Deserialize as _;

use pandra_ops::{
    Coloring, Columns, Destination, Row, RowLabel, SectionHeading, ServerBlock, ServerRows,
    SkillNamespaces, change_entry, removed_line, section_text, tools_line,
};

use crate::plugin::marked_hooks_text;
use crate::provenance::provenance_fields;
use crate::render::{KvSection, column_width, comma_list};

/// The narrowest column of `agent inspect`'s rows, which a longer label widens.
const INSPECT_LABEL_WIDTH: usize = 14;

/// What `agent inspect` shows of `document` as text, its changes colored as `coloring` says.
///
/// # Panics
///
/// When `document` does not carry a package's manifest, which `agent_inspect` always puts there.
pub(crate) fn inspect_text(document: &InspectDocument, coloring: Coloring) -> String {
    let agent = &document.agent;
    let manifest = Manifest::deserialize(&agent.manifest)
        .expect("an inspect document carries the manifest of a package");
    let namespaces = SkillNamespaces::from_manifest(&manifest);
    let mut fields = KvSection::new("", 2).min_width(INSPECT_LABEL_WIDTH);
    for (label, key) in [
        ("Name", "name"),
        ("Version", "version"),
        ("Description", "description"),
    ] {
        if let Some(value) = agent.manifest.get(key).and_then(|value| value.as_str()) {
            fields.push(label, Untrusted(value).to_string());
        }
    }
    if let Some(reference) = &document.named_reference {
        fields.push("Reference", Untrusted(reference).to_string());
    }
    fields.push("Digest", agent.package_digest.to_string());
    for (label, value) in provenance_fields(manifest.provenance.as_ref()) {
        fields.push(label, value);
    }
    // With several identities, each runs under its own approval.
    let several = agent.identities.len() > 1;
    if !agent.identities.is_empty() {
        let identities =
            agent
                .identities
                .iter()
                .map(|identity| match approval_word(&identity.approval) {
                    Some(word) if several => format!("{} ({word})", identity_text(identity)),
                    _ => identity_text(identity),
                });
        fields.push("Identities", comma_list(identities, ", "));
    }
    if let Some((word, rest)) = approval_parts(&agent.approval, &namespaces) {
        fields.push("Approval", format!("{word}{rest}"));
    }
    // The rows the approval summary shows, named as it names them.
    if let Some(tools) = tools_line(&document.skills, &namespaces) {
        fields.push("Pre-approved tools", tools);
    }
    if let Some(removed) = removed_line(&document.removed, &namespaces) {
        fields.push("Removed from skills", removed);
    }
    // Each hook on a row of its own, the later ones under the first, marked when the
    // configuration turns them off. The mark comes before the hook's event, which Pandra writes,
    // so no text of the package can forge it: a hook's path may end in "(off)", never begin with it.
    let mark = if document.hooks_off { "(off) " } else { "" };
    for (at, hook) in document.hooks.iter().enumerate() {
        let label = if at == 0 { "Hooks" } else { "" };
        fields.push(label, format!("{mark}{}", ShellCommand(&hook.line())));
    }
    let mut text = String::new();
    fields.write_to(&mut text);
    inspect_components(&mut text, document, &manifest, &namespaces);
    // What the fetch found when it checked each server's registry entry.
    let checked = agent
        .identities
        .iter()
        .find_map(|identity| identity.registry_names.as_ref());
    inspect_mcp_servers(&mut text, &document.mcp_servers, checked);
    inspect_environment(&mut text, &document.environment);
    if !agent.approval.changes.is_empty() {
        text.push_str("\nChanges that need approval\n");
        for change in &agent.approval.changes {
            for line in change_entry(change, &namespaces, 2, coloring) {
                let _ = writeln!(text, "{line}");
            }
        }
    }
    if let Some(base) = &document.base {
        text.push_str(&base_text(base, BaseHeading::WithDigest));
    }
    text
}

/// A line of a component section: the component as shown, indented, and the source beside it
/// for a component from outside the project.
type ComponentLine = (String, Option<String>);

/// A line of a component section.
enum SectionLine {
    /// A component, whose source, when it has one, is aligned in the section's column.
    Component(ComponentLine),
    /// A line of a component's text, which takes no part in the column.
    Text(String),
}

/// The `Instructions`, `Prompt`, and `Skills` sections, each component with its source
/// from the manifest's provenance in one column; a section with no component is left out.
fn inspect_components(
    text: &mut String,
    document: &InspectDocument,
    manifest: &Manifest,
    namespaces: &SkillNamespaces,
) {
    let dependencies = manifest
        .provenance
        .as_ref()
        .map_or(&[][..], |provenance| &provenance.dependencies);
    // Each section with its heading, or none for a single line.
    let mut sections: Vec<(Option<String>, Vec<SectionLine>)> = Vec::new();

    if let Some(instructions) = &document.instructions {
        // The provenance lists only the parts from outside the project, by position; the
        // project's own parts are where the `Source` row says.
        let mut lines = text_head(instructions);
        lines.extend(
            dependencies
                .iter()
                .filter(|dependency| dependency.component == Component::Instructions)
                .map(|dependency| {
                    let position = dependency.index.map_or(0, |index| u64::from(index) + 1);
                    SectionLine::Component((
                        format!("  #{position}"),
                        Some(dependency_source(dependency)),
                    ))
                }),
        );
        let heading = format!("Instructions ({} bytes)", instructions.len());
        sections.push((Some(heading), lines));
    }
    let skills = skill_lines(&document.skills, dependencies, namespaces);
    // The prompt's line, which carries its size, is left out of the column's width so
    // that it does not push the other sections' sources right; it takes the column when it fits.
    let width = column_width(
        sections
            .iter()
            .flat_map(|(_, lines)| lines)
            .filter_map(|line| match line {
                SectionLine::Component((label, _)) => Some(label.as_str()),
                SectionLine::Text(_) => None,
            })
            .chain(skills.iter().map(|(label, _)| label.as_str())),
    ) + 2;
    if let Some(prompt) = &document.prompt {
        let mut lines = vec![SectionLine::Component((
            format!("Prompt ({} bytes)", prompt.len()),
            component_source(dependencies, Component::Prompt, None),
        ))];
        lines.extend(text_head(prompt));
        sections.push((None, lines));
    }
    if !skills.is_empty() {
        sections.push((
            Some("Skills".to_owned()),
            skills.into_iter().map(SectionLine::Component).collect(),
        ));
    }
    for (heading, lines) in sections {
        text.push('\n');
        if let Some(heading) = heading {
            let _ = writeln!(text, "{heading}");
        }
        for line in lines {
            let _ = match line {
                SectionLine::Component((label, Some(source))) => {
                    let width = width.max(label.chars().count() + 2);
                    writeln!(text, "{label:<width$}{source}")
                }
                SectionLine::Component((label, None)) | SectionLine::Text(label) => {
                    writeln!(text, "{label}")
                }
            };
        }
    }
}

/// The first lines of `text` that are not blank, trimmed, indented, and escaped, then `… N more
/// lines` when more follow.
fn text_head(text: &str) -> Vec<SectionLine> {
    text_head_lines(text)
        .into_iter()
        .map(|line| SectionLine::Text(format!("  {}", line.text)))
        .collect()
}

/// The lines of the `Skills` section, formatted from [`skill_rows`].
fn skill_lines(
    skills: &[SkillSummary],
    dependencies: &[Dependency],
    namespaces: &SkillNamespaces,
) -> Vec<ComponentLine> {
    skill_rows(skills, dependencies, namespaces)
        .into_iter()
        .map(|row| {
            (
                format!("{}{}", " ".repeat(row.indent), row.label),
                row.source,
            )
        })
        .collect()
}

/// The MCP servers `agent inspect` shows, each as a block: what it is, with what the fetch found
/// when it checked the server's registry entry, as `checked` holds it; where its default method
/// runs or connects; `Required:` for a required server; each execution method with whether it can
/// run and why not; and the inputs it declares, in columns aligned over every server. The identity
/// and the reasons come escaped, as messages show them.
fn inspect_mcp_servers(
    text: &mut String,
    servers: &[InspectedMcpServer],
    checked: Option<&BTreeMap<String, RegistryNameState>>,
) {
    let inputs: Vec<Vec<Vec<String>>> = servers
        .iter()
        .map(|server| server.inputs.iter().map(input_cells).collect())
        .collect();
    let columns = Columns::over(inputs.iter().flatten().map(Vec::as_slice));
    let blocks: Vec<ServerBlock> = servers
        .iter()
        .zip(&inputs)
        .map(|(server, inputs)| {
            let required = server
                .required
                .then(|| Row::one(RowLabel::Required, "yes".to_owned()));
            let methods = server
                .methods
                .iter()
                .map(|method| {
                    let (id, state) = method_parts(method);
                    format!("{id}  {state}")
                })
                .collect();
            let inputs = inputs.iter().map(|cells| columns.line(cells)).collect();
            ServerBlock {
                name: server.name.clone(),
                note: None,
                rows: ServerRows {
                    check: checked
                        .and_then(|checked| checked.get(&server.name))
                        .cloned(),
                    destination: server.shown.as_ref().map(Destination::of_summary),
                    extra: required
                        .into_iter()
                        .chain([
                            Row {
                                label: RowLabel::Methods,
                                items: methods,
                            },
                            Row {
                                label: RowLabel::Inputs,
                                items: inputs,
                            },
                        ])
                        .collect(),
                    ..ServerRows::of_identity(&server.identity)
                },
            }
        })
        .collect();
    text.push_str(&section_text(SectionHeading::McpServers, &blocks));
}

/// The environment variables `agent inspect` shows: each declaration the author wrote, with no
/// value, so a user sees which environment variables the agent expects, in the columns of a
/// server's inputs, aligned over the section.
fn inspect_environment(text: &mut String, environment: &[InspectedInput]) {
    if environment.is_empty() {
        return;
    }
    let rows: Vec<Vec<String>> = environment.iter().map(input_cells).collect();
    let columns = Columns::over(rows.iter().map(Vec::as_slice));
    text.push_str("\nEnvironment variables\n");
    for cells in &rows {
        let _ = writeln!(text, "  {}", columns.line(cells));
    }
}

/// The columns of a label in a base's block.
const BASE_LABEL_WIDTH: usize = 21;

/// The columns a longer label of a base's block leaves before what follows it.
const BASE_LABEL_GAP: usize = 3;

/// How a base's block is headed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseHeading {
    /// `Base <source> (<short digest>)`, as `agent inspect` names the package.
    WithDigest,
    /// `Base <source>`, after `add` and `lock`, whose lockfile lines show the pin.
    SourceOnly,
}

/// The block of what a base contributes: a heading as `heading` says, the parts inherited,
/// replaced by the project, and left out, and, after `add` and `lock`, the MCP servers it brings.
pub(crate) fn base_text(base: &BaseReportDocument, heading: BaseHeading) -> String {
    let mut text = match heading {
        BaseHeading::WithDigest => format!(
            "\nBase {} ({})\n",
            Untrusted(&base.source),
            base.digest.short()
        ),
        BaseHeading::SourceOnly => format!("\nBase {}\n", Untrusted(&base.source)),
    };
    // A base's skills are named under their namespaces, as Pandra names a skill everywhere.
    let namespaces = base_skill_namespaces(base);
    group(&mut text, "inherited", &inherited_lines(base, &namespaces));
    for (fate, heading) in [
        (PartFate::Replaced, "replaced by this project"),
        (PartFate::LeftOut, "left out"),
    ] {
        group(&mut text, heading, &cause_lines(base, fate, &namespaces));
    }
    marked_hooks_text(&mut text, &base.hooks);
    for dir in &base.hook_files_changed {
        let _ = writeln!(
            text,
            "  hooks: the files of {} changed since the previous pin",
            Untrusted(dir)
        );
    }
    servers_brought(&mut text, base);
    text
}

/// The lines of the parts the agent inherits from `base`.
fn inherited_lines(base: &BaseReportDocument, namespaces: &SkillNamespaces) -> Vec<String> {
    let inherited: Vec<&BasePart> = base
        .parts
        .iter()
        .filter(|part| part.fate == PartFate::Inherited)
        .collect();
    let mut lines = Vec::new();
    for part in &inherited {
        match part.kind {
            BasePartKind::Instructions => {
                lines.push(match inherited_instructions_note(base.own_instructions) {
                    None => "instructions".to_owned(),
                    Some(note) => format!("{:<BASE_LABEL_WIDTH$}{note}", "instructions"),
                });
            }
            BasePartKind::Prompt => lines.push("prompt".to_owned()),
            BasePartKind::Skill
            | BasePartKind::McpServer
            | BasePartKind::Env
            | BasePartKind::Hook => {}
        }
    }
    for (kind, label) in [
        (BasePartKind::Skill, "skills"),
        (BasePartKind::McpServer, "MCP servers"),
        (BasePartKind::Env, "env"),
    ] {
        let names: Vec<String> = inherited
            .iter()
            .filter(|part| part.kind == kind)
            .map(|part| base_part_name(part, namespaces))
            .collect();
        if !names.is_empty() {
            lines.push(format!("{label:<BASE_LABEL_WIDTH$}{}", names.join(", ")));
        }
    }
    // One hook a line, under the label; after `add` and `lock`, the marked list shows them.
    if base.hooks.is_empty() {
        let hooks = inherited.iter().filter_map(|part| part.hook.as_ref());
        for (index, hook) in hooks.enumerate() {
            let label = if index == 0 { "hooks" } else { "" };
            lines.push(format!(
                "{label:<BASE_LABEL_WIDTH$}{}",
                ShellCommand(&hook.line())
            ));
        }
    }
    lines
}

/// The lines of the parts of `base` with `fate`, each with the table or key that causes it.
fn cause_lines(
    base: &BaseReportDocument,
    fate: PartFate,
    namespaces: &SkillNamespaces,
) -> Vec<String> {
    let mut section = KvSection::new("", BASE_LABEL_GAP).min_width(BASE_LABEL_WIDTH);
    for part in base.parts.iter().filter(|part| part.fate == fate) {
        let cause = Untrusted(part.cause.as_deref().unwrap_or_default());
        let line = part
            .line
            .map_or_default(|line| format!(" (pandra.toml:{line})"));
        section.push(base_part_label(part, namespaces), format!("{cause}{line}"));
    }
    section.into_lines()
}

/// The MCP servers the base brings, after `add` and `lock`, each a block, its name followed by
/// ` (new)` when the previous pin lacked it or showed other rows for it.
fn servers_brought(text: &mut String, base: &BaseReportDocument) {
    let blocks: Vec<ServerBlock> = base
        .servers
        .iter()
        .map(|inherited| ServerBlock {
            name: inherited.server.name.clone(),
            note: inherited.new.then_some(" (new)"),
            rows: ServerRows::of_summary(&inherited.server),
        })
        .collect();
    text.push_str(&section_text(SectionHeading::BaseBrings, &blocks));
}

/// A group of a base's block: its heading and its lines, when it has any.
fn group(text: &mut String, heading: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(text, "  {heading}:");
    for line in lines {
        let _ = writeln!(text, "    {line}");
    }
}

#[cfg(test)]
mod tests;
