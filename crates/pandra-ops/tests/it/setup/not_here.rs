//! A guided setup whose secret input names a value that is not on this machine, as a value set only
//! where runs happen is: it is registered, never read again after going back, and the setup ends.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pandra_ops::{Answer, Framing, PromptError, Prompter, Question, SecretAnswer, config_setup};
use pandra_protocol::IssueCode;

use super::{select, text};
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

// A value that is set only where runs happen, as in CI, does not end the setup: a saved secret is
// assigned without being read, and a new variable or file is registered with a warning.
#[tokio::test]
async fn setup_registers_a_secret_whose_value_is_not_here() {
    struct Row {
        name: &'static str,
        config: &'static str,
        /// The token's answers, given the path of a file that does not exist.
        how: fn(&Path) -> Vec<Answer>,
        assigned: &'static str,
        warnings: fn(&Path) -> Vec<(IssueCode, String)>,
    }
    let rows = [
        Row {
            name: "saved secret",
            config: "[secrets.gh-pat]\nenv = \"GH_PAT_NOT_SET\"\n",
            how: |_| vec![select(0), select(0), select(0)],
            assigned: "inputs.token = { secret = \"gh-pat\" }",
            warnings: |_| Vec::new(),
        },
        Row {
            name: "new variable",
            config: "",
            how: |_| {
                vec![
                    select(0),
                    select(4),
                    text("GH_PAT_NOT_SET"),
                    select(0),
                    text(""),
                ]
            },
            assigned: "inputs.token = { secret = \"notifier-slack-token\" }",
            warnings: |_| {
                vec![(
                    IssueCode::SecretMissing,
                    "GH_PAT_NOT_SET is not set here; the secret can be read where it is".to_owned(),
                )]
            },
        },
        Row {
            name: "new file",
            config: "",
            how: |missing| {
                vec![
                    select(0),
                    select(5),
                    text(&missing.display().to_string()),
                    select(0),
                    text(""),
                ]
            },
            assigned: "inputs.token = { secret = \"notifier-slack-token\" }",
            warnings: |missing| {
                vec![(
                    IssueCode::SecretMissing,
                    format!(
                        "{} does not exist here; the secret can be read where it does",
                        missing.display()
                    ),
                )]
            },
        },
    ];
    for row in rows {
        let fixture = Fixture::new("").await;
        fixture.configure(row.config);
        let missing = fixture.temp().path().join("not-yet");
        let mut answers = vec![select(0), text("T0123")];
        answers.extend((row.how)(&missing));
        // Allowed, then the target question's default.
        answers.extend([Answer::Yes, select(0)]);
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

        let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{}: {error:?}", row.name));

        let warnings: Vec<(IssueCode, String)> = document
            .warnings
            .iter()
            .map(|issue| (issue.code, issue.message.clone()))
            .collect();
        assert_eq!(warnings, (row.warnings)(&missing), "{}", row.name);
        let text = fixture.text();
        assert!(text.contains(row.assigned), "{}: {text}", row.name);
    }
}

/// Answers as a [`ScriptedPrompter`] does, and turns `file` into a directory when the first
/// confirmation is asked, so that a read of it after that fails.
#[derive(Debug)]
struct BreaksTheFile {
    script: ScriptedPrompter,
    file: PathBuf,
    broken: AtomicBool,
}

impl BreaksTheFile {
    fn break_at(&self, question: &Question) {
        if matches!(question, Question::Confirm { .. }) && !self.broken.swap(true, Ordering::SeqCst)
        {
            fs::remove_file(&self.file).expect("remove the file");
            fs::create_dir(&self.file).expect("a directory in its place");
        }
    }
}

impl Prompter for BreaksTheFile {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.break_at(question);
        self.script.ask(question)
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        self.break_at(question);
        self.script.ask_framed(question, framing)
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        self.script.ask_secret(message)
    }

    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        self.script.ask_secret_framed(message, framing)
    }
}

// Going back replays the questions without reading a file source again, so a file that cannot be
// read by then does not end the setup.
#[tokio::test]
async fn going_back_in_setup_does_not_read_a_file_again() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let file = fixture.temp().path().join("token");
    fs::write(&file, "dummy-token").expect("the token file");
    let prompter = Arc::new(BreaksTheFile {
        script: ScriptedPrompter::new(
            vec![
                select(0),
                text("T0123"),
                select(0),
                select(5),
                text(&file.display().to_string()),
                select(0),
                text(""),
                Answer::Yes,
                // Back from the target question to `Allow it?`, then on.
                Answer::Back,
                Answer::Yes,
                select(0),
            ],
            Vec::new(),
        ),
        file,
        broken: AtomicBool::new(false),
    });

    let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    assert_eq!(document.warnings, []);
    let text = fixture.text();
    assert!(
        text.contains("inputs.token = { secret = \"notifier-slack-token\" }"),
        "{text}"
    );
}
