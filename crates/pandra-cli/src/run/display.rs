//! How `run` and `resume` show their results: the dry run's plan and verdict, the session,
//! skills, and workspace fields, the final answer, and the interruption note.

use std::fmt::Write as _;
use std::io;
use std::path::Path;

use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    ApprovalDetail, ApprovalState, BackendPlanDocument, CredentialDelivery, DryRunDocument,
    ErrorCode, ErrorObject, FinalAnswer, InputSourceDocument, InputSourceKind, InstructionsMode,
    Issue, IssueCode, MemorySize, PlannedInput, PlannedMcpServer, PlannedVar, PromptSource,
    RunPlanDocument, RunSkills, SessionId, SessionNetwork, SessionStarted, SessionWorkspaceKind,
    ValueOriginKind,
};

use pandra_ops::{Columns, Row, RowLabel, SectionHeading, ServerBlock, ServerRows, section_text};

use super::sources::{plan_added, plan_preload, skill_names};
use crate::output;
use crate::render::{self, Coloring, Shown, Style, display_width, json_or_warnings, plural, table};

/// The width of a dry run's label column.
const PLAN_LABEL_WIDTH: usize = 12;

/// The width of a dry run's value column, after the label.
const PLAN_VALUE_WIDTH: usize = 44;

/// The fewest spaces between a dry run's value and its origin.
const PLAN_ORIGIN_GAP: usize = 2;

/// Shows a dry run: the plan grouped by purpose, each value with its origin as a short word, what
/// only a start can check, and the verdict with each problem and its fix. `mode_origin` is what
/// chose the interaction mode, which only the command line knows. Text from the configuration,
/// the package, and the command line reaches the terminal only escaped.
pub(super) fn render_dry_run(
    style: Style,
    document: &DryRunDocument,
    plan_of: PlanOf,
    mode_origin: &str,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let plan = &document.plan;
    let mut text = format!(
        "Run plan for {} (nothing was started)\n\n",
        Untrusted(&plan.agent.reference)
    );
    text.push_str(&plan_text(plan, plan_of, mode_origin));
    plan_verdict(&mut text, document);
    output::stdout_text(&text)
}

/// What a dry run plans: a new session's run, or a resume of a session, which keeps the
/// session's workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanOf {
    /// `pandra run`.
    Run,
    /// `pandra resume`.
    Resume,
}

/// The plan's rows and sections, each value with its origin.
fn plan_text(plan: &RunPlanDocument, plan_of: PlanOf, mode_origin: &str) -> String {
    let mut text = String::new();
    plan_summary(&mut text, plan, plan_of, mode_origin);
    plan_sections(&mut text, plan);
    text
}

/// One row of a dry run's plan: the label, the value, and its origin word aligned on the right,
/// at least two spaces after a value that fills the value column. A label as long as the label
/// column, such as `Instructions`, keeps two spaces before its value and the origin column where
/// the other rows have it.
pub(crate) fn plan_row(
    text: &mut String,
    label: &str,
    value: impl AsRef<str>,
    origin: impl AsRef<str>,
) {
    let (value, origin) = (value.as_ref(), origin.as_ref());
    let label_width = PLAN_LABEL_WIDTH.max(display_width(label) + 2);
    let mut line = format!("{label:<label_width$}{value}");
    if !origin.is_empty() {
        let width = (PLAN_LABEL_WIDTH + PLAN_VALUE_WIDTH).saturating_sub(label_width);
        let pad = width
            .saturating_sub(display_width(value))
            .max(PLAN_ORIGIN_GAP);
        let _ = write!(line, "{:pad$}{origin}", "");
    }
    let _ = writeln!(text, "{}", line.trim_end());
}

/// The `Hooks` row, `on (2)` or `off (2)` with how many hooks the package has, shown only when
/// it has some.
fn hooks_row(text: &mut String, plan: &RunPlanDocument) {
    let hooks = &plan.hooks.value;
    if hooks.hooks.is_empty() {
        return;
    }
    let state = if hooks.on { "on" } else { "off" };
    let value = format!("{state} ({})", hooks.hooks.len());
    plan_row(text, "Hooks", value, plan.hooks.origin.word());
}

/// The `Instructions` row, shown only when the agent's instructions replace the harness's; a
/// session's own mode reads `replace (kept from the session)`.
fn instructions_row(text: &mut String, plan: &RunPlanDocument) {
    let Some(mode) = plan
        .instructions_mode
        .as_ref()
        .filter(|mode| mode.value == InstructionsMode::Replace)
    else {
        return;
    };
    if mode.origin.kind == ValueOriginKind::Session {
        let value = format!("replace ({})", mode.origin.word());
        plan_row(text, "Instructions", value, "");
    } else {
        plan_row(text, "Instructions", "replace", mode.origin.word());
    }
}

