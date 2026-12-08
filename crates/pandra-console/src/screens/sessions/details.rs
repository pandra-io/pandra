//! A session's `Details` tab's rows: the fields `pandra session inspect` shows, each item of a
//! list on a row of its own.

use pandra_ops::session::state_name;
use pandra_protocol::{
    AddedRun, AddedSource, GuildLabel, HarnessKind, InstructionsMode, Outcome,
    RecordedInstructions, RunDetail, RunSkills, SessionBackendDetail, SessionDetail, SessionName,
};

use crate::list::Rows;
use crate::style::{Tone, outcome_tone};
use crate::text::cell;

/// A part a row of a session's `Details` names, which Enter opens when a panel lists it.
#[derive(Debug, Clone)]
pub(crate) enum SessionLink {
    /// The agent, by its identity.
    Agent(String),
    Target(String),
    Harness(HarnessKind),
}

/// What a row of a session's `Details` holds, which Enter and `y` read.
#[derive(Debug, Clone)]
pub(crate) enum RowKind {
    /// A value, which `y` copies.
    Value,
    /// A value that names a part, which Enter opens and whose name `y` copies.
    Link(SessionLink),
    /// A heading, such as `Runs` or a group of skills, which holds no value.
    Heading,
}

/// The rows of a session's `Details` tab, as labels and the values under them: the first value
/// beside its label, each later one on a row of its own with an empty label, with the tone of each
/// value's state and what each row holds.
#[derive(Debug, Default)]
pub(crate) struct Details {
    pub(crate) rows: Rows,
    pub(crate) tones: Vec<Tone>,
    pub(crate) kinds: Vec<RowKind>,
}

impl Details {
    fn row(&mut self, label: &str, value: String) {
        self.toned(label, value, Tone::Plain);
    }

    fn toned(&mut self, label: &str, value: String, tone: Tone) {
        self.rows.push(vec![label.to_owned(), value]);
        self.tones.push(tone);
        self.kinds.push(RowKind::Value);
    }

    /// A row that names the part `link`.
    fn linked(&mut self, label: &str, value: String, link: SessionLink) {
        self.row(label, value);
        if let Some(last) = self.kinds.last_mut() {
            *last = RowKind::Link(link);
        }
    }

    /// `label` beside the first of `values`, and each later one under it.
    fn list(&mut self, label: &str, values: impl IntoIterator<Item = String>) {
        for (index, value) in values.into_iter().enumerate() {
            self.row(if index == 0 { label } else { "" }, value);
        }
    }

    /// A row of `text` alone, such as `Runs`.
    fn heading(&mut self, text: String) {
        self.rows.push(vec![text]);
        self.tones.push(Tone::Plain);
        self.kinds.push(RowKind::Heading);
    }

    /// A heading in the value column beside `label`, such as a group of skills.
    fn value_heading(&mut self, label: &str, text: &str) {
        self.rows.push(vec![label.to_owned(), text.to_owned()]);
        self.tones.push(Tone::Plain);
        self.kinds.push(RowKind::Heading);
    }
}

