//! `--instruction-sources` and `--skill-sources`: the sources of the instructions and skills that
//! Pandra adds to a run, replacing the configured lists for one invocation, and how dry runs and
//! session records show those additions.

use clap::builder::{EnumValueParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{Args, ValueEnum};
use pandra_ops::{SkillNamespaces, removed_line};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    AddedRun, AddedSource, HarnessKind, Planned, PlannedAdded, PlannedPreload, RecordedInstructions,
};

use super::display::plan_row;
use crate::progress::size;
use crate::render::{SHORT_DIGEST_LEN, comma_list};

/// The source selection shared by run and resume.
#[derive(Debug, Clone, Args)]
pub(crate) struct SourceArgs {
    /// The sources of instructions added to the run, replacing the configured list for this
    /// invocation; repeatable, and "none" alone for none.
    #[arg(long, value_name = "SOURCE", value_parser = EnumValueParser::<InstructionSourceArg>::new().map(InstructionSourceArg::source))]
    pub(crate) instruction_sources: Vec<Option<AddedSource>>,

    /// The sources of skills added to the run, replacing the configured list for this
    /// invocation; repeatable, and "none" alone for none.
    #[arg(long, value_name = "SOURCE", value_parser = EnumValueParser::<SkillSourceArg>::new().map(SkillSourceArg::source))]
    pub(crate) skill_sources: Vec<Option<AddedSource>>,
}

impl SourceArgs {
    /// The usage error when `none` is combined with a source.
    pub(crate) fn usage_error(&self, command: &str) -> Option<clap::Error> {
        sources_usage("--instruction-sources", &self.instruction_sources)
            .or_else(|| sources_usage("--skill-sources", &self.skill_sources))
            .map(|message| super::usage_error(command, ErrorKind::ArgumentConflict, &message))
    }
}

/// A value of `--instruction-sources`.
// The variants have no doc comments, which clap would show in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum InstructionSourceArg {
    None,
    Pandra,
    Home,
    Repo,
    SkillGuide,
}

impl InstructionSourceArg {
    /// The source this value names; `None` for `none`.
    const fn source(self) -> Option<AddedSource> {
        match self {
            Self::None => None,
            Self::Pandra => Some(AddedSource::Pandra),
            Self::Home => Some(AddedSource::Home),
            Self::Repo => Some(AddedSource::Repo),
            Self::SkillGuide => Some(AddedSource::SkillGuide),
        }
    }
}

/// A value of `--skill-sources`: a repository's skills are not a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SkillSourceArg {
    None,
    Pandra,
    Home,
}

impl SkillSourceArg {
    /// The source this value names; `None` for `none`.
    const fn source(self) -> Option<AddedSource> {
        match self {
            Self::None => None,
            Self::Pandra => Some(AddedSource::Pandra),
            Self::Home => Some(AddedSource::Home),
        }
    }
}

/// The list a flag's `values` give: `None` when the flag is not given, the empty list for
/// `none`, and each source once, in order.
pub(crate) fn sources(values: &[Option<AddedSource>]) -> Option<Vec<AddedSource>> {
    if values.is_empty() {
        return None;
    }
    let mut sources = Vec::new();
    for source in values.iter().flatten() {
        if !sources.contains(source) {
            sources.push(*source);
        }
    }
    Some(sources)
}

/// What is wrong with `values` given to `flag`: `none` together with a source.
fn sources_usage(flag: &str, values: &[Option<AddedSource>]) -> Option<String> {
    let none = values.contains(&None);
    (none && values.iter().any(Option::is_some))
        .then(|| format!("{flag} none stands for no source and cannot be given with a source"))
}

/// `value` after `yes`, as the dry run and `session inspect` show what a source adds to a run.
fn yes(value: &str) -> String {
    format!("yes  {value}")
}

/// `value` after `no`, or `no` alone when `value` is empty: what a run does not get.
fn no(value: &str) -> String {
    format!("no   {value}").trim_end().to_owned()
}

/// Paths of instruction files, escaped and joined with commas.
fn recorded_paths<'a>(paths: impl IntoIterator<Item = &'a String>) -> String {
    comma_list(paths.into_iter().map(Escaped), ", ")
}

