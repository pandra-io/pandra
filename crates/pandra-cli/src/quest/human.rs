//! A quest's events for people: each run's lines under its step's label, the quest's own status
//! lines, and, in a quest's lines file, its commands' lines marked with a failed check's last lines
//! under its verdict.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_package::{Escaped, ShellCommand, Untrusted};
use pandra_protocol::{ConversationUpdate, ErrorCode, Event, QuestMember, QuestNotice, Verdict};

use crate::context::{HumanRun, StatusLines, Target, WriteFailure};
use crate::progress::{Outcome, Renderer};
use crate::render::{self, Coloring, plural};

mod lines_file;

use lines_file::CommandTails;

/// A quest's events for people.
#[derive(Debug)]
pub(crate) struct QuestHuman {
    renderer: Option<Arc<Renderer>>,
    status: StatusLines,
    /// The quest's own events: its preflight's progress, its error, and its output.
    own: HumanRun,
    /// The latest run of each step and check, by name.
    runs: Mutex<BTreeMap<String, Arc<HumanRun>>>,
    /// In the lines of a quest's lines file, where its commands' lines are written marked, and
    /// the last of a failed command check's are read back under its verdict.
    tails: Option<Box<CommandTails>>,
}

impl QuestHuman {
    /// The output that draws progress with `renderer`, when progress is shown.
    pub(crate) fn new(
        renderer: Option<Arc<Renderer>>,
        coloring: Coloring,
        status: StatusLines,
    ) -> Self {
        Self {
            own: HumanRun::new(renderer.clone(), coloring, status),
            renderer,
            status,
            runs: Mutex::new(BTreeMap::new()),
            tails: None,
        }
    }

    /// The plain lines for people, without progress or color, of a quest's lines file `lines`,
    /// which `reader` reads.
    pub(super) fn plain(lines: File, reader: Option<File>) -> Self {
        let lines = Arc::new(Mutex::new(lines));
        Self {
            own: HumanRun::plain(Target::File(Arc::clone(&lines))),
            renderer: None,
            status: StatusLines::Shown,
            runs: Mutex::new(BTreeMap::new()),
            tails: Some(Box::new(CommandTails::new(lines, reader))),
        }
    }

    pub(super) fn emit(&self, event: Event, failure: &WriteFailure) {
        match event {
            Event::Step { step, event } => {
                // A step's answer is the next step's input; only the quest's output is printed.
                if matches!(*event, Event::Answer(_)) {
                    return;
                }
                let run = self.runs().get(&step).cloned();
                match run {
                    Some(ref run)
                        if let Some(tails) = &self.tails
                            && let Some(label) = run.label()
                            && let Event::Activity(ConversationUpdate::Output { text }) =
                                &*event =>
                    {
                        // As any run's line, one the file did not take does not fail the quest.
                        let _ = tails.output(&step, label, text);
                    }
                    Some(run) => run.emit(*event, failure),
                    None => self.own.emit(*event, failure),
                }
            }
            Event::Quest(notice) => self.notice(notice, failure),
            Event::Error(error) if error.code == ErrorCode::QuestChecksFailed => {
                let refused = refused_text(error.details.as_ref());
                self.own.emit(Event::Error(error), failure);
                failure.note(self.own.target().text(&refused));
            }
            event => self.own.emit(event, failure),
        }
    }

