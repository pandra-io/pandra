//! The lines and texts a user reads about approving a package: the summary, its skills, tools,
//! removed items, and servers, the changes since an approval, and the approval result.

use std::collections::BTreeMap;

use pandra_package::{
    Digest, Escaped, Hook, HookRun, Manifest, Namespace, ShellCommand, ShownCommand, SkillName,
    Untrusted, qualified_skill_name,
};
use pandra_protocol::{
    ApprovalChange, ApprovalDetail, ApprovalEntry, ApprovalKind, ApprovalState, ApprovalSummary,
    Backend, ChangeKind, CommandLine, HookSummary, RemovedItem, RequestedSecret, SkillSummary,
    Timestamp,
};

use crate::config::nested::Invocation;
use crate::diff::{Coloring, diff_lines};
use crate::fields::{fields_at, package_title};
use crate::run::grants::quoted_arguments;
use crate::server_block::{Row, RowLabel, ServerBlock, ServerRows, summary_server_lines};

use super::ConfiguredPolicy;

/// The column the summary's values start at, after a two-space indent.
const LABEL_WIDTH: usize = 23;

/// The column every value of the summary starts at, a server's rows included.
const VALUE_COLUMN: usize = 2 + LABEL_WIDTH;

/// What a host run's approval summary and dry run say of a configured policy.
pub const HOST_POLICY_NOTE: &str = "not enforced on the host backend; --backend vm enforces it";

/// What a yes to the approval question of a remote source also approves, said before the
/// question, which then stays short; broken where it fits 80 columns.
pub const LATER_REVISION_NOTE: &str = "Approving also covers later revisions of this source that add no MCP server,\nchange none, pre-approve no new tool, add or change no hook, and change no\nfile its hooks run.";

/// [`LATER_REVISION_NOTE`] for the question that approves several sources at once.
pub(crate) const LATER_REVISIONS_NOTE: &str = "Approving also covers later revisions of these sources that add no MCP server,\nchange none, pre-approve no new tool, add or change no hook, and change no\nfile their hooks run.";

/// The namespace of each skill of a package that has one, by skill name: what a text about the
/// package needs to show a skill as people see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillNamespaces(pub(super) BTreeMap<String, String>);

/// The namespaces of skills by name, `(skill, namespace)`, for a text about skills that are
/// neither a manifest's nor a summary's, such as a plugin's report.
impl FromIterator<(String, String)> for SkillNamespaces {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(pairs: I) -> Self {
        Self(pairs.into_iter().collect())
    }
}

impl SkillNamespaces {
    /// The namespaces `manifest` gives its skills.
    pub fn from_manifest(manifest: &Manifest) -> Self {
        Self(
            manifest
                .skill_namespaces()
                .into_iter()
                .map(|(skill, namespace)| (skill.to_owned(), namespace.to_string()))
                .collect(),
        )
    }

    /// The namespaces the skills of `summary` carry.
    pub fn from_summary(summary: &ApprovalSummary) -> Self {
        Self(
            summary
                .skills
                .iter()
                .filter_map(|skill| Some((skill.name.clone(), skill.namespace.clone()?)))
                .collect(),
        )
    }

    /// The skill `name` as people see it, as `qualified_skill_name` writes it with the namespace
    /// this map has for it: `namespace:name`, or `name` alone when it has no namespace or is not
    /// a skill of the package.
    pub fn shown(&self, name: &str) -> String {
        // Names and namespaces come from a validated manifest or from its summary, so both
        // parse; text that does not is shown as it is.
        let Ok(skill) = name.parse::<SkillName>() else {
            return name.to_owned();
        };
        let namespace = self
            .0
            .get(name)
            .and_then(|namespace| namespace.parse::<Namespace>().ok());
        qualified_skill_name(namespace.as_ref(), &skill)
    }
}

/// The rows that name what an approval question approves, `source` shown inert and `digest`,
/// aligned with the rows of [`summary_text`], which follow them.
pub(crate) fn subject_rows(source: &str, digest: &Digest) -> String {
    summary_fields(&[
        ("Source:", Untrusted(source).to_string()),
        ("Digest:", digest.to_string()),
    ])
}