/// The names of skills, each escaped, joined with commas.
pub(super) fn skill_names<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    comma_list(names.into_iter().map(Untrusted), ", ")
}

/// The `Added` group: whether the run gets each source's instructions and skills, with their
/// files and the skill names also when the sources leave them out, the skill guide when the
/// sources hold it, the origin of the sources, and what Pandra removes from those skills when it
/// removes anything. Left out when no source is chosen and no source finds a file.
pub(super) fn plan_added(text: &mut String, added: &PlannedAdded, harness: HarnessKind) {
    let files = &added.files;
    if added.instruction_sources.value.is_empty()
        && added.skill_sources.value.is_empty()
        && files.instructions.is_empty()
        && files.pandra_skills.is_empty()
    {
        return;
    }
    text.push_str("\nAdded\n");
    let origin = added.instruction_sources.origin.word();
    let guide = added
        .instruction_sources
        .value
        .contains(&AddedSource::SkillGuide);
    let width = source_width(guide.then_some(AddedSource::SkillGuide));
    // The group's label goes on its first row only.
    let mut label = "instructions";
    if guide {
        let value = if given(&added.instructions, AddedSource::SkillGuide) {
            yes(BUILT_IN)
        } else {
            no(&format!("not supported by {harness}"))
        };
        let row = source_label(label, AddedSource::SkillGuide.as_str(), width);
        plan_row(text, &row, value, &origin);
        label = "";
    }
    for source in [AddedSource::Pandra, AddedSource::Home, AddedSource::Repo] {
        let found = files
            .instructions
            .iter()
            .filter(|found| found.source == source)
            .flat_map(|found| &found.paths);
        let paths = recorded_paths(found);
        let paths = match (paths.is_empty(), source) {
            (false, _) => paths,
            (true, AddedSource::Pandra) => "AGENTS.md not found".to_owned(),
            (true, _) => "no files found".to_owned(),
        };
        let value = if given(&added.instructions, source) {
            yes(&paths)
        } else {
            no(&paths)
        };
        let row = source_label(label, source.as_str(), width);
        plan_row(text, &row, value, &origin);
        label = "";
        let left_out: Vec<String> = added
            .left_out
            .iter()
            .filter(|file| file.source == source)
            .map(|file| format!("{} ({})", Escaped(&file.path), file.reason))
            .collect();
        if !left_out.is_empty() {
            let value = format!("left out  {}", left_out.join(", "));
            plan_row(text, &source_label("", "", width), value, "");
        }
    }
    let origin = added.skill_sources.origin.word();
    let pandra = match (added.skills.is_empty(), files.pandra_skills.is_empty()) {
        (false, _) => yes(&skill_names(&added.skills)),
        (true, false) => no(&skill_names(&files.pandra_skills)),
        (true, true) => no("skills not found"),
    };
    let home = match &files.home_skills {
        Some(dir) if added.skill_sources.value.contains(&AddedSource::Home) => {
            yes(&Escaped(dir).to_string())
        }
        Some(dir) => no(&Escaped(dir).to_string()),
        None => no(&format!("not supported by {harness}")),
    };
    plan_row(
        text,
        &source_label("skills", "pandra", width),
        pandra,
        &origin,
    );
    plan_row(text, &source_label("", "home", width), home, &origin);
    let namespaces: SkillNamespaces = std::iter::empty().collect();
    if let Some(removed) = removed_line(&added.removed, &namespaces) {
        plan_row(text, &format!("  {:<12}", "removed"), removed, "");
    }
}

/// The `Preload` row: each preloaded skill with the size of its `SKILL.md`, then each entry the
/// run does not install, with the key that chose the list; no row for an empty list.
pub(super) fn plan_preload(text: &mut String, preload: &Planned<Vec<PlannedPreload>>) {
    if preload.value.is_empty() {
        return;
    }
    let entries = preload_entries(&preload.value);
    plan_row(text, "Preload", entries, preload.origin.word());
}

/// Preloaded skills, each escaped with the size of its `SKILL.md`, or `not found`, joined with
/// commas.
pub(crate) fn preload_entries(entries: &[PlannedPreload]) -> String {
    let entries = entries.iter().map(|entry| match entry.bytes {
        Some(bytes) => format!("{} ({})", Untrusted(&entry.name), size(bytes)),
        None => format!("{} (not found)", Untrusted(&entry.name)),
    });
    comma_list(entries, ", ")
}

