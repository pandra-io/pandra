//! An agent's package, under its parts in its pane: the fields and sections of `pandra agent
//! inspect`, in its order, laid out for the pane from the document `agent_inspect` returns, each
//! text escaped as `agent inspect` escapes the same field.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use pandra_ops::{
    BuiltProject, Context, InspectForm, InspectRequest, SkillNamespaces, agent_inspect,
    agent_inspect_built, change_line, mcp_server_text,
};
use pandra_package::{
    Component, Dependency, Escaped, Manifest, ShellCommand, ShownCommand, Untrusted,
};
use pandra_protocol::{
    ApprovalChange, ApprovalDetail, ApprovalState, BasePart, BasePartKind, BaseReportDocument,
    ChangeKind, CommandLine, InspectDocument, InspectedInput, InspectedMcpServer, PartFate,
    RegistryNameState, ServerSummary,
};
use ratatui::text::{Line, Span};
use serde::Deserialize as _;

use crate::display::{
    approval_parts, approval_word as approval_state_word, base_part_label, base_skill_namespaces,
    base_text, component_source, dependency_source, identity_text, inherited_instructions_note,
    input_cells, method_parts, skill_rows, source_text, text_head_lines,
};
use crate::style::{Styles, Tone};
use crate::text::{ErrorView, wrap_words};

/// The narrowest column of the fields' values, which a longer label widens, as `agent inspect`'s.
const FIELD_WIDTH: usize = 14;

/// The column of a server's or a base's rows' values, after their labels.
const ROW_COLUMN: usize = 18;

/// A piece of a row's value and what it says, which its color shows.
pub(crate) type Piece = (String, Tone);

/// Whether a line of a change is the approved revision's or this one's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeMark {
    Removed,
    Added,
}

/// A row of the package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackageRow {
    /// A section's title, bold.
    Title(String),
    /// A field: its label, and its value at the fields' column.
    Field {
        label: &'static str,
        value: Vec<Piece>,
    },
    /// A row of a section at `indent`, with a label and its value at [`ROW_COLUMN`], or, without a
    /// label, its text: a field's later item when `indent` is the fields' column.
    Item {
        indent: usize,
        label: Option<&'static str>,
        value: Vec<Piece>,
    },
    /// A line of a change, its mark first.
    Change {
        mark: ChangeMark,
        text: String,
    },
    /// A line of a text that says what it leaves out, a line cut at 200 characters or the row
    /// `… N more lines`, at `indent`, which opens the whole text.
    Cut {
        indent: usize,
        text: String,
        whole: Whole,
    },
    Blank,
}

/// The whole of the instructions or the prompt, held once for each of its cut rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Whole {
    /// `Instructions` or `Prompt`.
    pub(crate) title: &'static str,
    /// The text as `agent inspect`'s operation returned it, not escaped.
    pub(crate) text: Arc<str>,
}

/// A piece of plain text.
pub(crate) fn plain(text: impl Into<String>) -> Vec<Piece> {
    vec![(text.into(), Tone::Plain)]
}

/// A section's line of text at `indent`.
pub(crate) fn line(indent: usize, text: impl Into<String>) -> PackageRow {
    PackageRow::Item {
        indent,
        label: None,
        value: plain(text),
    }
}

/// A server's or a base's row with `label` at four columns.
fn labeled(label: &'static str, value: Vec<Piece>) -> PackageRow {
    PackageRow::Item {
        indent: 4,
        label: Some(label),
        value,
    }
}