    /// Shows what the quest itself reports, as status lines.
    fn notice(&self, notice: QuestNotice, failure: &WriteFailure) {
        let text = match notice {
            QuestNotice::Started {
                quest,
                steps,
                checks,
                guild,
                profile,
            } => format!(
                "{quest}: {}, {} ({}{})\n",
                plural(steps, "step"),
                plural(checks, "check"),
                Escaped(render::user_path(&guild).display()),
                profile.suffix()
            ),
            // The preflight passed: its last phase settles first, so the list follows it whole.
            QuestNotice::Members(members) => {
                self.own.settle(Outcome::Done);
                if members.is_empty() {
                    return;
                }
                members_text(&members)
            }
            // The run's line names the member when its session starts.
            QuestNotice::RunStarted {
                step,
                check_of,
                member: Some(member),
                ..
            } => {
                let run = self
                    .own
                    .for_member(label(check_of.as_deref(), &step), member);
                self.runs().insert(step, Arc::new(run));
                return;
            }
            // A command's line names its first command, as mise's task header does.
            QuestNotice::RunStarted {
                step,
                check_of,
                run: Some(script),
                ..
            } => {
                if check_of.is_some()
                    && let Some(tails) = &self.tails
                {
                    tails.start(step.clone());
                }
                let label = label(check_of.as_deref(), &step);
                let run = self.own.for_command(label.clone());
                self.runs().insert(step, Arc::new(run));
                let Some(first) = first_command(&script) else {
                    return;
                };
                format!("[{label}] $ {}\n", ShellCommand(&first))
            }
            QuestNotice::Verdict {
                step,
                check,
                verdict,
                exit_status,
            } => {
                let mut text = verdict_text(&label(Some(&step), &check), &verdict, exit_status);
                if let Some(tails) = &self.tails {
                    let failed = exit_status.is_some() && !verdict.approved;
                    tails.tail(&check, failed.then_some(&mut text));
                }
                text
            }
            // Only the send-back of a turn from before a resume counts against nothing.
            QuestNotice::SentBack { step, count: 0, .. } => {
                format!("[{step}] sent back (from before the resume, not counted)\n")
            }
            QuestNotice::SentBack { step, count, max } => {
                format!("[{step}] sent back ({count} of {max})\n")
            }
            QuestNotice::Resumed { attempt, step } => {
                format!(
                    "[{}] attempt {attempt} continues here\n",
                    label(None, &step)
                )
            }
            // A step that fails the quest is reported as the quest's error.
            QuestNotice::Next { to, .. } if to == "fail" => return,
            QuestNotice::Next { step, to } if to == "end" => format!("[{step}] end\n"),
            QuestNotice::Next { step, to } => format!("[{step}] next {to}\n"),
            QuestNotice::AskedUser { step } => format!("[{step}] asks the user\n"),
            _ => return,
        };
        if self.status != StatusLines::Shown {
            return;
        }
        match &self.renderer {
            // Above the progress line, which goes on below it.
            Some(renderer) => {
                renderer.event(&Event::Notice(text.lines().map(str::to_owned).collect()));
            }
            None => failure.note(self.own.target().text(&text)),
        }
    }

    fn runs(&self) -> MutexGuard<'_, BTreeMap<String, Arc<HumanRun>>> {
        self.runs
            .lock()
            .expect("nothing panics while it holds the runs")
    }
}

/// The label of a step's lines, or of a check's: `implement` or `implement / code`.
pub(crate) fn label(check_of: Option<&str>, name: &str) -> String {
    match check_of {
        Some(step) => format!("{step} / {name}"),
        None => name.to_owned(),
    }
}

/// The members a quest uses, one per line in aligned columns,
/// `  <member>  <harness>  <model>  <reference>`, with `(harness)` for a model the harness
/// chooses, as `config target list` shows it, and a `path` member's directory shown as the guild
/// file is, then an empty line.
fn members_text(members: &[QuestMember]) -> String {
    let rows: Vec<[String; 4]> = members
        .iter()
        .map(|member| {
            [
                member.name.clone(),
                member.harness.as_str().to_owned(),
                member.model.as_ref().map_or_else(
                    || "(harness)".to_owned(),
                    |model| Untrusted(model).to_string(),
                ),
                Untrusted(render::user_path(Path::new(&member.reference)).display()).to_string(),
            ]
        })
        .collect();
    let mut text = String::new();
    for line in render::table(&rows).lines() {
        writeln!(text, "  {line}").expect("a string takes text");
    }
    text.push('\n');
    text
}

/// The command a script starts with, by mise's rule with comments skipped too: the first line
/// that is not blank, a comment or a shebang, or a `set` line, joined with the lines after it while
/// it ends with a backslash; `None` when no such line is left.
fn first_command(script: &str) -> Option<String> {
    let mut lines = script.lines();
    let first = lines.find(|line| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with('#') && line != "set" && !line.starts_with("set ")
    })?;
    let mut command = first.to_owned();
    while let Some(base) = command.trim_end().strip_suffix('\\') {
        // A backslash on the last line is the line's own.
        let Some(next) = lines.next() else {
            break;
        };
        let (base, next) = (base.trim_end(), next.trim());
        command = if base.is_empty() || next.is_empty() {
            format!("{base}{next}")
        } else {
            format!("{base} {next}")
        };
    }
    Some(command)
}