/// How the dry run's agent line says whether the package is approved; empty for a local project.
/// A covered package is covered by the approval of its source, the `agent` identity.
fn approval_note(approval: &ApprovalDetail, agent: &str) -> String {
    match approval.state {
        ApprovalState::Approved => format!("approved {}", render::approved_date(approval)),
        ApprovalState::Covered => format!("covered by the approval of {}", Untrusted(agent)),
        ApprovalState::NeedsApproval | ApprovalState::NotApproved => "needs approval".to_owned(),
        ApprovalState::NotApplicable => String::new(),
    }
}

/// Where the harness runs: `host`, or `vm` with a row for each part of the VM.
fn plan_backend(text: &mut String, backend: &BackendPlanDocument) {
    let BackendPlanDocument::Vm(vm) = backend else {
        plan_row(text, "Backend", "host", "");
        return;
    };
    plan_row(text, "Backend", "vm", "");
    match &vm.image {
        Some(image) => plan_row(
            text,
            "",
            format!("image {}", Untrusted(&image.value)),
            image.origin.word(),
        ),
        None => plan_row(text, "", "image kept from the session", ""),
    }
    let kernel = kernel_text(vm.kernel.as_deref());
    plan_row(text, "", format!("kernel {kernel}"), "");
    plan_row(
        text,
        "",
        format!("cpus {}", vm.cpus.value),
        vm.cpus.origin.word(),
    );
    plan_row(
        text,
        "",
        format!("memory {}", vm.memory.value),
        vm.memory.origin.word(),
    );
    let harness = match &vm.harness.version {
        Some(version) => format!(
            "harness {} {} (linux-arm64)",
            vm.harness.name,
            Untrusted(version)
        ),
        None => format!("harness {} read at start", vm.harness.name),
    };
    plan_row(text, "", harness, "");
}

/// The agent, harness, target, model, permission, mode, prompt, and workspace rows.
fn plan_summary(text: &mut String, plan: &RunPlanDocument, plan_of: PlanOf, mode_origin: &str) {
    let agent = match &plan.agent.package_digest {
        // In parentheses, as `agent trust` writes a digest: `@sha256:` after a Git identity would
        // read as part of a reference.
        Some(digest) => format!("{} ({})", Untrusted(&plan.agent.agent), digest.short()),
        None => Untrusted(&plan.agent.agent).to_string(),
    };
    let note = approval_note(&plan.agent.approval, &plan.agent.agent);
    plan_row(text, "Agent", agent, note);
    let harness = match (&plan.harness.version, &plan.harness.path) {
        (Some(version), _) => format!("{} {}", plan.harness.kind, Untrusted(version)),
        (None, Some(path)) => format!("{} at {}", plan.harness.kind, Untrusted(path)),
        (None, None) => plan.harness.kind.to_string(),
    };
    plan_row(text, "Harness", harness, plan.harness.origin.word());
    plan_backend(text, &plan.backend);
    if plan.policy.is_some_and(|policy| !policy.enforced) {
        plan_row(text, "Policy", pandra_ops::HOST_POLICY_NOTE, "");
    }
    for (label, value) in [
        ("Target", &plan.target),
        ("Provider", &plan.provider),
        ("Model", &plan.model),
    ] {
        if let Some(value) = value {
            plan_row(
                text,
                label,
                Untrusted(&value.value).to_string(),
                value.origin.word(),
            );
        }
    }
    if let Some(effort) = &plan.effort {
        plan_row(
            text,
            "Effort",
            effort.value.to_string(),
            effort.origin.word(),
        );
    }
    plan_row(
        text,
        "Permission",
        plan.permission_mode.value.as_str(),
        plan.permission_mode.origin.word(),
    );
    hooks_row(text, plan);
    instructions_row(text, plan);
    plan_row(text, "Mode", plan.mode.as_str(), mode_origin);
    let (prompt, prompt_origin) = match plan.prompt {
        PromptSource::Package => ("package", ""),
        PromptSource::Text => ("--prompt", ""),
        PromptSource::Stdin => ("standard input", ""),
        PromptSource::None => ("none", ""),
    };
    let prompt = match plan.prompt_append {
        0 => prompt.to_owned(),
        parts => format!("{prompt} + {parts} --prompt-append"),
    };
    plan_row(text, "Prompt", prompt, prompt_origin);
    // The workspace's kind names the flag that chose it, derived from the value.
    let (workspace, workspace_origin) = match (plan_of, plan.workspace.kind, &plan.workspace.path) {
        (PlanOf::Resume, _, Some(path)) => (Untrusted(path).to_string(), "kept from the session"),
        (_, SessionWorkspaceKind::Generated, _) => {
            ("new empty directory".to_owned(), "--workspace")
        }
        (_, SessionWorkspaceKind::Worktree, _) => ("new Git worktree".to_owned(), "--worktree"),
        (_, SessionWorkspaceKind::External, Some(path)) => (Untrusted(path).to_string(), ""),
        // An ACP endpoint's sessions work where the client says.
        (_, SessionWorkspaceKind::External, None) => ("the client's directory".to_owned(), ""),
    };
    plan_row(text, "Workspace", workspace, workspace_origin);
}