/// The label of an `Added` row: the group's label, on its first row only, and the source in a
/// column `width` wide.
fn source_label(label: &str, source: &str, width: usize) -> String {
    format!("  {label:<12}  {source:<width$}")
}

/// What the rows of the skill guide say in place of its files: its text is Pandra's own.
const BUILT_IN: &str = "built in";

/// Whether `instructions` hold text from `source`.
fn given(instructions: &[RecordedInstructions], source: AddedSource) -> bool {
    instructions.iter().any(|text| text.source == source)
}

/// The width of the `Added` group's source column: the longest of the sources every group shows
/// and of `extra`.
fn source_width(extra: impl IntoIterator<Item = AddedSource>) -> usize {
    [AddedSource::Pandra, AddedSource::Home, AddedSource::Repo]
        .into_iter()
        .chain(extra)
        .map(|source| source.as_str().len())
        .max()
        .unwrap_or_default()
}

/// The `Added` rows of a run, as the dry run prints them: whether it got each source's
/// instructions, with their paths and the start of their digest, a chosen skill guide that
/// `harness` does not take, the digests of its first launch's on a resume of a harness that keeps
/// them, and whether it got skills, with their names. Nothing for a run whose two source lists
/// were empty and that keeps no first launch's instructions.
pub(crate) fn added_lines(added: &AddedRun, harness: Option<HarnessKind>) -> Vec<String> {
    if added.instruction_sources.is_empty()
        && added.skill_sources.is_empty()
        && added.first_launch_instructions.is_empty()
    {
        return Vec::new();
    }
    let width = source_width(
        added.instruction_sources.iter().copied().chain(
            added
                .first_launch_instructions
                .iter()
                .map(|text| text.source),
        ),
    );
    // A guide the sources chose and the run did not get: the harness has its own.
    let guide = (added.instruction_sources.contains(&AddedSource::SkillGuide)
        && !given(&added.instructions, AddedSource::SkillGuide))
    .then(|| {
        let reason = harness.map(|harness| format!("not supported by {harness}"));
        let value = no(reason.as_deref().unwrap_or_default());
        let source = AddedSource::SkillGuide.as_str();
        ("instructions", format!("{source:<width$}  {value}"))
    });
    let label = if guide.is_some() { "" } else { "instructions" };
    let instructions: Vec<(&str, String)> = guide
        .into_iter()
        .chain(recorded_rows(label, &added.instructions, width))
        .collect();
    let first_launch = recorded_rows("first launch", &added.first_launch_instructions, width);
    let instructions = if instructions.is_empty() {
        vec![("instructions", no(""))]
    } else {
        instructions
    };
    let skills = if added.skills.is_empty() {
        no("")
    } else {
        format!(
            "{:<width$}  {}",
            AddedSource::Pandra.as_str(),
            yes(&skill_names(&added.skills))
        )
    };
    let rows = instructions
        .into_iter()
        .chain(first_launch)
        .chain([("skills", skills)]);
    headed_lines("Added", rows)
}

/// A heading of a run's block in `session inspect`, such as `Added`, on a line of its own, then each row under it: its label in a column 14 wide, then its value, or the label alone
/// when the value is empty.
pub(crate) fn headed_lines<'a>(
    heading: &str,
    rows: impl IntoIterator<Item = (&'a str, String)>,
) -> Vec<String> {
    std::iter::once(format!("  {heading}"))
        .chain(rows.into_iter().map(|(label, value)| {
            if value.is_empty() {
                format!("    {label}")
            } else {
                format!("    {label:<14}{value}")
            }
        }))
        .collect()
}