/// Rows aligned with those of [`summary_text`], for a block whose summary follows them.
pub fn summary_fields(rows: &[(&str, String)]) -> String {
    fields_at(LABEL_WIDTH, rows)
}

/// One part of an approval summary: a labelled row, or the servers' blocks under `MCP servers:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryPart {
    /// A row and its items, each escaped and each an entry of its own, such as one skill.
    Row {
        /// The label, with its colon.
        label: &'static str,
        /// The row's items; never empty.
        items: Vec<String>,
        /// What the command line joins the items with on the label's line, such as `, ` between
        /// skills; `None` puts each item on a line of its own.
        separator: Option<&'static str>,
    },
    /// Each server's block; never empty.
    Servers(Vec<ServerBlock>),
}

/// The parts of the summary, in the order [`summary_text`] prints them, each with something to
/// show: the description, the skills, their pre-approved tools, what preparation removes, the
/// hooks, the servers, the agent's own secrets, where the agent runs on `backend`, and on the
/// host with a `policy` configured, that the host does not enforce it. Every text the package
/// chose is escaped.
pub fn summary_parts(
    summary: &ApprovalSummary,
    backend: Backend,
    policy: ConfiguredPolicy,
) -> Vec<SummaryPart> {
    let names = SkillNamespaces::from_summary(summary);
    let mut parts = Vec::new();
    let description = summary.description.as_ref();
    push_part(
        &mut parts,
        "Description:",
        description
            .map(|text| Untrusted(text).to_string())
            .into_iter()
            .collect(),
        None,
    );
    push_part(
        &mut parts,
        "Skills:",
        skill_entries(&summary.skills, &names),
        Some(SKILLS_SEPARATOR),
    );
    push_part(
        &mut parts,
        "Pre-approved tools:",
        tool_entries(&summary.skills, &names),
        Some(GROUPS_SEPARATOR),
    );
    push_part(
        &mut parts,
        "Removed from skills:",
        removal_entries(&summary.removed, &names),
        Some(GROUPS_SEPARATOR),
    );
    push_part(
        &mut parts,
        "Hooks:",
        summary
            .hooks
            .iter()
            .map(|hook| ShellCommand(&hook.line()).to_string())
            .collect(),
        None,
    );
    // One pass sorts the secrets into each server's and the agent's own.
    let mut by_server: BTreeMap<&str, Vec<&RequestedSecret>> = BTreeMap::new();
    let mut own = Vec::new();
    for secret in &summary.secrets {
        match &secret.server {
            Some(server) => by_server.entry(server.as_str()).or_default().push(secret),
            None => own.push(secret),
        }
    }
    let blocks: Vec<ServerBlock> = summary
        .servers
        .iter()
        .map(|server| {
            let secrets = by_server.get(server.name.as_str()).into_iter().flatten();
            ServerBlock {
                name: server.name.clone(),
                note: None,
                rows: ServerRows {
                    extra: vec![Row {
                        label: RowLabel::Secrets,
                        items: secrets.copied().map(secret_text).collect(),
                    }],
                    ..ServerRows::of_summary(server)
                },
            }
        })
        .collect();
    if !blocks.is_empty() {
        parts.push(SummaryPart::Servers(blocks));
    }
    push_part(
        &mut parts,
        "Secrets requested:",
        own.into_iter().map(secret_text).collect(),
        None,
    );
    let runs_on = match backend {
        Backend::Host => "the host as you; --backend vm runs it in a VM",
        Backend::Vm => "a VM",
    };
    push_part(&mut parts, "Runs on:", vec![runs_on.to_owned()], None);
    if backend == Backend::Host && policy == ConfiguredPolicy::Set {
        push_part(
            &mut parts,
            "Policy:",
            vec![HOST_POLICY_NOTE.to_owned()],
            None,
        );
    }
    parts
}

/// Pushes the row `label` with `items` onto `parts`, and nothing without items.
fn push_part(
    parts: &mut Vec<SummaryPart>,
    label: &'static str,
    items: Vec<String>,
    separator: Option<&'static str>,
) {
    if !items.is_empty() {
        parts.push(SummaryPart::Row {
            label,
            items,
            separator,
        });
    }
}

