//! Shared package-inspect field formatting used by both the console's `Package` tab and `pandra
//! agent inspect`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use pandra_ops::{SkillNamespaces, approved_date, change_line, text_head};
use pandra_package::{
    BaseProvenance, Component, Dependency, Escaped, ShellCommand, SourceProvenance, Untrusted,
};
use pandra_protocol::{
    ApprovalDetail, ApprovalState, BasePart, BasePartKind, BaseReportDocument, InspectedIdentity,
    InspectedInput, InspectedMethod, OriginKind, SkillSummary,
};

/// A row in the `Skills` section: its indentation, escaped label, and optional external source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow {
    /// Leading spaces: `2` for a standalone skill or plugin heading, `4` for a plugin skill.
    pub indent: usize,
    /// Escaped skill name or `namespace:` heading.
    pub label: String,
    /// External dependency source when shown on this row.
    pub source: Option<String>,
}

/// The `Source` field of a package built from a Git repository: the repository, the commit, and
/// the project's directory in it.
#[must_use]
pub fn source_text(source: &SourceProvenance) -> String {
    let mut text = format!(
        "{} at {}",
        Untrusted(&source.uri),
        Untrusted(&source.revision)
    );
    if let Some(path) = &source.path {
        let _ = write!(text, ", path {}", Untrusted(path));
    }
    text
}

/// The `Base` field: the package the agent was built on, as `URI at COMMIT, path PATH (DIGEST)`
/// for a Git base and `URI (DIGEST)` for an OCI base.
#[must_use]
pub fn base_text(base: &BaseProvenance) -> String {
    let mut text = Untrusted(&base.uri).to_string();
    if let Some(revision) = &base.revision {
        let _ = write!(text, " at {}", Untrusted(revision));
    }
    if let Some(path) = &base.path {
        let _ = write!(text, ", path {}", Untrusted(path));
    }
    let _ = write!(text, " ({})", base.digest);
    text
}

/// An identity of a package and how it entered the store.
#[must_use]
pub fn identity_text(identity: &InspectedIdentity) -> String {
    let how = match (identity.origin, identity.path.as_deref()) {
        (Some(OriginKind::Build), Some(path)) => format!(" (built from {})", Escaped(path)),
        (Some(OriginKind::Load), Some(path)) => format!(" (loaded from {})", Escaped(path)),
        // A project in a linked worktree is keyed by the main worktree's path, so the directory
        // it was built from is shown beside it; elsewhere a project's identity is its path.
        (None, Some(path)) if path != identity.agent => format!(" (built from {})", Escaped(path)),
        _ => String::new(),
    };
    format!("{}{how}", Untrusted(&identity.agent))
}

/// The word of an approval's state, or `None` for a package built from a local project.
#[must_use]
pub fn approval_word(approval: &ApprovalDetail) -> Option<&'static str> {
    match approval.state {
        ApprovalState::Approved => Some("approved"),
        ApprovalState::Covered => Some("covered"),
        ApprovalState::NeedsApproval => Some("needs approval"),
        ApprovalState::NotApproved => Some("not approved"),
        ApprovalState::NotApplicable => None,
    }
}

/// The `Approval` field split into its state word and the rest of the line (its date or first
/// change), or `None` when no approval applies.
#[must_use]
pub fn approval_parts(
    approval: &ApprovalDetail,
    namespaces: &SkillNamespaces,
) -> Option<(&'static str, String)> {
    let word = approval_word(approval)?;
    let rest = match approval.state {
        ApprovalState::Approved => format!(" {}", approved_date(approval)),
        ApprovalState::Covered => format!(
            " by the approval of its source (approved {})",
            approved_date(approval)
        ),
        ApprovalState::NeedsApproval => approval
            .changes
            .first()
            .map_or_default(|first| format!(": {} (see below)", change_line(first, namespaces))),
        ApprovalState::NotApproved | ApprovalState::NotApplicable => String::new(),
    };
    Some((word, rest))
}

/// Where a component from outside the project came from: the URI, then the commit or, for an
/// HTTP source, the digest, then the path.
#[must_use]
pub fn dependency_source(dependency: &Dependency) -> String {
    let mut text = Untrusted(&dependency.uri).to_string();
    let _ = match &dependency.revision {
        Some(revision) => write!(text, " at {}", Untrusted(revision)),
        None => write!(text, " ({})", dependency.digest),
    };
    if let Some(path) = &dependency.path {
        let _ = write!(text, ", path {}", Untrusted(path));
    }
    text
}

/// Where the component `component` named `name` came from, when the provenance lists it.
#[must_use]
pub fn component_source(
    dependencies: &[Dependency],
    component: Component,
    name: Option<&str>,
) -> Option<String> {
    dependencies
        .iter()
        .find(|dependency| {
            dependency.component == component
                && dependency
                    .name
                    .as_ref()
                    .map(pandra_package::SkillName::as_str)
                    == name
        })
        .map(dependency_source)
}

/// A line of [`text_head_lines`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadLine {
    /// The escaped line, or `… N more lines`.
    pub text: String,
    /// Whether the line leaves some of the text out: a line cut short, or `… N more lines`.
    pub cut: bool,
}