/// An environment variable as a row: its name, its value or the secret it names, and where
/// it was set.
pub(crate) fn environment_row(var: &PlannedVar) -> [String; 3] {
    match var {
        PlannedVar::Literal {
            name,
            value,
            origin,
        } => [
            Untrusted(name).to_string(),
            Untrusted(value).to_string(),
            origin.word(),
        ],
        PlannedVar::Secret {
            name,
            secret,
            origin,
        } => [
            Untrusted(name).to_string(),
            format!(
                "secret {} ({})",
                Untrusted(&secret.name),
                Untrusted(&secret.store)
            ),
            origin.word(),
        ],
        PlannedVar::Inherited { name, origin } => {
            [Untrusted(name).to_string(), "-".to_owned(), origin.word()]
        }
    }
}

/// The preloaded skills, what Pandra adds, the environment variables, the credentials, and the harness
/// arguments.
fn plan_sections(text: &mut String, plan: &RunPlanDocument) {
    if let Some(network) = &plan.network {
        text.push_str(&super::network::render_network(network));
    }
    plan_preload(text, &plan.added.preload_skills);
    plan_added(text, &plan.added, plan.harness.kind);
    if !plan.environment.is_empty() {
        text.push_str("\nEnvironment variables\n");
        let rows: Vec<[String; 3]> = plan.environment.iter().map(environment_row).collect();
        for line in table(&rows).lines() {
            let _ = writeln!(text, "  {}", line.trim_end());
        }
    }
    let (login, tokens) = match &plan.backend {
        BackendPlanDocument::Vm(vm) => (vm.login.as_ref(), vm.tokens.as_slice()),
        BackendPlanDocument::Host => (None, [].as_slice()),
    };
    if !plan.credentials.is_empty() || login.is_some() || !tokens.is_empty() {
        text.push_str("\nCredentials\n");
        let login_row = login.map(|_| {
            [
                "login".to_owned(),
                format!(
                    "the {} login on this computer, injected on the host",
                    plan.harness.kind
                ),
            ]
        });
        let rows: Vec<[String; 2]> = plan
            .credentials
            .iter()
            .map(|credential| {
                let delivery = match (credential.delivery, &plan.backend) {
                    (CredentialDelivery::Proxy, BackendPlanDocument::Vm(_)) => {
                        "injected on the host"
                    }
                    (CredentialDelivery::Environment, BackendPlanDocument::Vm(_)) => {
                        "enters the VM"
                    }
                    (CredentialDelivery::Proxy, _) => "through Pandra's proxy",
                    (CredentialDelivery::Environment, _) => {
                        "in an environment variable (secret-proxy off)"
                    }
                };
                [
                    Untrusted(&credential.variable).to_string(),
                    format!(
                        "secret {} ({}), {delivery}",
                        Untrusted(&credential.secret.name),
                        Untrusted(&credential.secret.store)
                    ),
                ]
            })
            .chain(login_row)
            .chain(tokens.iter().map(|token| {
                let hosts: Vec<String> = token
                    .hosts
                    .iter()
                    .map(|host| Untrusted(host).to_string())
                    .collect();
                [
                    format!("token {}", Untrusted(&token.name)),
                    format!(
                        "secret {} ({}), injected on the host for {}",
                        Untrusted(&token.secret.name),
                        Untrusted(&token.secret.store),
                        hosts.join(", ")
                    ),
                ]
            }))
            .collect();
        for line in table(&rows).lines() {
            let _ = writeln!(text, "  {line}");
        }
    }
    let servers: Vec<&PlannedMcpServer> = plan.mcp_servers.iter().collect();
    text.push_str(&planned_section(&servers, &plan.backend, &|index| {
        plan.mcp_servers[index]
            .configuration
            .iter()
            .map(|name| Row::one(RowLabel::Configuration, Untrusted(name).to_string()))
            .collect()
    }));
    if !plan.harness_args.is_empty() {
        text.push('\n');
        // Consecutive arguments from one origin share a row; the first row carries the label.
        let mut label = "Arguments";
        for group in plan
            .harness_args
            .chunk_by(|left, right| left.origin == right.origin)
        {
            let args: Vec<String> = group
                .iter()
                .map(|arg| Untrusted(&arg.value).to_string())
                .collect();
            plan_row(text, label, args.join(" "), group[0].origin.word());
            label = "";
        }
    }
}

/// The `MCP servers` section of `servers`: each block with `Inputs:`, its cells lined up over the
/// section and their sources in the words of `backend`, and then the rows `extra` gives for the
/// server at that index.
pub(crate) fn planned_section(
    servers: &[&PlannedMcpServer],
    backend: &BackendPlanDocument,
    extra: &dyn Fn(usize) -> Vec<Row>,
) -> String {
    let inputs: Vec<Vec<Vec<String>>> = servers
        .iter()
        .map(|server| {
            server
                .inputs
                .iter()
                .map(|input| {
                    vec![
                        Untrusted(&input.name).to_string(),
                        input_source(input, backend),
                    ]
                })
                .collect()
        })
        .collect();
    let columns = Columns::over(inputs.iter().flatten().map(Vec::as_slice));
    let blocks: Vec<ServerBlock> = servers
        .iter()
        .zip(&inputs)
        .enumerate()
        .map(|(index, (server, inputs))| {
            let inputs = Row {
                label: RowLabel::Inputs,
                items: inputs.iter().map(|cells| columns.line(cells)).collect(),
            };
            ServerBlock {
                name: server.name.clone(),
                note: None,
                rows: ServerRows {
                    extra: std::iter::once(inputs).chain(extra(index)).collect(),
                    ..ServerRows::of_planned(server)
                },
            }
        })
        .collect();
    section_text(SectionHeading::McpServers, &blocks)
}