/// The rows of `document`, in `agent inspect`'s order.
///
/// # Panics
///
/// When `document` does not carry a package's manifest, which `agent_inspect` always puts there.
pub(crate) fn package_rows(document: &InspectDocument) -> Vec<PackageRow> {
    let agent = &document.agent;
    let manifest = Manifest::deserialize(&agent.manifest)
        .expect("an inspect document carries the manifest of a package");
    let namespaces = SkillNamespaces::from_manifest(&manifest);
    let mut fields: Vec<(&'static str, Vec<Vec<Piece>>)> = Vec::new();
    for (label, key) in [
        ("Name", "name"),
        ("Version", "version"),
        ("Description", "description"),
    ] {
        if let Some(value) = agent.manifest.get(key).and_then(|value| value.as_str()) {
            fields.push((label, vec![plain(Untrusted(value).to_string())]));
        }
    }
    if let Some(reference) = &document.named_reference {
        fields.push(("Reference", vec![plain(Untrusted(reference).to_string())]));
    }
    fields.push(("Digest", vec![plain(agent.package_digest.to_string())]));
    let provenance = manifest.provenance.as_ref();
    if let Some(source) = provenance.and_then(|provenance| provenance.source.as_ref()) {
        fields.push(("Source", vec![plain(source_text(source))]));
    }
    if let Some(base) = provenance.and_then(|provenance| provenance.base.as_ref()) {
        fields.push(("Base", vec![plain(base_text(base))]));
    }
    // With several identities, each runs under its own approval.
    let several = agent.identities.len() > 1;
    let identities: Vec<Vec<Piece>> = agent
        .identities
        .iter()
        .map(|identity| match approval_word(&identity.approval) {
            Some((word, tone)) if several => vec![
                (format!("{} (", identity_text(identity)), Tone::Plain),
                (word.to_owned(), tone),
                (")".to_owned(), Tone::Plain),
            ],
            _ => plain(identity_text(identity)),
        })
        .collect();
    if !identities.is_empty() {
        fields.push(("Identities", identities));
    }
    if let Some(approval) = approval_value(&agent.approval, &namespaces) {
        fields.push(("Approval", vec![approval]));
    }
    let tools = tool_items(document, &namespaces);
    if !tools.is_empty() {
        fields.push(("Pre-approved tools", tools));
    }
    let removed = removed_items(document, &namespaces);
    if !removed.is_empty() {
        fields.push(("Removed from skills", removed));
    }
    if !document.hooks.is_empty() {
        let hooks = document.hooks.iter();
        let hooks = hooks.map(|hook| plain(ShellCommand(&hook.line()).to_string()));
        fields.push(("Hooks", hooks.collect()));
    }
    let column = field_column(fields.iter().map(|(label, _)| *label));
    let mut rows = Vec::new();
    for (label, items) in fields {
        field(&mut rows, label, items, column);
    }
    let dependencies = provenance.map_or(&[][..], |provenance| &provenance.dependencies);
    component_rows(&mut rows, document, dependencies, &namespaces);
    server_rows(&mut rows, document);
    if !document.environment.is_empty() {
        rows.extend([
            PackageRow::Blank,
            PackageRow::Title("Environment variables".to_owned()),
        ]);
        rows.extend(
            document
                .environment
                .iter()
                .map(|var| line(2, input_cells(var).join("  "))),
        );
    }
    change_rows(&mut rows, &agent.approval.changes, &namespaces);
    if let Some(base) = &document.base {
        base_rows(&mut rows, base);
    }
    rows
}

/// The column of the fields' values beside `labels`, as [`lines`] lays the fields out.
pub(crate) fn field_column<'a>(labels: impl IntoIterator<Item = &'a str>) -> usize {
    labels
        .into_iter()
        .map(|label| label.len() + 2)
        .fold(FIELD_WIDTH, usize::max)
}

/// The field `label` with `items`, the first beside it and each later one at `column`, the
/// fields' column [`field_column`] gives.
pub(crate) fn field(
    rows: &mut Vec<PackageRow>,
    label: &'static str,
    items: Vec<Vec<Piece>>,
    column: usize,
) {
    let mut items = items.into_iter();
    rows.push(PackageRow::Field {
        label,
        value: items.next().unwrap_or_default(),
    });
    rows.extend(items.map(|value| PackageRow::Item {
        indent: column,
        label: None,
        value,
    }));
}

/// The tone of an approval state.
fn approval_tone(state: ApprovalState) -> Tone {
    match state {
        ApprovalState::Approved | ApprovalState::Covered => Tone::Ready,
        ApprovalState::NeedsApproval | ApprovalState::NotApproved => Tone::Waiting,
        ApprovalState::NotApplicable => Tone::Plain,
    }
}

/// The word of an approval's state, toned as a state, or `None` where none applies.
fn approval_word(approval: &ApprovalDetail) -> Option<(&'static str, Tone)> {
    approval_state_word(approval).map(|word| (word, approval_tone(approval.state)))
}

/// The `Approval` field: its word toned, then its date or its first change.
fn approval_value(approval: &ApprovalDetail, namespaces: &SkillNamespaces) -> Option<Vec<Piece>> {
    let (word, rest) = approval_parts(approval, namespaces)?;
    Some(vec![
        (word.to_owned(), approval_tone(approval.state)),
        (rest, Tone::Plain),
    ])
}