/// The summary's rows as people read them, joined by line breaks: each of [`summary_parts`].
pub fn summary_text(
    summary: &ApprovalSummary,
    backend: Backend,
    policy: ConfiguredPolicy,
) -> String {
    let mut lines = Vec::new();
    for part in summary_parts(summary, backend, policy) {
        match part {
            SummaryPart::Row {
                label,
                items,
                separator: Some(separator),
            } => push_rows(&mut lines, 2, label, [items.join(separator)]),
            SummaryPart::Row { label, items, .. } => push_rows(&mut lines, 2, label, items),
            SummaryPart::Servers(blocks) => {
                lines.extend(summary_server_lines(&blocks, VALUE_COLUMN));
            }
        }
    }
    lines.join("\n")
}

/// `rows`, then a line break and the summary's rows of [`summary_text`].
pub fn rows_and_summary(
    rows: &str,
    summary: &ApprovalSummary,
    backend: Backend,
    policy: ConfiguredPolicy,
) -> String {
    format!("{rows}\n{}", summary_text(summary, backend, policy))
}

/// Pushes the row `label` after `indent` spaces with the first of `items`, and each later item
/// on a line of its own; every value starts at [`VALUE_COLUMN`]. Pushes nothing without items.
fn push_rows(
    lines: &mut Vec<String>,
    indent: usize,
    label: &str,
    items: impl IntoIterator<Item = String>,
) {
    let width = VALUE_COLUMN - indent;
    for (at, item) in items.into_iter().enumerate() {
        lines.push(if at == 0 {
            format!("{:indent$}{label:<width$}{item}", "")
        } else {
            format!("{:VALUE_COLUMN$}{item}", "")
        });
    }
}

/// What separates the skills on the line of `Skills:`.
const SKILLS_SEPARATOR: &str = ", ";

/// What separates the skills' groups of tools or of removed items on their line.
const GROUPS_SEPARATOR: &str = "; ";

/// `items` joined by `separator`, or `None` when there are none.
fn joined(items: &[String], separator: &str) -> Option<String> {
    (!items.is_empty()).then(|| items.join(separator))
}

/// The skills, each as `names` shows it (`superpowers:brainstorming`).
fn skill_entries(skills: &[SkillSummary], names: &SkillNamespaces) -> Vec<String> {
    skills
        .iter()
        .map(|skill| Untrusted(names.shown(&skill.name)).to_string())
        .collect()
}

/// The tools each of `skills` pre-approves, one entry per skill that pre-approves any, the skill
/// as `names` shows it (`tools:lint: Read`).
fn tool_entries(skills: &[SkillSummary], names: &SkillNamespaces) -> Vec<String> {
    skills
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
            Some(format!(
                "{}: {entries}",
                Untrusted(names.shown(&skill.name))
            ))
        })
        .collect()
}

/// The tools each of `skills` pre-approves on one line, each skill as `names` shows it
/// (`tools:lint: Read; review: Bash(git diff:*)`), or `None`.
pub fn tools_line(skills: &[SkillSummary], names: &SkillNamespaces) -> Option<String> {
    joined(&tool_entries(skills, names), GROUPS_SEPARATOR)
}