/// Where an input's value comes from, as the plan shows it, in the words of `backend`.
fn input_source(input: &PlannedInput, backend: &BackendPlanDocument) -> String {
    match (input.source.kind, &input.source.value) {
        (InputSourceKind::Fixed, _) => "fixed by the package".to_owned(),
        (InputSourceKind::Default, Some(value)) => format!("default \"{}\"", Untrusted(value)),
        (InputSourceKind::Default, None) => "default".to_owned(),
        (InputSourceKind::Literal, value) => {
            format!("\"{}\"", Untrusted(value.as_deref().unwrap_or_default()))
        }
        (InputSourceKind::Secret, _) => secret_text(&input.source, backend),
        (InputSourceKind::Missing, _) if input.required => "missing".to_owned(),
        (InputSourceKind::Missing, _) => "not set (optional)".to_owned(),
    }
}

/// A secret source as plans show it: `secret <name> (<store> <reference>)`, with how the value
/// reaches the server when a run decided it, in the words of `backend`.
fn secret_text(source: &InputSourceDocument, backend: &BackendPlanDocument) -> String {
    let mut text = format!(
        "secret {}",
        Untrusted(source.secret.as_deref().unwrap_or_default())
    );
    if let (Some(store), Some(reference)) = (&source.store, &source.reference) {
        let _ = write!(text, " ({} {})", store_word(store), Untrusted(reference));
    }
    if let Some(format) = &source.format {
        let _ = write!(text, " as \"{}\"", Untrusted(format));
    }
    let vm = matches!(backend, BackendPlanDocument::Vm(_));
    match source.delivery {
        Some(CredentialDelivery::Proxy) if vm => text.push_str(", injected on the host"),
        Some(CredentialDelivery::Environment) if vm => text.push_str(", enters the VM"),
        Some(CredentialDelivery::Proxy) => text.push_str(", through Pandra's proxy"),
        Some(CredentialDelivery::Environment) => text.push_str(", in an environment variable"),
        None => {}
    }
    text
}

/// The word messages use for a store, from its name in documents.
fn store_word(store: &str) -> &str {
    match store {
        "1password" => "1Password",
        "bitwarden" => "Bitwarden",
        "aws-secrets-manager" => "AWS Secrets Manager",
        other => other,
    }
}

/// The verdict's line for a problem: an input that is missing reads as the server needing it,
/// as the specification's illustration shows; any other problem is its message.
fn verdict_line(issue: &Issue) -> String {
    let details = issue.details.as_ref();
    let field = |key: &str| {
        details
            .and_then(|d| d.get(key))
            .and_then(serde_json::Value::as_str)
    };
    let config_disabled = details
        .and_then(|d| d.get("config_disabled"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    match (issue.code, field("server"), field("input")) {
        (IssueCode::InputMissing, Some(server), Some(input)) if config_disabled => {
            format!(
                "{} needs input \"{}\" (configuration is disabled; run on a terminal to enter it, or enable a configuration file)",
                Untrusted(server),
                Untrusted(input)
            )
        }
        (IssueCode::InputMissing, Some(server), Some(input)) => {
            format!("{} needs input \"{}\"", Untrusted(server), Untrusted(input))
        }
        _ => issue.message.clone(),
    }
}

/// What only a start can check, and the verdict with each problem and its first fix.
fn plan_verdict(text: &mut String, document: &DryRunDocument) {
    let _ = writeln!(
        text,
        "\nChecked when the run starts: {}\n",
        document.checked_at_start.join(", ")
    );
    if document.problems.is_empty() {
        text.push_str("Ready to run.\n");
    } else {
        let count = plural(document.problems.len(), "problem");
        let _ = writeln!(text, "Would not start ({count}):");
        for problem in &document.problems {
            for line in verdict_line(&problem.issue).lines() {
                let _ = writeln!(text, "  {line}");
            }
            // Every step: an approval's fix is the second, after the step that shows the agent.
            for step in &problem.remediation {
                text.push_str(&render::step_text(step, "    "));
            }
        }
    }
}

/// Where a run's fields on standard error go: two spaces in, under the progress line before
/// them, or at the start of their lines when no progress line precedes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldPlacement {
    /// Under a progress line.
    UnderProgress,
    /// Where no progress line is shown.
    Alone,
}

/// The fields `rows` on standard error, each `Label:` and its value, the values of the block
/// aligned two columns after the longest label; nothing when there are no rows.
pub(crate) fn render_fields(rows: &[(&str, String)], placement: FieldPlacement) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let indent = match placement {
        FieldPlacement::UnderProgress => "  ",
        FieldPlacement::Alone => "",
    };
    let mut text = pandra_ops::indented_fields_text(indent, rows);
    text.push('\n');
    text
}

