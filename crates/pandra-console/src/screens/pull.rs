//! `p` on the Agents section: asks for a reference and pulls it as `pandra pull` does, its
//! progress in the bottom line, then opens the approval screen when the package needs approval,
//! and the agent's screen otherwise.

use pandra_ops::{
    Answer, OpError, PullRequest, Question, TextCheck, approval_question, pandra_words, pull,
};
use pandra_protocol::Issue;
use ratatui::Frame;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::item::Open;
use crate::jobs::{Job, JobOutput};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::approval::{ApprovalScreen, Asked as ApprovalAsked};
use crate::screens::common::take_output;
use crate::style::Styles;
use crate::text::{ErrorView, Naming, cell, error_view};
use crate::widgets::question::{Asked, Escape, QuestionBox, QuestionView, Reply};

/// The result of a pull, with the approval question of what it stored.
/// The approval question of what a pull stored, with the pull's warnings.
struct Pulled(Result<(ApprovalAsked, Vec<Issue>), OpError>);

impl crate::jobs::Failure for Pulled {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// The reference field, with `typed` already in it.
fn field(typed: &str) -> QuestionView {
    QuestionView::new(
        Asked::Question(Question::Text {
            message: "Pull an agent\nReference".to_owned(),
            default: None,
            initial: typed.to_owned(),
            check: TextCheck::NotBlank,
        }),
        Escape::Cancels,
    )
}

/// The screen of `p`.
pub(crate) struct PullScreen {
    questions: QuestionBox,
    /// The reference being pulled.
    pulling: Option<String>,
    /// The pull's error, which the error pop-up shows over the field; taken once.
    failed: Option<ErrorView>,
    /// The pull's warnings, which the bottom line shows once it hands over.
    warnings: Option<String>,
    next: Option<Box<dyn Screen>>,
    /// The agent pulled, which needs no approval, to open once the pull ends.
    pulled: Option<String>,
}

impl PullScreen {
    pub(crate) fn new() -> Self {
        let mut questions = QuestionBox::default();
        questions.ask(field(""));
        Self {
            questions,
            pulling: None,
            failed: None,
            warnings: None,
            next: None,
            pulled: None,
        }
    }
}

impl Screen for PullScreen {
    fn title(&self) -> Naming {
        "Pull".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.questions
            .current()
            .map_or_else(Vec::new, QuestionView::keys)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        match &self.pulling {
            Some(reference) => frame.render_widget(
                Span::styled(format!("Pulling {}...", cell(reference)), styles.secondary),
                area,
            ),
            None => self.questions.draw(frame, area, styles),
        }
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        match &self.pulling {
            Some(_) => 1,
            None => self.questions.height(width, styles),
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.pulling.is_some() {
            return Action::None;
        }
        match self.questions.handle(key) {
            None => Action::None,
            Some(Reply::Answer(Answer::Text(reference))) => {
                let title = format!("Pull {}", cell(&reference));
                self.pulling = Some(reference.clone());
                Action::Run(
                    Job::new(move |cx| async move {
                        let pulled = async {
                            let document = pull(
                                &cx,
                                PullRequest {
                                    reference: reference.clone(),
                                },
                            )
                            .await?;
                            let question = approval_question(&cx, reference).await?;
                            let asked = ApprovalAsked {
                                question,
                                words: pandra_words(&cx),
                            };
                            Ok((asked, document.warnings))
                        };
                        Ok(Pulled(pulled.await))
                    })
                    .failing::<Pulled>()
                    .titled(title),
                )
            }
            Some(_) => Action::Pop,
        }
    }

    fn paste(&mut self, text: &str) {
        self.questions.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let reference = self.pulling.take().unwrap_or_default();
        let pulled = match take_output::<Pulled>(output) {
            Ok(pulled) => pulled.0,
            Err(Err(error)) => Err(error),
            Err(Ok(_)) => return,
        };
        if let Ok((_, warnings)) = &pulled
            && !warnings.is_empty()
        {
            // Escaped by the operation; the bottom line shows them over the next screen.
            let messages: Vec<&str> = warnings
                .iter()
                .map(|issue| issue.message.as_str())
                .collect();
            self.warnings = Some(messages.join("\n"));
        }
        match pulled.map(|(asked, _)| asked) {
            Ok(asked) if asked.question.needed => {
                self.next = Some(Box::new(ApprovalScreen::asked(asked)));
            }
            Ok(_) => self.pulled = Some(reference),
            Err(error) => {
                // The error pop-up shows the failure; the field comes back under it with the
                // reference, to correct it or try again.
                self.failed = Some(error_view(&error));
                self.questions = QuestionBox::default();
                self.questions.ask(field(&reference));
            }
        }
    }

    fn reload(&self) -> Option<Job> {
        None
    }

    fn said(&mut self) -> Option<ErrorView> {
        self.failed.take()
    }

    fn asking(&self) -> bool {
        self.pulling.is_none()
    }

    fn not_started(&mut self) {
        // The field comes back with the reference, to try again once the other change ends.
        if let Some(reference) = self.pulling.take() {
            self.questions = QuestionBox::default();
            self.questions.ask(field(&reference));
        }
    }

    fn typing(&self) -> bool {
        self.pulling.is_none()
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.warnings.as_deref().map(ErrorView::notices)
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }

    fn opens(&mut self) -> Option<Open> {
        self.pulled.take().map(|reference| Open::Agent {
            reference,
            focus: None,
        })
    }
}