/// What preparation removes, one entry per skill in the order each skill first appears, each
/// skill named as `names` shows it (`lint: hooks, agents/openai.yaml`).
fn removal_entries(removed: &[RemovedItem], names: &SkillNamespaces) -> Vec<String> {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut index: BTreeMap<&str, usize> = BTreeMap::new();
    for item in removed {
        let (skill, word) = removed_text(item);
        let at = *index.entry(skill).or_insert_with(|| {
            groups.push((skill, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(word);
    }
    groups
        .iter()
        .map(|(skill, words)| format!("{}: {}", Untrusted(names.shown(skill)), words.join(", ")))
        .collect()
}

/// What preparation removes on one line, grouped by skill in the order each skill first appears
/// (`lint: hooks, agents/openai.yaml; review: plugin manifests`), or `None`.
pub fn removed_line(removed: &[RemovedItem], names: &SkillNamespaces) -> Option<String> {
    joined(&removal_entries(removed, names), GROUPS_SEPARATOR)
}

/// The skill `item` names, and what preparation removes from it, in words.
fn removed_text(item: &RemovedItem) -> (&str, &'static str) {
    match item {
        RemovedItem::Hooks { skill } => (skill, "hooks"),
        RemovedItem::OpenAiYaml { skill } => (skill, "agents/openai.yaml"),
        RemovedItem::PluginManifest { skill } => (skill, "plugin manifests"),
    }
}

/// One requested secret: its name, then the author's description.
fn secret_text(secret: &RequestedSecret) -> String {
    let name = Untrusted(&secret.name);
    match &secret.description {
        Some(description) => format!("{name} ({})", Untrusted(description)),
        None => name.to_string(),
    }
}

/// The lines after the summary that say whether the package is approved; `pinned` is the
/// reference that runs exactly this package, `namespaces` names its skills, and in a nested
/// `invocation` the step that approves it is the user's.
pub fn approval_text(
    detail: &ApprovalDetail,
    pinned: &str,
    namespaces: &SkillNamespaces,
    invocation: Invocation,
    coloring: Coloring,
) -> String {
    let date = |time: Option<&Timestamp>| {
        time.map_or_default(|time| time.to_string().chars().take(10).collect::<String>())
    };
    match detail.state {
        ApprovalState::Approved => {
            format!(
                "Approved (approved on {})",
                date(detail.approved_at.as_ref())
            )
        }
        ApprovalState::Covered => {
            // A covered package is remote, and its pinned reference is its identity, `@`, and
            // the digest or commit.
            let identity = pinned
                .rsplit_once('@')
                .map_or(pinned, |(identity, _)| identity);
            let digest = detail
                .approved_digest
                .map_or_default(|digest| digest.hex().chars().take(12).collect::<String>());
            format!(
                "Covered by the approval of {} (approved {digest} on {})",
                Untrusted(identity),
                date(detail.approved_at.as_ref())
            )
        }
        ApprovalState::NeedsApproval | ApprovalState::NotApproved => {
            let mut lines = vec!["Needs approval:".to_owned()];
            for change in &detail.changes {
                lines.extend(change_entry(change, namespaces, 2, coloring));
            }
            let label = match invocation {
                Invocation::TopLevel => "To approve:",
                Invocation::Nested => "Ask the user to approve it:",
            };
            // Quoted for a shell, as every step is: a repository's Git URL may hold `$(`.
            let step = CommandLine::new(["pandra", "agent", "trust", pinned]);
            lines.push(format!("  {label}\n    {}", ShownCommand(step.render())));
            lines.join("\n")
        }
        ApprovalState::NotApplicable => "Needs no approval: built from a local project".to_owned(),
    }
}

/// One change that needs approval as the lines of a list of changes, each after `indent`
/// spaces and without a newline: a server whose arguments changed as `server NAME changed:`
/// and a diff of its arguments below it, each argument quoted on its own; any other change as
/// its one line of [`change_line`].
pub fn change_entry(
    change: &ApprovalChange,
    namespaces: &SkillNamespaces,
    indent: usize,
    coloring: Coloring,
) -> Vec<String> {
    let pad = " ".repeat(indent);
    match (&change.kind, &change.arguments) {
        (ChangeKind::ServerChanged, Some(arguments)) => {
            let server = Untrusted(change.server.as_deref().unwrap_or_default());
            let mut lines = vec![format!("{pad}server {server} changed:")];
            lines.extend(diff_lines(
                &[("arguments", quoted_arguments(&arguments.before))],
                &[("arguments", quoted_arguments(&arguments.after))],
                indent + 2,
                coloring,
            ));
            lines
        }
        _ => vec![format!("{pad}{}", change_line(change, namespaces))],
    }
}

/// One change that needs approval, in words, its skill named as `namespaces` shows it.
pub fn change_line(change: &ApprovalChange, namespaces: &SkillNamespaces) -> String {
    let text = |value: &Option<String>| Untrusted(value.as_deref().unwrap_or_default()).to_string();
    let skill = || Untrusted(namespaces.shown(change.skill.as_deref().unwrap_or_default()));
    match change.kind {
        // The detail names the destination, which is never cut.
        ChangeKind::ServerAdded => format!(
            "server {} was added ({})",
            text(&change.server),
            Escaped(&change.detail)
        ),
        ChangeKind::ServerChanged => match &change.arguments {
            Some(arguments) => format!(
                "server {} changed (arguments {} -> {})",
                text(&change.server),
                quoted_arguments(&arguments.before),
                quoted_arguments(&arguments.after)
            ),
            None => format!(
                "server {} changed ({})",
                text(&change.server),
                Escaped(&change.detail)
            ),
        },
        ChangeKind::ToolAdded => format!(
            "this update lets skill {} run {} without asking",
            skill(),
            text(&change.entry)
        ),
        ChangeKind::ToolsUnknown => {
            format!("the allowed-tools of skill {} cannot be read", skill())
        }
        ChangeKind::HookAdded => format!(
            "this update adds a hook: {}",
            ShellCommand(change.hook.as_deref().unwrap_or_default())
        ),
        ChangeKind::HookFilesChanged => format!(
            "this update changes the files that the hooks of {} run",
            hook_owner(change.directory.as_deref().unwrap_or_default())
        ),
    }
}

/// Who a directory of `hooks/` belongs to, as a change line names it: `agent <name>` for
/// `hooks/agents/<name>` and `plugin <name>` for `hooks/plugins/<name>`, escaped.
fn hook_owner(directory: &str) -> String {
    let (kind, name) = match directory.strip_prefix("hooks/agents/") {
        Some(name) => ("agent", name),
        None => (
            "plugin",
            directory
                .strip_prefix("hooks/plugins/")
                .unwrap_or(directory),
        ),
    };
    format!("{kind} {}", Untrusted(name))
}

/// A hook as the approval summary, its change lines, and `agent inspect` show it: `runs` is the
/// file of an agent's own hook, or the command of a plugin's.
pub(crate) fn hook_summary(hook: &Hook) -> HookSummary {
    let (runs, plugin) = match &hook.run {
        HookRun::File(path) => (path.to_string(), None),
        HookRun::Plugin { plugin, command } => (command.clone(), Some(plugin.to_string())),
    };
    HookSummary {
        event: hook.event.as_str().to_owned(),
        matcher: hook.matcher.as_ref().map(|m| m.as_str().to_owned()),
        runs,
        plugin,
    }
}

/// Where the person sees the summary of a package being approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryShown {
    /// The question showed it, so the notice that follows leaves it out.
    ByQuestion,
    /// Nothing asked, as with `--yes`, so the notice shows it.
    InNotice,
}

/// The complete approval result without a trailing newline: the package and approval subject,
/// the summary unless a question already showed it, then the optional removal step.
pub fn approved_text(
    entry: &ApprovalEntry,
    summary: &ApprovalSummary,
    shown: SummaryShown,
    step: Option<&CommandLine>,
    (backend, policy): (Backend, ConfiguredPolicy),
) -> String {
    let mut rows = Vec::new();
    if entry.kind == ApprovalKind::Source {
        rows.push(("Source:", Untrusted(&entry.subject).to_string()));
    }
    // The subject of a digest approval is the digest, which is named once.
    rows.extend(
        entry
            .approved_digest
            .map(|digest| ("Digest:", digest.to_string())),
    );
    let rows = summary_fields(&rows);
    let rows = match shown {
        SummaryShown::InNotice => rows_and_summary(&rows, summary, backend, policy),
        SummaryShown::ByQuestion => rows,
    };
    let mut text = format!(
        "Approved {}\n{rows}",
        package_title(&summary.name, summary.version.as_deref())
    );
    if let Some(step) = step {
        text.push_str("\n\n");
        text.push_str(&removal_text(step));
    }
    text
}

/// The step that removes an approval as a result shows it: `To remove the approval:`, then
/// `step` on its own indented line.
fn removal_text(step: &CommandLine) -> String {
    format!("To remove the approval:\n  {}", ShownCommand(step.render()))
}