/// The field that names a run's session and its agent by `agent_name`, the short name its
/// progress lines use, such as `Session:  9f2c4e1a7b3d (reviewer)`.
pub(crate) fn session_row(session: &SessionStarted, agent_name: &str) -> (&'static str, String) {
    (
        "Session:",
        format!("{} ({})", session.session_id.short(), Untrusted(agent_name)),
    )
}

/// The fields of the VM a run on the VM backend starts, after the `Session:` field: `VM:` with
/// its image as the run shows it, escaped as the session's agent is, its CPUs, and its memory,
/// and `Network:` with the preset and how many destinations it allows.
pub(crate) fn vm_fields(
    image: &str,
    (cpus, memory): (u32, MemorySize),
    network: SessionNetwork,
) -> [(&'static str, String); 2] {
    let unit = if cpus == 1 { "CPU" } else { "CPUs" };
    let destinations = if network.destinations == 1 {
        "destination"
    } else {
        "destinations"
    };
    [
        (
            "VM:",
            format!("{}, {cpus} {unit}, {memory} memory", Escaped(image)),
        ),
        (
            "Network:",
            format!(
                "{} ({} {destinations})",
                network.preset, network.destinations
            ),
        ),
    ]
}

/// The fields of a run whose agent's hooks are off: `Hooks:` with how many do not run, and the
/// line of each below it, escaped, when the run lists them (`-v`).
pub(crate) fn hooks_fields(count: usize, hooks: &[String]) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Hooks:", format!("off ({count} not run)"))];
    rows.extend(hooks.iter().map(|line| ("", Untrusted(line).to_string())));
    rows
}

/// The fields of the skills a run loaded, one for each list that holds names, such as
/// `Skills loaded:  lint`; none when all three are empty. `Skills not loaded:` leaves out
/// `pandra`, the name of Pandra's own skill, which a run gets without the user adding it.
pub(crate) fn skills_fields(skills: &RunSkills) -> Vec<(&'static str, String)> {
    let lists: [(&'static str, Vec<&String>); 3] = [
        ("Skills preloaded:", skills.preloaded.iter().collect()),
        ("Skills loaded:", skills.loaded.iter().collect()),
        (
            "Skills not loaded:",
            skills
                .not_loaded
                .iter()
                .filter(|name| name.as_str() != pandra_ops::SKILL_DIRECTORY)
                .collect(),
        ),
    ];
    lists
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(label, names)| (label, skill_names(names)))
        .collect()
}

/// A run's `Skills` lines in `session inspect`: the heading, then a row for each list that holds
/// names, with `loaded` split into `earlier`, the loaded skills the run did not load itself, and
/// `this run`, indented below it; none when every list is empty.
pub(crate) fn skills_lines(skills: &RunSkills) -> Vec<String> {
    let in_run: std::collections::HashSet<&String> = skills.loaded_in_run.iter().collect();
    let earlier: Vec<&String> = skills
        .loaded
        .iter()
        .filter(|name| !in_run.contains(name))
        .collect();
    let row = |label, names: &[String]| (!names.is_empty()).then(|| (label, skill_names(names)));
    let parts: Vec<(&str, String)> = (!earlier.is_empty())
        .then(|| ("  earlier", skill_names(earlier)))
        .into_iter()
        .chain(row("  this run", &skills.loaded_in_run))
        .collect();
    let loaded = (!parts.is_empty()).then(|| ("loaded", String::new()));
    let rows: Vec<(&str, String)> = row("preloaded", &skills.preloaded)
        .into_iter()
        .chain(loaded)
        .chain(parts)
        .chain(row("not loaded", &skills.not_loaded))
        .collect();
    if rows.is_empty() {
        return Vec::new();
    }
    super::sources::headed_lines("Skills", rows)
}

/// A run's answer as the harness gave it, followed by a newline; with an output schema, the
/// value on one line.
pub(crate) fn render_answer(answer: &FinalAnswer) -> String {
    let mut text = match (&answer.text, &answer.data) {
        (Some(text), _) => text.clone(),
        (None, Some(data)) => data.to_string(),
        (None, None) => String::new(),
    };
    text.push('\n');
    text
}

/// The line that tells that a run was interrupted, naming its session when it had one.
pub(crate) fn render_interrupted(session: Option<&SessionId>) -> String {
    match session {
        Some(session) => format!("interrupted, session {}\n", session.short()),
        None => "interrupted\n".to_owned(),
    }
}

/// What a run prints for its `error`: the line of an interrupted run, naming its `session`, for an
/// interruption that says no more than that, otherwise the error.
pub(crate) fn render_run_error(
    error: &ErrorObject,
    session: Option<&SessionId>,
    coloring: Coloring,
) -> String {
    if error.code == ErrorCode::Interrupted
        && (error.message.is_empty() || error.message == "cancelled" || session.is_some())
    {
        render_interrupted(session)
    } else {
        render::error_text(error, coloring)
    }
}