/// Each skill's pre-approved tools, as the approval summary names them.
fn tool_items(document: &InspectDocument, namespaces: &SkillNamespaces) -> Vec<Vec<Piece>> {
    document
        .skills
        .iter()
        .filter_map(|skill| {
            let entries = match &skill.allowed_tools {
                Some(entries) if entries.is_empty() => return None,
                Some(entries) => entries
                    .iter()
                    .map(|entry| Untrusted(entry).to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                None => "(cannot be read)".to_owned(),
            };
            Some(plain(format!(
                "{}: {entries}",
                Untrusted(namespaces.shown(&skill.name))
            )))
        })
        .collect()
}

/// What was removed from each skill, the skills in the order they come.
fn removed_items(document: &InspectDocument, namespaces: &SkillNamespaces) -> Vec<Vec<Piece>> {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for item in &document.removed {
        let (skill, word) = match item {
            pandra_protocol::RemovedItem::Hooks { skill } => (skill.as_str(), "hooks"),
            pandra_protocol::RemovedItem::OpenAiYaml { skill } => {
                (skill.as_str(), "agents/openai.yaml")
            }
            pandra_protocol::RemovedItem::PluginManifest { skill } => {
                (skill.as_str(), "plugin manifests")
            }
        };
        match groups.iter_mut().find(|(name, _)| *name == skill) {
            Some((_, words)) => words.push(word),
            None => groups.push((skill, vec![word])),
        }
    }
    groups
        .into_iter()
        .map(|(skill, words)| {
            plain(format!(
                "{}: {}",
                Untrusted(namespaces.shown(skill)),
                words.join(", ")
            ))
        })
        .collect()
}

/// `text`'s first lines, as `agent inspect` bounds them, each escaped; a line that leaves some of
/// `text` out opens it whole, under `title`.
fn head_rows(text: &str, title: &'static str) -> Vec<PackageRow> {
    let whole = Whole {
        title,
        text: Arc::from(text),
    };
    text_head_lines(text)
        .into_iter()
        .map(|head| {
            if head.cut {
                PackageRow::Cut {
                    indent: 2,
                    text: head.text,
                    whole: whole.clone(),
                }
            } else {
                line(2, head.text)
            }
        })
        .collect()
}

/// The instructions, the prompt, and the skills, each part from outside the project with
/// its source.
fn component_rows(
    rows: &mut Vec<PackageRow>,
    document: &InspectDocument,
    dependencies: &[Dependency],
    namespaces: &SkillNamespaces,
) {
    if let Some(instructions) = &document.instructions {
        rows.extend([
            PackageRow::Blank,
            PackageRow::Title(format!("Instructions ({} bytes)", instructions.len())),
        ]);
        rows.extend(head_rows(instructions, "Instructions"));
        for dependency in dependencies
            .iter()
            .filter(|dependency| dependency.component == Component::Instructions)
        {
            let position = dependency.index.map_or(0, |index| u64::from(index) + 1);
            rows.push(line(
                2,
                format!("#{position}  {}", dependency_source(dependency)),
            ));
        }
    }
    if let Some(prompt) = &document.prompt {
        rows.extend([
            PackageRow::Blank,
            PackageRow::Title(format!("Prompt ({} bytes)", prompt.len())),
        ]);
        if let Some(source) = component_source(dependencies, Component::Prompt, None) {
            rows.push(line(2, source));
        }
        rows.extend(head_rows(prompt, "Prompt"));
    }
    if document.skills.is_empty() {
        return;
    }
    rows.extend([PackageRow::Blank, PackageRow::Title("Skills".to_owned())]);
    for skill in skill_rows(&document.skills, dependencies, namespaces) {
        let text = match skill.source {
            Some(source) => format!("{}  {source}", skill.label),
            None => skill.label,
        };
        rows.push(line(skill.indent, text));
    }
}

/// What the fetch's check of a server's registry entry found, as `agent inspect` says it.
fn check_sentence(state: &RegistryNameState) -> &'static str {
    match state {
        RegistryNameState::Verified => "the registry serves this entry (checked when fetched)",
        RegistryNameState::Differs => {
            "the registry did not serve this entry for its name and version (checked when fetched)"
        }
        RegistryNameState::NotVerified { .. } => {
            "not checked: the registry could not be asked when fetched"
        }
    }
}