/// The rows of a session's `Details` tab, with each row's tone: every field
/// `pandra session inspect` prints for the session, in its order, then under `Runs` each run under
/// a heading row of its short ID, each item of a list on a row of its own. Every value a package,
/// a guild, or the configuration chose is drawn through [`cell`].
pub(super) fn session_rows(session: &SessionDetail) -> Details {
    let mut fields = Details::default();
    let optional = |value: Option<&str>, none: &str| value.map_or_else(|| none.to_owned(), cell);
    let short = |text: &str| cell(text.get(..12).unwrap_or(text));
    fields.row("Session", session.session_id.to_string());
    fields.row(
        "Name",
        optional(session.name.as_ref().map(SessionName::as_str), "-"),
    );
    fields.linked(
        "Agent",
        cell(&session.agent),
        SessionLink::Agent(session.agent.clone()),
    );
    fields.row("Digest", session.package_digest.to_string());
    if let Some(provenance) = &session.provenance {
        if let Some(source) = &provenance.source {
            fields.row("Source", crate::display::source_text(source));
        }
        if let Some(base) = &provenance.base {
            fields.row("Base", crate::display::base_text(base));
        }
    }
    guild_rows(&mut fields, "", session.guild.as_ref(), None);
    match &session.target {
        Some(target) => fields.linked("Target", cell(target), SessionLink::Target(target.clone())),
        None => fields.row("Target", "none".to_owned()),
    }
    fields.linked(
        "Harness",
        session.harness.to_string(),
        SessionLink::Harness(session.harness),
    );
    fields.list("Backend", backend_values(&session.backend));
    fields.row("State", state_name(session.state).to_owned());
    fields.row(
        "Last run",
        session
            .last_run_outcome
            .map_or("-", Outcome::as_str)
            .to_owned(),
    );
    fields.row("Workspace", cell(&session.workspace));
    if let Some(worktree) = &session.worktree {
        fields.row("Branch", cell(&worktree.branch));
        fields.row("From", short(&worktree.start_commit));
    }
    fields.row("Harness home", cell(&session.harness_home));
    if let Some(environment) = &session.environment {
        fields.row("Environment", short(environment));
    }
    fields.row("Created", session.created_at.to_string());
    fields.row("Updated", session.updated_at.to_string());
    if session.instructions_mode == Some(InstructionsMode::Replace) {
        fields.row("Instructions", "replace".to_owned());
    }
    if let Some(preload) = &session.preload {
        fields.list(
            "Preload",
            preload.skills.iter().map(|skill| match skill.bytes {
                Some(bytes) => format!("{} ({})", cell(&skill.name), crate::text::size(bytes)),
                None => format!("{} (not found)", cell(&skill.name)),
            }),
        );
    }
    if let Some(ancestry) = &session.ancestry {
        let parent = match ancestry.parent_session {
            Some(parent) => format!("{} (run {})", parent.short(), ancestry.parent_run.short()),
            None => format!("run {}", ancestry.parent_run.short()),
        };
        fields.row("Parent", parent);
    }
    let agents: Vec<String> = session
        .children
        .iter()
        .map(|child| cell(&child.agent))
        .collect();
    let width = agents
        .iter()
        .map(|agent| crate::text::width(agent))
        .max()
        .unwrap_or_default();
    fields.list(
        "Children",
        session.children.iter().zip(&agents).map(|(child, agent)| {
            let pad = " ".repeat(width - crate::text::width(agent));
            format!(
                "{}  {agent}{pad}  {}",
                child.session_id.short(),
                state_name(child.state)
            )
        }),
    );
    if !session.runs.is_empty() {
        fields.heading("Runs".to_owned());
    }
    for run in &session.runs {
        run_rows(&mut fields, run);
    }
    fields
}

/// The values of a session's `Backend` row, as `session inspect` gives them: the backend, and on
/// the VM backend its disk, its image, the preset recorded for the disk, and each destination
/// approved for it.
fn backend_values(backend: &SessionBackendDetail) -> impl Iterator<Item = String> + '_ {
    let disk = backend
        .disk
        .iter()
        .map(|disk| format!("disk {}", cell(disk)));
    let image = backend
        .image
        .iter()
        .map(|image| format!("image {}", cell(image)));
    let network = backend
        .recorded_network
        .map(|network| format!("network {network} (recorded)"));
    let approved = backend
        .approved_hosts
        .iter()
        .map(|host| format!("approved {}", cell(host)));
    std::iter::once(backend.kind.to_string())
        .chain(disk)
        .chain(image)
        .chain(network)
        .chain(approved)
}

/// A run's rows: its short ID beside `Run`, then the rest two columns deeper: the rows `session inspect`
/// prints for it, a row the record lacks a value for left out.
fn run_rows(fields: &mut Details, run: &RunDetail) {
    fields.row("Run", run.run_id.short());
    let effective = &run.effective;
    let turn = run
        .guild
        .as_ref()
        .and_then(|label| label.quest.as_ref())
        .map(|quest| quest.turn);
    guild_rows(
        fields,
        "  ",
        run.guild.as_ref().map(GuildLabel::from).as_ref(),
        turn,
    );
    if let Some(harness) = effective.harness {
        let mut text = harness.to_string();
        if let Some(version) = &effective.harness_version {
            text = format!("{text} {}", cell(version));
        }
        if let Some(path) = &effective.harness_path {
            text = format!("{text} at {}", cell(path));
        }
        fields.row("  Harness", text);
    }
    for (label, value) in [
        ("  Provider", &effective.provider),
        ("  Model", &effective.model),
        ("  Effort", &effective.effort),
    ] {
        if let Some(value) = value {
            fields.row(label, cell(value));
        }
    }
    if let Some(mode) = effective.permission_mode {
        fields.row("  Permission", mode.as_str().to_owned());
    }
    fields.row("  Mode", run.mode.as_str().to_owned());
    if let Some(vm) = &run.vm {
        fields.list(
            "  Backend",
            [
                "vm".to_owned(),
                format!("image {}", cell(&vm.image)),
                format!(
                    "kernel {}",
                    vm.kernel
                        .as_deref()
                        .map_or_else(|| "local".to_owned(), cell)
                ),
                format!("cpus {}", vm.cpus),
                format!("memory {}", vm.memory),
                format!("network {}", vm.network),
            ]
            .into_iter()
            .chain(
                vm.allow_hosts
                    .iter()
                    .map(|host| format!("allow-host {}", cell(host))),
            )
            .chain(
                vm.publish
                    .iter()
                    .map(|port| format!("publish {}", cell(port))),
            ),
        );
    }
    if effective.harness_args > 0 {
        fields.row(
            "  Arguments",
            format!("{} after --", effective.harness_args),
        );
    }
    fields.list(
        "  MCP servers",
        run.mcp_servers.iter().map(|(server, used)| {
            let configuration = used
                .configuration
                .as_deref()
                .map_or_else(|| "as packaged".to_owned(), cell);
            format!("{} {configuration}", cell(server))
        }),
    );
    let (outcome, tone) = match (run.outcome, run.exit_code) {
        (Some(outcome), Some(code)) => (
            format!("{}, exit code {code}", outcome.as_str()),
            outcome_tone(Some(outcome)),
        ),
        (Some(outcome), None) => (outcome.as_str().to_owned(), outcome_tone(Some(outcome))),
        (None, _) => ("running".to_owned(), outcome_tone(None)),
    };
    fields.toned("  Outcome", outcome, tone);
    if let Some(skills) = &run.skills {
        skill_rows(fields, skills);
    }
    added_rows(fields, &run.added, run.effective.harness);
}

