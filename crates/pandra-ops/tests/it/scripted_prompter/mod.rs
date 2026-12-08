//! A prompter that answers from a script, for tests of operations that ask questions. It lives
//! beside the tests rather than in `pandra-test-support` so that the lower crates' tests, which
//! use that crate, do not link `pandra-ops`.

use std::collections::VecDeque;
use std::sync::Mutex;

use pandra_ops::{Answer, Framing, PromptError, Prompter, Question, SecretAnswer};
use pandra_secrets::SecretValue;

/// Answers questions and hidden-value requests in order from two queues, and keeps what it was
/// asked. A question with no answer left panics, naming the question, so a test that asks more
/// than it scripted fails where it asked.
#[derive(Debug, Default)]
pub(crate) struct ScriptedPrompter {
    answers: Mutex<VecDeque<Answer>>,
    hidden: Mutex<VecDeque<SecretAnswer>>,
    asked: Mutex<Vec<Question>>,
    secret_messages: Mutex<Vec<String>>,
    framings: Mutex<Vec<Option<Framing>>>,
}

impl ScriptedPrompter {
    /// A prompter answering [`Prompter::ask`] with `answers` and [`Prompter::ask_secret`] with
    /// `secrets`, each in order.
    #[must_use]
    pub(crate) fn new(answers: Vec<Answer>, secrets: Vec<SecretValue>) -> Self {
        Self::with_hidden(
            answers,
            secrets.into_iter().map(SecretAnswer::Value).collect(),
        )
    }

    /// A prompter answering [`Prompter::ask`] with `answers` and [`Prompter::ask_secret`] with
    /// `hidden`, each in order, so that a test can go back from a hidden value.
    #[must_use]
    pub(crate) fn with_hidden(answers: Vec<Answer>, hidden: Vec<SecretAnswer>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            hidden: Mutex::new(hidden.into()),
            ..Self::default()
        }
    }

    /// Every question asked, in order.
    ///
    /// # Panics
    ///
    /// When a test thread panicked while holding the record.
    #[must_use]
    pub(crate) fn asked(&self) -> Vec<Question> {
        self.asked.lock().expect("the record of questions").clone()
    }

    /// The framing of every question and hidden value asked, in order, `None` for one asked
    /// without a framing.
    ///
    /// # Panics
    ///
    /// When a test thread panicked while holding the record.
    #[must_use]
    pub(crate) fn framings(&self) -> Vec<Option<Framing>> {
        self.framings
            .lock()
            .expect("the record of framings")
            .clone()
    }

    fn frame(&self, framing: Option<&Framing>) {
        self.framings
            .lock()
            .expect("the record of framings")
            .push(framing.cloned());
    }

    fn answer(&self, question: &Question) -> Answer {
        self.asked
            .lock()
            .expect("the record of questions")
            .push(question.clone());
        let answer = self.answers.lock().expect("the answers").pop_front();
        answer.unwrap_or_else(|| panic!("no answer scripted for {question:?}"))
    }

    fn hidden(&self, message: &str) -> SecretAnswer {
        self.secret_messages
            .lock()
            .expect("the record of hidden values")
            .push(message.to_owned());
        let answer = self.hidden.lock().expect("the hidden values").pop_front();
        answer.unwrap_or_else(|| panic!("no hidden value scripted for {message:?}"))
    }

    /// The message of every hidden value asked for, in order.
    ///
    /// # Panics
    ///
    /// When a test thread panicked while holding the record.
    #[must_use]
    pub(crate) fn secret_messages(&self) -> Vec<String> {
        self.secret_messages
            .lock()
            .expect("the record of hidden values")
            .clone()
    }
}

impl Prompter for ScriptedPrompter {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.frame(None);
        Ok(self.answer(question))
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        self.frame(Some(framing));
        Ok(self.answer(question))
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        self.frame(None);
        Ok(self.hidden(message))
    }

    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        self.frame(Some(framing));
        Ok(self.hidden(message))
    }
}