/// What each check that did not approve last asked for, from the `details` of
/// `quest_checks_failed`: the error says only which checks refused.
pub(crate) fn refused_text(details: Option<&serde_json::Value>) -> String {
    let checks = details
        .and_then(|details| details.get("checks"))
        .and_then(serde_json::Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut text = String::new();
    for check in checks {
        let name = check["name"].as_str().unwrap_or_default();
        let Ok(verdict) = serde_json::from_value::<Verdict>(check["output"].clone()) else {
            continue;
        };
        writeln!(text, "  {} asked for:", Untrusted(name)).expect("a string takes text");
        for finding in &verdict.findings {
            // Its first line: a command's report goes on with its script and output, which the
            // command's lines showed.
            writeln!(
                text,
                "    P{} {}",
                finding.priority,
                Untrusted(finding.message.lines().next().unwrap_or_default())
            )
            .expect("a string takes text");
        }
    }
    text
}

/// A check's verdict under its label, with each finding under it; a command check's, which has
/// its `exit_status`, with that status instead, since its lines were printed as the script wrote
/// them.
fn verdict_text(label: &str, verdict: &Verdict, exit_status: Option<i32>) -> String {
    if let Some(status) = exit_status
        && !verdict.approved
    {
        return format!("[{label}] changes requested (exit status {status})\n");
    }
    let said = if verdict.approved {
        "approved"
    } else {
        "changes requested"
    };
    let mut text = format!("[{label}] {said}\n");
    for finding in &verdict.findings {
        writeln!(
            text,
            "  P{} {}",
            finding.priority,
            Untrusted(&finding.message)
        )
        .expect("a string takes text");
    }
    text
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::time::SystemTime;

    use pandra_fs::Clock;
    use pandra_protocol::{HarnessKind, Phase};

    use super::*;
    use crate::progress::Style;

    #[derive(Debug)]
    struct Now;

    impl Clock for Now {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }
    }

    /// The bytes written to the terminal, shared with the test.
    #[derive(Clone, Default)]
    struct Screen(Arc<Mutex<Vec<u8>>>);

    impl Write for Screen {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("screen lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_preflight_s_last_phase_settles_before_the_members() {
        let screen = Screen::default();
        let renderer = Renderer::new(
            Box::new(screen.clone()),
            Style::Plain,
            || None,
            Arc::new(Now),
        );
        let human = QuestHuman::new(Some(Arc::new(renderer)), Coloring::Off, StatusLines::Shown);
        let failure = WriteFailure::default();

        human.emit(
            Event::Progress {
                phase: Phase::Building,
                subject: Some("checker 0.1.0".to_owned()),
            },
            &failure,
        );
        human.emit(
            Event::Quest(QuestNotice::Members(vec![QuestMember {
                name: "checker".to_owned(),
                harness: HarnessKind::ClaudeCode,
                model: None,
                reference: "agents/checker".to_owned(),
            }])),
            &failure,
        );

        let screen = String::from_utf8(screen.0.lock().expect("screen lock").clone())
            .expect("the renderer writes UTF-8");
        assert_eq!(
            screen,
            "Building checker 0.1.0...\nBuilt checker 0.1.0 (0.0s)\n  checker  claude-code  (harness)  agents/checker\n\n"
        );
    }

    #[test]
    fn the_member_list_shows_each_member_s_model_beside_its_harness() {
        let member = |name: &str, harness, model: Option<&str>| QuestMember {
            name: name.to_owned(),
            harness,
            model: model.map(str::to_owned),
            reference: format!("agents/{name}"),
        };
        let members = [
            member("implementer", HarnessKind::ClaudeCode, None),
            member("reviewer", HarnessKind::Codex, Some("gpt-5.5")),
        ];

        assert_eq!(
            members_text(&members),
            "  implementer  claude-code  (harness)  agents/implementer\n  reviewer     codex        gpt-5.5    agents/reviewer\n\n"
        );
    }

    #[test]
    fn a_continuation_beside_an_empty_line_joins_without_a_space() {
        let rows = [
            (
                "a blank line after the backslash",
                "#!/bin/bash\necho one \\\n\necho two\n",
                "[s] $ echo one\n",
            ),
            (
                "a line of only a backslash",
                "#!/bin/bash\n\\\n  echo two\n",
                "[s] $ echo two\n",
            ),
        ];
        for (name, script, expected) in rows {
            let temp = pandra_test_support::TempDir::new();
            let path = temp.path().join("lines.log");
            let file = File::create(&path).expect("the lines file");
            let human = QuestHuman::plain(file, None);

            human.emit(
                Event::Quest(QuestNotice::RunStarted {
                    step: "s".to_owned(),
                    check_of: None,
                    member: None,
                    run: Some(script.to_owned()),
                    turn: 1,
                }),
                &WriteFailure::default(),
            );

            assert_eq!(
                std::fs::read_to_string(&path).expect("the lines"),
                expected,
                "{name}"
            );
        }
    }
}