/// The first non-blank lines of `text`, bounded and escaped, followed by `… N more lines` when
/// more follow. A line is cut by [`text_head`] and not by [`Untrusted`], whose marker gives the
/// size of the line alone and so reads as the size of the whole text; each marker says what it
/// counts.
#[must_use]
pub fn text_head_lines(text: &str) -> Vec<HeadLine> {
    let head = text_head(text);
    let mut lines: Vec<HeadLine> = head
        .lines
        .iter()
        .map(|shown| {
            let mut text = Escaped(&shown.text).to_string();
            if shown.more_chars > 0 {
                let _ = write!(text, "… {} more characters", shown.more_chars);
            }
            HeadLine {
                text,
                cut: shown.more_chars > 0,
            }
        })
        .collect();
    if head.more_lines > 0 {
        lines.push(HeadLine {
            text: format!("… {} more lines", head.more_lines),
            cut: true,
        });
    }
    lines
}

/// The rows of the `Skills` section: standalone skills first, then each plugin's `namespace:`
/// heading and its skills under it. A plugin whose skills share one source shows it once on the
/// heading; otherwise each skill shows its own source.
#[must_use]
pub fn skill_rows(
    skills: &[SkillSummary],
    dependencies: &[Dependency],
    namespaces: &SkillNamespaces,
) -> Vec<SkillRow> {
    let source = |name: &str| component_source(dependencies, Component::Skill, Some(name));
    let mut rows = Vec::new();
    let mut plugins: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for skill in skills {
        match &skill.namespace {
            Some(namespace) => plugins.entry(namespace).or_default().push(&skill.name),
            None => rows.push(SkillRow {
                indent: 2,
                label: Untrusted(&skill.name).to_string(),
                source: source(&skill.name),
            }),
        }
    }
    for (namespace, members) in plugins {
        let sources: Vec<Option<String>> = members.iter().map(|name| source(name)).collect();
        let shared = sources.windows(2).all(|pair| pair[0] == pair[1]);
        rows.push(SkillRow {
            indent: 2,
            label: Untrusted(format!("{namespace}:")).to_string(),
            source: shared.then(|| sources[0].clone()).flatten(),
        });
        for (name, own) in members.into_iter().zip(sources) {
            rows.push(SkillRow {
                indent: 4,
                label: Untrusted(namespaces.shown(name)).to_string(),
                source: (!shared).then_some(own).flatten(),
            });
        }
    }
    rows
}

/// The cells of an input or environment variable: its escaped name, its flags (`required` or
/// `optional`, with `, secret` when secret), and its escaped non-empty description.
#[must_use]
pub fn input_cells(input: &InspectedInput) -> Vec<String> {
    let flags = match (input.required, input.secret) {
        (true, false) => "required",
        (true, true) => "required, secret",
        (false, false) => "optional",
        (false, true) => "optional, secret",
    };
    let description = input
        .description
        .as_ref()
        .filter(|description| !description.is_empty())
        .map(|description| Untrusted(description).to_string());
    [Untrusted(&input.name).to_string(), flags.to_owned()]
        .into_iter()
        .chain(description)
        .collect()
}

/// An MCP server execution method split into its escaped identifier (with ` (default)` when it is
/// the default) and its support status text.
#[must_use]
pub fn method_parts(method: &InspectedMethod) -> (String, String) {
    let default = if method.default { " (default)" } else { "" };
    let state = if method.supported {
        "supported".to_owned()
    } else {
        format!("not supported: {}", method.reasons.join("; "))
    };
    // A method id holds a remote's URL, which is never cut.
    (format!("{}{default}", Escaped(&method.id)), state)
}

/// Skill namespaces of the parts listed in `base`.
#[must_use]
pub fn base_skill_namespaces(base: &BaseReportDocument) -> SkillNamespaces {
    base.parts
        .iter()
        .filter_map(|part| Some((part.name.clone()?, part.namespace.clone()?)))
        .collect()
}

/// Escaped display name of a base part, using `namespaces` for skills.
#[must_use]
pub fn base_part_name(part: &BasePart, namespaces: &SkillNamespaces) -> String {
    let name = part.name.as_deref().unwrap_or_default();
    match part.kind {
        BasePartKind::Skill => Untrusted(namespaces.shown(name)).to_string(),
        _ => Untrusted(name).to_string(),
    }
}

/// Kind-prefixed label of a base part, such as `skill review`, `MCP server github`, or
/// `hook ...`.
#[must_use]
pub fn base_part_label(part: &BasePart, namespaces: &SkillNamespaces) -> String {
    match part.kind {
        BasePartKind::Instructions => "instructions".to_owned(),
        BasePartKind::Prompt => "prompt".to_owned(),
        BasePartKind::Skill => format!("skill {}", base_part_name(part, namespaces)),
        BasePartKind::McpServer => format!("MCP server {}", base_part_name(part, namespaces)),
        BasePartKind::Env => format!("env {}", base_part_name(part, namespaces)),
        BasePartKind::Hook => format!(
            "hook {}",
            part.hook
                .as_ref()
                .map_or_default(|hook| ShellCommand(&hook.line()).to_string())
        ),
    }
}

/// Note attached to inherited instructions when the project appends entries of its own.
#[must_use]
pub fn inherited_instructions_note(own_instructions: u32) -> Option<String> {
    match own_instructions {
        0 => None,
        1 => Some("followed by this project's 1 entry".to_owned()),
        n => Some(format!("followed by this project's {n} entries")),
    }
}
