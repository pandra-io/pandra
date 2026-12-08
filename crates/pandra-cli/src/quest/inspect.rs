//! `pandra quest inspect`: one quest's record, state, and step, a label and a value per line, as
//! `session inspect` shows a session; with `--json`, its document.

use std::io;
use std::process::ExitCode;

use pandra_ops::QuestInspectRequest;
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::QuestInspectDocument;
use tokio::runtime::Runtime;

use super::{history_needs_json, status_text};
use crate::args::Cli;
use crate::execute::execute;
use crate::output;
use crate::render::{Shown, Style, json_or_warnings, lines};
use crate::session::labelled;

/// `pandra quest inspect`: shows the quest `request` names, refusing `--history` without
/// `--json`.
pub(super) fn quest_inspect(
    cli: &Cli,
    runtime: &Runtime,
    request: QuestInspectRequest,
) -> io::Result<ExitCode> {
    if request.history && !cli.json {
        return history_needs_json(cli);
    }
    execute(
        cli,
        |cx| runtime.block_on(pandra_ops::quest_inspect(cx, request)),
        render_quest_inspect,
    )
}

/// Prints the quest's rows, or its document with `--json`.
fn render_quest_inspect(style: Style, document: &QuestInspectDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&inspect_text(document))
}

/// The quest's facts, a label and a value per line.
fn inspect_text(document: &QuestInspectDocument) -> String {
    let quest = &document.quest;
    let profile = quest.profile.as_ref().map_or_else(
        || "none".to_owned(),
        |profile| Untrusted(profile).to_string(),
    );
    let step = quest
        .step
        .as_ref()
        .map_or_else(|| "-".to_owned(), |step| Untrusted(step).to_string());
    let rows = [
        ("Quest", quest.quest_id.to_string()),
        ("Name", Untrusted(&quest.name).to_string()),
        ("Guild", Escaped(&quest.guild).to_string()),
        ("Profile", profile),
        ("Started", quest.started_at.to_string()),
        ("Workspace", Escaped(&document.workspace).to_string()),
        ("Status", status_text(quest).to_owned()),
        ("Step", step),
    ];
    lines(rows.map(|(label, value)| labelled(label, &value)))
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{QuestListEntry, QuestOutcome, SCHEMA_VERSION};

    use super::*;

    fn document(profile: Option<&str>, step: Option<&str>) -> QuestInspectDocument {
        QuestInspectDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            quest: QuestListEntry {
                quest_id: "7d3e01a2b3c4d5e6f708192a3b4c5d6e".parse().expect("an ID"),
                name: "change".to_owned(),
                guild: "/home/me/app/pandra-guild.toml".to_owned(),
                profile: profile.map(str::to_owned),
                step: step.map(str::to_owned),
                running: false,
                outcome: Some(QuestOutcome::Failed),
                exit_code: Some(1),
                started_at: "2026-11-28T06:12:03Z".parse().expect("a time"),
            },
            workspace: "/home/me/app".to_owned(),
            usage: None,
            answer: None,
            error: None,
            history: None,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn each_row_takes_its_fallback() {
        let rows = [
            (
                document(Some("deep"), None),
                "Quest        7d3e01a2b3c4d5e6f708192a3b4c5d6e\n\
                 Name         change\n\
                 Guild        /home/me/app/pandra-guild.toml\n\
                 Profile      deep\n\
                 Started      2026-11-28T06:12:03Z\n\
                 Workspace    /home/me/app\n\
                 Status       failed\n\
                 Step         -\n",
            ),
            (
                document(None, Some("implement")),
                "Quest        7d3e01a2b3c4d5e6f708192a3b4c5d6e\n\
                 Name         change\n\
                 Guild        /home/me/app/pandra-guild.toml\n\
                 Profile      none\n\
                 Started      2026-11-28T06:12:03Z\n\
                 Workspace    /home/me/app\n\
                 Status       failed\n\
                 Step         implement\n",
            ),
        ];
        for (document, text) in rows {
            assert_eq!(inspect_text(&document), text);
        }
    }
}