/// Where a server connects or what it runs: `URL:`, `Command:` and `Args:`, or `Method:` for one
/// Pandra cannot run.
fn destination_rows(server: &ServerSummary) -> Vec<PackageRow> {
    let shell = |words: &[String]| ShownCommand(CommandLine::new(words).render()).to_string();
    let command = server
        .destination
        .command
        .as_deref()
        .and_then(<[String]>::split_first);
    match (&server.destination.url, command) {
        (Some(url), _) => {
            let unsupported = if server.supported {
                ""
            } else {
                " (unsupported method)"
            };
            vec![labeled(
                "URL:",
                plain(format!("{}{unsupported}", Escaped(url))),
            )]
        }
        (None, Some((program, args))) => {
            let mut rows = vec![labeled(
                "Command:",
                plain(shell(std::slice::from_ref(program))),
            )];
            if !args.is_empty() {
                rows.push(labeled("Args:", plain(shell(args))));
            }
            rows
        }
        (None, None) => vec![labeled(
            "Method:",
            plain(format!("{} (unsupported)", Untrusted(&server.method))),
        )],
    }
}

/// Rows under `label`, the first beside it and each later one under its value.
pub(crate) fn listed(rows: &mut Vec<PackageRow>, label: &'static str, items: Vec<Vec<Piece>>) {
    for (index, value) in items.into_iter().enumerate() {
        rows.push(PackageRow::Item {
            indent: if index == 0 { 4 } else { ROW_COLUMN },
            label: (index == 0).then_some(label),
            value,
        });
    }
}

/// Each MCP server under its name: its identity, its registry and check, where it connects or what it
/// runs, whether it is required, its methods, and its inputs.
fn server_rows(rows: &mut Vec<PackageRow>, document: &InspectDocument) {
    if document.mcp_servers.is_empty() {
        return;
    }
    let checked = document
        .agent
        .identities
        .iter()
        .find_map(|identity| identity.registry_names.as_ref());
    rows.extend([
        PackageRow::Blank,
        PackageRow::Title("MCP servers".to_owned()),
    ]);
    for server in &document.mcp_servers {
        server_block(rows, server, checked);
    }
}

fn server_block(
    rows: &mut Vec<PackageRow>,
    server: &InspectedMcpServer,
    checked: Option<&BTreeMap<String, RegistryNameState>>,
) {
    rows.push(line(2, Untrusted(&server.name).to_string()));
    let (identity, registry) = mcp_server_text(&server.identity);
    listed(rows, "Server:", vec![plain(identity)]);
    let check = checked.and_then(|checked| checked.get(&server.name));
    listed(
        rows,
        "Registry:",
        registry
            .into_iter()
            .chain(check.map(|state| check_sentence(state).to_owned()))
            .map(plain)
            .collect(),
    );
    if let Some(shown) = &server.shown {
        rows.extend(destination_rows(shown));
    }
    if server.required {
        rows.push(labeled("Required:", plain("yes")));
    }
    let methods = server
        .methods
        .iter()
        .map(|method| {
            let (id, state) = method_parts(method);
            let tone = if method.supported {
                Tone::Ready
            } else {
                Tone::Failed
            };
            vec![(format!("{id}  "), Tone::Plain), (state, tone)]
        })
        .collect();
    listed(rows, "Methods:", methods);
    listed(
        rows,
        "Inputs:",
        server
            .inputs
            .iter()
            .map(|input| plain(input_cells(input).join("  ")))
            .collect(),
    );
}

/// The changes that need approval, each by its line, and a local server's arguments as the
/// approved revision's and this one's whenever the two lists differ.
pub(crate) fn change_rows(
    rows: &mut Vec<PackageRow>,
    changes: &[ApprovalChange],
    namespaces: &SkillNamespaces,
) {
    if changes.is_empty() {
        return;
    }
    rows.extend([
        PackageRow::Blank,
        PackageRow::Title("Changes that need approval".to_owned()),
    ]);
    for change in changes {
        match (&change.kind, &change.arguments) {
            (ChangeKind::ServerChanged, Some(arguments)) => {
                let server = Untrusted(change.server.as_deref().unwrap_or_default());
                rows.push(line(2, format!("server {server} changed:")));
                if arguments.before != arguments.after {
                    rows.push(PackageRow::Change {
                        mark: ChangeMark::Removed,
                        text: format!("arguments  {}", quoted(&arguments.before)),
                    });
                    rows.push(PackageRow::Change {
                        mark: ChangeMark::Added,
                        text: format!("arguments  {}", quoted(&arguments.after)),
                    });
                }
            }
            _ => rows.push(line(2, change_line(change, namespaces))),
        }
    }
}