/// A run's `Skills`, grouped by how they reached its conversation: a heading row of each group
/// that has a skill, `Preloaded`, `Loaded earlier`, `Loaded in this run`, and `Not loaded` in
/// that order, and each skill on a row of its own under it.
fn skill_rows(fields: &mut Details, skills: &RunSkills) {
    // Indexed once, so a long record is compared in one pass, as the command line does.
    let in_run: std::collections::HashSet<&String> = skills.loaded_in_run.iter().collect();
    let earlier: Vec<&String> = skills
        .loaded
        .iter()
        .filter(|name| !in_run.contains(name))
        .collect();
    let groups: [(&str, Vec<&String>); 4] = [
        ("Preloaded", skills.preloaded.iter().collect()),
        ("Loaded earlier", earlier),
        ("Loaded in this run", skills.loaded_in_run.iter().collect()),
        ("Not loaded", skills.not_loaded.iter().collect()),
    ];
    let mut label = "  Skills";
    for (group, names) in groups.into_iter().filter(|(_, names)| !names.is_empty()) {
        fields.value_heading(label, group);
        label = "";
        for name in names {
            fields.row("", format!("  {}", cell(name)));
        }
    }
}

/// A run's `Added`: each source of instructions, each source of skills, and each skill Pandra
/// added, on a row of its own.
fn added_rows(fields: &mut Details, added: &AddedRun, harness: Option<HarnessKind>) {
    // A skill guide the sources chose and the run did not get: the harness has its own.
    let guide = (added.instruction_sources.contains(&AddedSource::SkillGuide)
        && !added
            .instructions
            .iter()
            .any(|text| text.source == AddedSource::SkillGuide))
    .then(|| {
        let source = AddedSource::SkillGuide.as_str();
        harness.map_or_else(
            || format!("instructions {source} not given"),
            |harness| format!("instructions {source} not supported by {harness}"),
        )
    });
    let instructions = |label: &'static str, recorded: &[RecordedInstructions]| {
        recorded
            .iter()
            .map(move |instructions| {
                let digest = &instructions.sha256;
                let mut text = format!("{label} {}", instructions.source.as_str());
                for path in &instructions.paths {
                    text.push(' ');
                    text.push_str(&cell(path));
                }
                text.push(' ');
                text.push_str(&cell(digest.get(..12).unwrap_or(digest)));
                text
            })
            .collect::<Vec<_>>()
    };
    fields.list(
        "  Added",
        guide
            .into_iter()
            .chain(instructions("instructions", &added.instructions))
            .chain(instructions(
                "first launch",
                &added.first_launch_instructions,
            ))
            .chain(
                added
                    .skill_sources
                    .iter()
                    .map(|source| format!("skills from {}", source.as_str())),
            )
            .chain(
                added
                    .skills
                    .iter()
                    .map(|skill| format!("skill {}", cell(skill))),
            ),
    );
}

/// The `Guild` and `Quest` rows of what a session or a run recorded, `indent` before each label,
/// the quest ending with a run's `turn`; none for what no guild started.
fn guild_rows(fields: &mut Details, indent: &str, label: Option<&GuildLabel>, turn: Option<u32>) {
    let Some(label) = label else {
        return;
    };
    let profile = label
        .guild
        .profile
        .as_ref()
        .map_or_else(String::new, |profile| format!(", profile {profile}"));
    fields.row(
        &format!("{indent}Guild"),
        format!(
            "{}, member {}{profile}",
            cell(&label.guild.file),
            label.guild.member
        ),
    );
    if let Some(quest) = &label.quest {
        let place = match &quest.check_of {
            Some(step) => format!("check {} of {step}", quest.step),
            None => format!("step {}", quest.step),
        };
        let turn = turn.map_or_else(String::new, |turn| format!(", turn {turn}"));
        fields.row(
            &format!("{indent}Quest"),
            format!(
                "{} {}, attempt {}, {place}{turn}",
                quest.name,
                quest.id.short(),
                quest.attempt
            ),
        );
    }
}