/// A row per recorded source, `label` on the first: the source in a column `width` wide, its
/// paths, `built in` for the skill guide, or nothing for an entry kept without them, and its short
/// digest.
fn recorded_rows<'a>(
    label: &'a str,
    recorded: &[RecordedInstructions],
    width: usize,
) -> Vec<(&'a str, String)> {
    recorded
        .iter()
        .enumerate()
        .map(|(index, instructions)| {
            let digest = &instructions.sha256;
            let short = digest.get(..SHORT_DIGEST_LEN).unwrap_or(digest);
            let value = match (instructions.source, instructions.paths.is_empty()) {
                (AddedSource::SkillGuide, _) => yes(&format!("{BUILT_IN}  {}", Untrusted(short))),
                // A first launch's instructions in a run's record keep their digest alone.
                (_, true) => yes(&Untrusted(short).to_string()),
                (_, false) => yes(&format!(
                    "{}  {}",
                    recorded_paths(&instructions.paths),
                    Untrusted(short)
                )),
            };
            let label = if index == 0 { label } else { "" };
            (
                label,
                format!("{:<width$}  {value}", instructions.source.as_str()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each value of the flags names its own source.
    #[test]
    fn each_value_names_its_source() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            sources: SourceArgs,
        }
        let cli = <Cli as clap::Parser>::try_parse_from([
            "pandra",
            "--instruction-sources",
            "pandra",
            "--instruction-sources",
            "home",
            "--instruction-sources",
            "repo",
            "--instruction-sources",
            "skill-guide",
            "--skill-sources",
            "pandra",
            "--skill-sources",
            "home",
        ])
        .expect("the flags parse");
        assert_eq!(
            cli.sources.instruction_sources,
            [
                Some(AddedSource::Pandra),
                Some(AddedSource::Home),
                Some(AddedSource::Repo),
                Some(AddedSource::SkillGuide)
            ]
        );
        assert_eq!(
            cli.sources.skill_sources,
            [Some(AddedSource::Pandra), Some(AddedSource::Home)]
        );
    }

    fn recorded(source: AddedSource, paths: &[&str], byte: &str) -> RecordedInstructions {
        RecordedInstructions {
            source,
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            sha256: byte.repeat(32),
        }
    }

    /// A run whose two source lists were empty has no `Added` group; otherwise each recorded
    /// source has a row of its own.
    #[test]
    fn the_added_group_says_no_or_is_left_out() {
        let home = recorded(AddedSource::Home, &["/home/me/.claude/CLAUDE.md"], "cd");
        let pandra = recorded(
            AddedSource::Pandra,
            &["/home/me/.config/pandra/AGENTS.md"],
            "ab",
        );
        let repo = recorded(
            AddedSource::Repo,
            &["/src/app/CLAUDE.md", "/src/app/AGENTS.md"],
            "ef",
        );
        let claude = Some(HarnessKind::ClaudeCode);
        let cases: [(&str, AddedRun, Option<HarnessKind>, &[&str]); 4] = [
            ("no sources", AddedRun::default(), claude, &[]),
            (
                "a source that added nothing",
                AddedRun {
                    instruction_sources: vec![AddedSource::Pandra],
                    ..AddedRun::default()
                },
                claude,
                &["  Added", "    instructions  no", "    skills        no"],
            ),
            (
                "no sources on a resume that keeps the first launch's digests",
                AddedRun {
                    first_launch_instructions: vec![recorded(AddedSource::Pandra, &[], "ab")],
                    ..AddedRun::default()
                },
                claude,
                &[
                    "  Added",
                    "    instructions  no",
                    "    first launch  pandra  yes  abababababab",
                    "    skills        no",
                ],
            ),
            (
                "three sources",
                AddedRun {
                    instruction_sources: vec![
                        AddedSource::Home,
                        AddedSource::Pandra,
                        AddedSource::Repo,
                    ],
                    instructions: vec![home, pandra, repo],
                    ..AddedRun::default()
                },
                claude,
                &[
                    "  Added",
                    "    instructions  home    yes  /home/me/.claude/CLAUDE.md  cdcdcdcdcdcd",
                    "                  pandra  yes  /home/me/.config/pandra/AGENTS.md  abababababab",
                    "                  repo    yes  /src/app/CLAUDE.md, /src/app/AGENTS.md  efefefefefef",
                    "    skills        no",
                ],
            ),
        ];
        for (case, added, harness, expected) in cases {
            assert_eq!(added_lines(&added, harness), expected, "{case}");
        }
    }

    /// The skill guide's row: `built in` for a run that got it, and `no` for one whose harness
    /// does not take it, with the harness when the record names it.
    #[test]
    fn the_added_group_shows_the_skill_guide() {
        let guide = recorded(AddedSource::SkillGuide, &[], "12");
        let home = recorded(AddedSource::Home, &["/home/me/.claude/CLAUDE.md"], "cd");
        let claude = Some(HarnessKind::ClaudeCode);
        let cases: [(&str, AddedRun, Option<HarnessKind>, &[&str]); 3] = [
            (
                "the skill guide",
                AddedRun {
                    instruction_sources: vec![AddedSource::SkillGuide, AddedSource::Home],
                    instructions: vec![guide, home],
                    skill_sources: vec![AddedSource::Pandra],
                    skills: vec!["decide".to_owned()],
                    ..AddedRun::default()
                },
                claude,
                &[
                    "  Added",
                    "    instructions  skill-guide  yes  built in  121212121212",
                    "                  home         yes  /home/me/.claude/CLAUDE.md  cdcdcdcdcdcd",
                    "    skills        pandra       yes  decide",
                ],
            ),
            (
                "the skill guide left out on codex",
                AddedRun {
                    instruction_sources: vec![AddedSource::SkillGuide, AddedSource::Home],
                    instructions: vec![recorded(
                        AddedSource::Home,
                        &["/home/me/.codex/AGENTS.md"],
                        "34",
                    )],
                    ..AddedRun::default()
                },
                Some(HarnessKind::Codex),
                &[
                    "  Added",
                    "    instructions  skill-guide  no   not supported by codex",
                    "                  home         yes  /home/me/.codex/AGENTS.md  343434343434",
                    "    skills        no",
                ],
            ),
            (
                "the skill guide left out on a harness the record does not name",
                AddedRun {
                    instruction_sources: vec![AddedSource::SkillGuide],
                    ..AddedRun::default()
                },
                None,
                &[
                    "  Added",
                    "    instructions  skill-guide  no",
                    "    skills        no",
                ],
            ),
        ];
        for (case, added, harness, expected) in cases {
            assert_eq!(added_lines(&added, harness), expected, "{case}");
        }
    }

    /// The plan's rows take each form: a source read, one that finds nothing, the files a source
    /// left out, and the user's skills directory kept or not.
    #[test]
    fn the_plan_shows_each_source() {
        let default =
            serde_json::json!({"kind": "default", "key": null, "file": null, "line": null});
        let plan = |skill_sources: serde_json::Value| -> PlannedAdded {
            serde_json::from_value(serde_json::json!({
                "instruction_sources": {"value": ["pandra", "repo"], "origin": default},
                "skill_sources": {"value": skill_sources, "origin": default},
                "instructions": [
                    {"source": "pandra", "paths": ["/c/AGENTS.md"], "sha256": "ab".repeat(32)},
                    {"source": "repo", "paths": ["/r/AGENTS.md"], "sha256": "cd".repeat(32)},
                ],
                "skills": [], "removed": [],
                "files": {
                    "instructions": [
                        {"source": "pandra", "paths": ["/c/AGENTS.md"]},
                        {"source": "repo", "paths": ["/r/AGENTS.md"]},
                    ],
                    "pandra_skills": ["decide"],
                    "home_skills": "/h/.agents/skills",
                },
                "left_out": [
                    {"source": "repo", "path": "/r/big.md", "reason": "too_large"},
                    {"source": "repo", "path": "/r/.claude/rules/web.md", "reason": "paths_rule"},
                ],
                "preload_skills": {"value": [], "origin": default},
            }))
            .expect("a plan")
        };
        let rows = |home_skills: &str| {
            [
                "",
                "Added",
                "  instructions  pandra  yes  /c/AGENTS.md",
                "                home    no   no files found",
                "                repo    yes  /r/AGENTS.md",
                "                        left out  /r/big.md (it is larger than 1 MiB), \
                 /r/.claude/rules/web.md (its front matter has paths)",
                "  skills        pandra  no   decide",
                home_skills,
                "",
            ]
            .join("\n")
        };
        for (case, skill_sources, expected) in [
            (
                "home skills kept",
                serde_json::json!(["home"]),
                rows("                home    yes  /h/.agents/skills"),
            ),
            (
                "home skills not kept",
                serde_json::json!([]),
                rows("                home    no   /h/.agents/skills"),
            ),
        ] {
            let mut text = String::new();
            plan_added(&mut text, &plan(skill_sources), HarnessKind::Codex);
            assert_eq!(text, expected, "{case}");
        }
    }
}