/// A server's arguments, each quoted and escaped, or `none`.
fn quoted(arguments: &[String]) -> String {
    if arguments.is_empty() {
        return "none".to_owned();
    }
    arguments
        .iter()
        .map(|argument| format!("\"{}\"", Escaped(argument)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The base: its source and digest, the parts it brings, those the project replaced or left out,
/// and its servers.
fn base_rows(rows: &mut Vec<PackageRow>, base: &BaseReportDocument) {
    rows.extend([
        PackageRow::Blank,
        PackageRow::Title(format!(
            "Base {} ({})",
            Untrusted(&base.source),
            base.digest.short()
        )),
    ]);
    let namespaces = base_skill_namespaces(base);
    for (fate, heading) in [
        (PartFate::Inherited, "inherited:"),
        (PartFate::Replaced, "replaced by this project:"),
        (PartFate::LeftOut, "left out:"),
    ] {
        let parts: Vec<&BasePart> = base.parts.iter().filter(|part| part.fate == fate).collect();
        if parts.is_empty() {
            continue;
        }
        rows.push(line(2, heading));
        for part in parts {
            let what = if part.kind == BasePartKind::Instructions && fate == PartFate::Inherited {
                match inherited_instructions_note(base.own_instructions) {
                    Some(note) => format!("instructions  {note}"),
                    None => "instructions".to_owned(),
                }
            } else {
                base_part_label(part, &namespaces)
            };
            let cause = part
                .cause
                .as_deref()
                .map_or_default(|cause| format!("  {}", Untrusted(cause)));
            let at = part
                .line
                .map_or_default(|line| format!(" (pandra.toml:{line})"));
            rows.push(line(4, format!("{what}{cause}{at}")));
        }
    }
    if base.servers.is_empty() {
        return;
    }
    rows.push(line(2, "MCP servers the base brings:"));
    for inherited in &base.servers {
        let new = if inherited.new { " (new)" } else { "" };
        rows.push(line(
            4,
            format!("{}{new}", Untrusted(&inherited.server.name)),
        ));
        rows.extend(destination_rows(&inherited.server));
    }
}

/// The lines `rows` take within `width` columns, each value wrapped between words, its later lines
/// under the value, not under its label.
pub(crate) fn lines(
    rows: &[PackageRow],
    width: usize,
    styles: &Styles,
) -> (Vec<Line<'static>>, Vec<usize>) {
    let field_column = field_column(rows.iter().filter_map(|row| match row {
        PackageRow::Field { label, .. } => Some(*label),
        _ => None,
    }));
    let spans = |value: &[Piece]| -> Vec<Span<'static>> {
        value
            .iter()
            .map(|(text, tone)| Span::styled(text.clone(), styles.tone(*tone)))
            .collect()
    };
    let mut lines = Vec::new();
    // The row each line belongs to.
    let mut owners = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let (lead, indent, value): (String, usize, Vec<Span<'static>>) = match row {
            PackageRow::Title(title) => {
                lines.push(Line::styled(title.clone(), styles.heading));
                owners.resize(lines.len(), index);
                continue;
            }
            PackageRow::Blank => {
                lines.push(Line::from(""));
                owners.resize(lines.len(), index);
                continue;
            }
            PackageRow::Field { label, value } => (
                format!("{label:<field_column$}"),
                field_column,
                spans(value),
            ),
            PackageRow::Item {
                indent,
                label: Some(label),
                value,
            } => {
                let column = ROW_COLUMN.max(indent + label.len() + 2);
                (
                    format!(
                        "{}{label:<width$}",
                        " ".repeat(*indent),
                        width = column - indent
                    ),
                    column,
                    spans(value),
                )
            }
            PackageRow::Item {
                indent,
                label: None,
                value,
            } => (" ".repeat(*indent), *indent, spans(value)),
            PackageRow::Cut { indent, text, .. } => {
                (" ".repeat(*indent), *indent, vec![Span::raw(text.clone())])
            }
            PackageRow::Change { mark, text } => {
                let (sign, style) = match mark {
                    ChangeMark::Removed => ("-", styles.removed),
                    ChangeMark::Added => ("+", styles.added),
                };
                // The arguments go on under their value, after `arguments  `.
                let lead = format!("    {sign} ");
                let indent = lead.len() + "arguments  ".len();
                let wrapped = wrap_words(
                    vec![Span::styled(lead, style)],
                    &" ".repeat(indent),
                    &[Span::styled(text.clone(), style)],
                    width,
                );
                lines.extend(wrapped);
                owners.resize(lines.len(), index);
                continue;
            }
        };
        lines.extend(wrap_words(
            vec![Span::raw(lead)],
            &" ".repeat(indent),
            &value,
            width,
        ));
        owners.resize(lines.len(), index);
    }
    (lines, owners)
}

/// What a read of the package gives: the rows, or the lines of the error, of the read that the
/// invalidation numbered `read` asked for.
pub(crate) struct Loaded {
    pub(crate) read: u64,
    pub(crate) rows: Result<Vec<PackageRow>, ErrorView>,
    /// The environment variables the package declares; none when the read failed.
    pub(crate) environment: Vec<InspectedInput>,
}

/// The read of an agent's package, which an agent's pane shows under its parts: read at first,
/// after its Agents row changed its digest or its state, after a handoff, and after a change,
/// never on the 2-second reload alone, since a read verifies a stored package and builds a
/// project.
pub(crate) struct PackageRead {
    /// The number of the last invalidation.
    wanted: u64,
    /// The number of the invalidation the last read that arrived answered; a read started before
    /// a newer invalidation leaves the package to be read again.
    done: Option<u64>,
    /// The Agents row's digest and state as the pane last saw them.
    mark: String,
    rows: Option<Result<Vec<PackageRow>, ErrorView>>,
    /// The environment variables the last read that arrived declares.
    environment: Vec<InspectedInput>,
}

impl PackageRead {
    /// The read of the package whose Agents row has `mark` as the pane opens, so the first load
    /// of the panel that gives another mark reads it again.
    pub(crate) fn new(mark: String) -> Self {
        Self {
            wanted: 0,
            done: None,
            mark,
            rows: None,
            environment: Vec::new(),
        }
    }

    /// The rows of the last read that arrived, or `None` before the first.
    pub(crate) fn rows(&self) -> Option<&Result<Vec<PackageRow>, ErrorView>> {
        self.rows.as_ref()
    }

    /// The environment variables the package of the last read that arrived declares, which a
    /// variable's form shows the details of.
    pub(crate) fn environment(&self) -> &[InspectedInput] {
        &self.environment
    }

    /// The number of the read to ask for, or `None` when the last read that arrived answered the
    /// newest invalidation.
    pub(crate) fn wanted(&self) -> Option<u64> {
        self.done
            .is_none_or(|done| done < self.wanted)
            .then_some(self.wanted)
    }

    /// Asks for the package to be read again.
    pub(crate) fn invalidate(&mut self) {
        self.wanted += 1;
    }

    /// Takes a read that arrived: one an older invalidation asked for still shows, but answers
    /// nothing newer.
    pub(crate) fn loaded(&mut self, loaded: Loaded) {
        self.done = self.done.max(Some(loaded.read));
        self.rows = Some(loaded.rows);
        self.environment = loaded.environment;
    }

    /// Learns the Agents row's `mark`; whether it changed since the last, which asks for a read.
    pub(crate) fn refreshed(&mut self, mark: &str) -> bool {
        let changed = self.mark != mark;
        if changed {
            self.invalidate();
            mark.clone_into(&mut self.mark);
        }
        changed
    }
}

/// Reads the package of the agent `reference` names, for the invalidation numbered `read`: of
/// `built`, the local project's last build, when there is one, so it is not built again.
pub(crate) async fn read(
    cx: &Context,
    reference: String,
    built: Option<&BuiltProject>,
    read: u64,
) -> Loaded {
    let document = if let Some(built) = built {
        agent_inspect_built(cx, built, InspectForm::Text)
    } else {
        let request = InspectRequest {
            reference,
            form: InspectForm::Text,
        };
        agent_inspect(cx, request).await
    };
    let environment = document
        .as_ref()
        .map_or_else(|_| Vec::new(), |document| document.environment.clone());
    let rows = document
        .map(|document| package_rows(&document))
        .map_err(|error| crate::text::error_view(&error));
    Loaded {
        read,
        rows,
        environment,
    }
}

/// What `y` copies of `row`: its value, or none for a title or a blank row.
pub(crate) fn copied(row: &PackageRow) -> Option<String> {
    let text = |value: &[Piece]| {
        value
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<String>()
    };
    match row {
        PackageRow::Field { value, .. } | PackageRow::Item { value, .. } => {
            Some(text(value)).filter(|value| !value.trim().is_empty())
        }
        PackageRow::Change { text, .. } | PackageRow::Cut { text, .. } => Some(text.clone()),
        PackageRow::Title(_) | PackageRow::Blank => None,
    }
}