/// The field that names the workspace where a run's agent left files.
pub(crate) fn workspace_row(path: &Path) -> (&'static str, String) {
    ("Workspace:", Escaped(path.display()).to_string())
}

/// A VM's kernel as the output names it: the pinned version, or `local` for `[vm] kernel`.
pub(crate) fn kernel_text(kernel: Option<&str>) -> String {
    kernel.map_or_else(
        || "local".to_owned(),
        |version| Untrusted(version).to_string(),
    )
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{IssueCode, PlannedProblem, RemediationStep};

    use super::*;

    /// The fields leave out each empty list, are none when all three are, and escape a name
    /// the record held.
    #[test]
    fn the_skills_fields_show_the_lists_that_hold_names() {
        let lists = |preloaded: &[&str], loaded: &[&str], not_loaded: &[&str]| RunSkills {
            preloaded: preloaded.iter().map(|name| (*name).to_owned()).collect(),
            loaded: loaded.iter().map(|name| (*name).to_owned()).collect(),
            not_loaded: not_loaded.iter().map(|name| (*name).to_owned()).collect(),
            loaded_in_run: loaded.iter().map(|name| (*name).to_owned()).collect(),
        };
        let rows = [
            (
                "every list",
                lists(&["notes"], &["review", "lint"], &["simplify"]),
                "Skills preloaded:   notes\n\
                 Skills loaded:      review, lint\n\
                 Skills not loaded:  simplify\n",
            ),
            (
                "an empty list left out",
                lists(&[], &["review"], &[]),
                "Skills loaded:  review\n",
            ),
            ("every list empty", lists(&[], &[], &[]), ""),
            (
                "Pandra's own skill left out of not loaded",
                lists(&[], &["review"], &["pandra", "simplify"]),
                "Skills loaded:      review\n\
                 Skills not loaded:  simplify\n",
            ),
            (
                "Pandra's own skill the only one not loaded",
                lists(&[], &["review"], &["pandra"]),
                "Skills loaded:  review\n",
            ),
            (
                "Pandra's own skill loaded",
                lists(&["pandra"], &["pandra"], &[]),
                "Skills preloaded:  pandra\n\
                 Skills loaded:     pandra\n",
            ),
            (
                "a name with a control character",
                lists(&[], &["re\u{1b}[2Jview"], &[]),
                "Skills loaded:  re\\u{1b}[2Jview\n",
            ),
        ];
        for (name, skills, text) in rows {
            assert_eq!(
                render_fields(&skills_fields(&skills), FieldPlacement::Alone),
                text,
                "{name}"
            );
        }
    }

    /// A fix built from text a package chose reaches the terminal with its control characters
    /// escaped.
    #[test]
    fn dry_run_fix_lines_are_escaped() {
        let document = DryRunDocument {
            schema_version: "1.0".to_owned(),
            plan: headless_plan(),
            problems: vec![PlannedProblem {
                issue: Issue {
                    code: IssueCode::EnvMissing,
                    message: "the agent requires X".to_owned(),
                    details: None,
                },
                remediation: vec![RemediationStep {
                    command: Some("export \u{1b}[2JX=...".to_owned()),
                    needs_user: true,
                    description: "set it".to_owned(),
                }],
            }],
            checked_at_start: Vec::new(),
            exit_code: 1,
            warnings: Vec::new(),
        };
        let mut text = String::new();
        plan_verdict(&mut text, &document);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(text.contains("    To set it:\n      export "), "{text:?}");
    }

    /// A default origin JSON object.
    fn default_origin() -> serde_json::Value {
        serde_json::json!({"kind": "default", "key": null, "file": null, "line": null})
    }

    /// A generated workspace JSON object.
    fn generated_workspace() -> serde_json::Value {
        serde_json::json!({"kind": "generated", "path": null})
    }

    /// A headless plan with a generated workspace and no harness arguments.
    fn headless_plan() -> RunPlanDocument {
        plan("headless", &generated_workspace(), &serde_json::json!([]))
    }

    /// A plan of the default agent, with `mode`, `workspace`, and `harness_args` as given.
    fn plan(
        mode: &str,
        workspace: &serde_json::Value,
        harness_args: &serde_json::Value,
    ) -> RunPlanDocument {
        let default = default_origin();
        serde_json::from_value(serde_json::json!({
            "agent": {"reference": ".", "agent": "a", "package_digest": null,
                "approval": {"state": "not_applicable", "approved_digest": null,
                    "approved_at": null, "changes": []}},
            "harness": {"kind": "claude-code", "version": null, "path": null,
                "origin": default, "secret_proxy": true},
            "target": null, "dropped_target": null, "provider": null, "model": null,
            "effort": null,
            "permission_mode": {"value": "auto", "origin": default},
            "hooks": {"value": {"on": true, "hooks": []}, "origin": default},
            "mode": mode,
            "workspace": workspace,
            "prompt": "text", "prompt_append": 0, "environment": [], "credentials": [],
            "harness_args": harness_args,
            "mcp_servers": [],
            "added": {"instruction_sources": {"value": [], "origin": default},
                "skill_sources": {"value": [], "origin": default},
                "instructions": [], "skills": [], "removed": [],
                "files": {"instructions": [], "pandra_skills": [], "home_skills": null},
                "left_out": [], "preload_skills": {"value": [], "origin": default}},
            "backend": {"kind": "host"},
            "policy": null,
            "network": null
        }))
        .expect("a plan")
    }

    /// The backend's rows: the host's one row, and a VM's parts, each with where it was set; a
    /// resume's image is the session's, and a version the run reads at start is said so.
    #[test]
    fn the_backend_rows() {
        let host = plan_text(&headless_plan(), PlanOf::Run, "");
        assert!(
            host.lines().any(|line| line == "Backend     host"),
            "{host}"
        );

        let default = default_origin();
        let cpus = serde_json::json!({"kind": "flag", "key": "--cpus", "file": null, "line": null});
        let mut vm = headless_plan();
        vm.backend = serde_json::from_value(serde_json::json!({
            "kind": "vm",
            "image": {"value": "ghcr.io/acme/base:1", "origin": default},
            "kernel": "6.12.1",
            "cpus": {"value": 2, "origin": cpus},
            "memory": {"value": "4GiB", "origin": default},
            "harness": {"name": "claude-code", "version": "2.1.285"},
            "tokens": [],
        }))
        .expect("a VM backend");
        let text = plan_text(&vm, PlanOf::Run, "");
        let rows = [
            "Backend     vm",
            "            image ghcr.io/acme/base:1",
            "            kernel 6.12.1",
            "            cpus 2                                      --cpus",
            "            memory 4GiB",
            "            harness claude-code 2.1.285 (linux-arm64)",
        ];
        let at = text
            .lines()
            .position(|line| line == rows[0])
            .unwrap_or_else(|| panic!("a Backend row in\n{text}"));
        let found: Vec<&str> = text.lines().skip(at).take(rows.len()).collect();
        assert_eq!(found, rows, "{text}");

        vm.backend = serde_json::from_value(serde_json::json!({
            "kind": "vm",
            "image": null,
            "kernel": null,
            "cpus": {"value": 2, "origin": cpus},
            "memory": {"value": "4GiB", "origin": default},
            "harness": {"name": "claude-code", "version": null},
            "tokens": [],
        }))
        .expect("a VM backend");
        let text = plan_text(&vm, PlanOf::Resume, "");
        for line in [
            "            image kept from the session",
            "            kernel local",
            "            harness claude-code read at start",
        ] {
            assert!(
                text.lines().any(|found| found == line),
                "{line:?} in\n{text}"
            );
        }
    }

    /// The words of a credential's delivery: a VM run's say whether the value is injected on the
    /// host or enters the VM, in the credentials table and in an MCP server's secret input; a
    /// host run's keep the proxy's words.
    #[test]
    fn a_vm_plan_says_where_each_credential_goes() {
        let default = default_origin();
        let with = |delivery: &str| {
            let mut plan = headless_plan();
            plan.credentials = serde_json::from_value(serde_json::json!([{
                "variable": "ANTHROPIC_API_KEY", "login": "api-key", "provider": "anthropic",
                "secret": {"name": "k", "store": "env"}, "delivery": delivery,
                "origin_url": null, "origin": default,
            }]))
            .expect("a credential");
            plan.mcp_servers = serde_json::from_value(serde_json::json!([{
                "name": "notes",
                "identity": {"kind": "remote", "name": null, "registry": null, "version": null},
                "method": "remote",
                "destination": {"kind": "remote", "url": "https://notes.test/mcp",
                    "origin": "https://notes.test", "command": null},
                "required": true, "configuration": null,
                "inputs": [{"name": "token", "secret": true, "required": true,
                    "source": {"kind": "secret", "value": null, "secret": "t", "store": null,
                        "reference": null, "format": null, "delivery": delivery,
                        "origin": null}}],
            }]))
            .expect("a server");
            plan
        };
        let vm_backend = serde_json::json!({
            "kind": "vm", "image": null, "kernel": null,
            "cpus": {"value": 2, "origin": default},
            "memory": {"value": "4GiB", "origin": default},
            "harness": {"name": "claude-code", "version": null},
            "tokens": [],
        });
        for (row, delivery, vm, credential, input) in [
            (
                "a VM run's injected credential",
                "proxy",
                true,
                "  ANTHROPIC_API_KEY  secret k (env), injected on the host",
                "token  secret t, injected on the host",
            ),
            (
                "a VM run's assigned value",
                "environment",
                true,
                "  ANTHROPIC_API_KEY  secret k (env), enters the VM",
                "token  secret t, enters the VM",
            ),
            (
                "a host run's proxied credential",
                "proxy",
                false,
                "  ANTHROPIC_API_KEY  secret k (env), through Pandra's proxy",
                "token  secret t, through Pandra's proxy",
            ),
        ] {
            let mut plan = with(delivery);
            if vm {
                plan.backend = serde_json::from_value(vm_backend.clone()).expect("a VM backend");
            }

            let text = plan_text(&plan, PlanOf::Run, "");

            assert!(
                text.lines().any(|line| line == credential),
                "{row}: {credential:?} in\n{text}"
            );
            assert!(
                text.lines().any(|line| line
                    .trim_start()
                    .strip_prefix("Inputs:")
                    .is_some_and(|rest| rest.trim() == input)),
                "{row}: {input:?} in\n{text}"
            );
        }
    }

    /// A VM plan with the host's login and no target credential shows the login and each token
    /// for named hosts in the credentials table; a host plan has no such row.
    #[test]
    fn a_vm_plan_shows_the_hosts_login_and_its_tokens() {
        let default = default_origin();
        let mut vm = headless_plan();
        vm.backend = serde_json::from_value(serde_json::json!({
            "kind": "vm", "image": null, "kernel": null,
            "cpus": {"value": 2, "origin": default},
            "memory": {"value": "4GiB", "origin": default},
            "harness": {"name": "claude-code", "version": null},
            "login": {"hosts": ["api.anthropic.com:443"]},
            "tokens": [{
                "name": "github",
                "secret": {"name": "gh", "store": "env"},
                "hosts": ["github.com", "api.github.com"],
                "env": "GH_TOKEN",
                "origin": {"kind": "file", "key": null, "file": "/c.toml", "line": 4},
            }],
        }))
        .expect("a VM backend");
        let host = headless_plan();

        let vm_text = plan_text(&vm, PlanOf::Run, "");
        let host_text = plan_text(&host, PlanOf::Run, "");

        let section: Vec<&str> = vm_text
            .lines()
            .skip_while(|line| *line != "Credentials")
            .take(3)
            .collect();
        assert_eq!(
            section,
            [
                "Credentials",
                "  login         the claude-code login on this computer, injected on the host",
                "  token github  secret gh (env), injected on the host for github.com, api.github.com"
            ],
            "{vm_text}"
        );
        assert!(!host_text.contains("Credentials"), "{host_text}");
    }

    /// The plan's rows name where their values come from: each run of harness arguments from
    /// one origin is a row, and the workspace names the flag that chose it; on a resume, the
    /// workspace is the session's.
    #[test]
    fn plan_rows_show_their_origins() {
        let target =
            serde_json::json!({"kind": "target", "key": "work", "file": null, "line": null});
        let dashes = serde_json::json!({"kind": "flag", "key": "--", "file": null, "line": null});
        let args = serde_json::json!([
            {"value": "--add-dir", "origin": target},
            {"value": "/opt/t", "origin": target},
            {"value": "--add-dir", "origin": dashes},
            {"value": "/tmp", "origin": dashes},
        ]);
        let run = plan_text(
            &plan("tui", &generated_workspace(), &args),
            PlanOf::Run,
            "--tui",
        );
        for line in [
            "Workspace   new empty directory                         --workspace",
            "Arguments   --add-dir /opt/t                            target work",
            "            --add-dir /tmp                              --",
        ] {
            assert!(run.lines().any(|found| found == line), "{line:?} in\n{run}");
        }

        let worktree = serde_json::json!({"kind": "worktree", "path": null});
        let run = plan_text(
            &plan("headless", &worktree, &serde_json::json!([])),
            PlanOf::Run,
            "",
        );
        let line = "Workspace   new Git worktree                            --worktree";
        assert!(run.lines().any(|found| found == line), "{line:?} in\n{run}");

        let kept = serde_json::json!({"kind": "generated", "path": "/d/workspaces/9f2c4e1a7b3d"});
        let resume = plan_text(
            &plan("headless", &kept, &serde_json::json!([])),
            PlanOf::Resume,
            "",
        );
        let line = "Workspace   /d/workspaces/9f2c4e1a7b3d                  kept from the session";
        assert!(
            resume.lines().any(|found| found == line),
            "{line:?} in\n{resume}"
        );

        // A value longer than the value column keeps two spaces before its origin, and a Git
        // agent's digest reads as a digest, not as part of a reference.
        let mut long = headless_plan();
        long.agent.agent = "https://git.example/acme/agents.git//reviewer".to_owned();
        long.agent.package_digest = Some(
            serde_json::from_value(serde_json::json!(
                "sha256:a4ef011fc308c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ff"
            ))
            .expect("a digest"),
        );
        long.harness.path = Some("/tmp/a-long-path/to-an-older-install/old-claude".to_owned());
        long.harness.origin = serde_json::from_value(
            serde_json::json!({"kind": "harness", "key": null, "file": null, "line": null}),
        )
        .expect("an origin");
        let run = plan_text(&long, PlanOf::Run, "");
        for line in [
            "Agent       https://git.example/acme/agents.git//reviewer (sha256:a4ef011fc308)",
            "Harness     claude-code at /tmp/a-long-path/to-an-older-install/old-claude  harness settings",
        ] {
            assert!(run.lines().any(|found| found == line), "{line:?} in\n{run}");
        }
    }
}
