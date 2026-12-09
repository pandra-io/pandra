//! The prompter of the console's operations: each question goes to the console's thread, which
//! shows it in a box over the screen, and the operation's thread waits for the answer.
//!
//! The console's thread never runs an operation itself, so a question never waits on the thread
//! that would answer it.

#[cfg(test)]
mod tests;

use std::sync::mpsc::{self, Receiver, Sender};

use pandra_fs::CancelToken;
use pandra_ops::{Answer, Framing, PromptError, Prompter, Question, SecretAnswer};

use crate::widgets::question::{Asked, Reply};

/// What the prompter sends the console's thread.
#[derive(Debug)]
pub(crate) enum Prompt {
    /// A question, what it is about when the operation framed it, where its answer goes, and the
    /// token of the job that asks it, which drops the question once cancelled.
    Ask {
        asked: Asked,
        framing: Option<Box<Framing>>,
        reply: Sender<Reply>,
        cancel: Option<CancelToken>,
    },
    /// The questions that follow, until [`Prompt::End`], are a sequence that Escape goes back
    /// through.
    Begin,
    /// The sequence ended.
    End,
    /// The last answer of the sequence was taken back, so its step leaves the trail.
    TakeBack,
}

/// Asks an operation's questions on the console's screen.
#[derive(Debug, Clone)]
pub(crate) struct ConsolePrompter {
    prompts: Sender<Prompt>,
    /// The token of the job that asks through it, whose cancel cancels its questions.
    cancel: Option<CancelToken>,
}

impl ConsolePrompter {
    /// A prompter, and where its questions arrive.
    pub(crate) fn new() -> (Self, Receiver<Prompt>) {
        let (prompts, receiver) = mpsc::channel();
        (
            Self {
                prompts,
                cancel: None,
            },
            receiver,
        )
    }

    /// The prompter of the job that `cancel` stops, whose questions the console drops once it is
    /// cancelled.
    pub(crate) fn for_job(&self, cancel: CancelToken) -> Self {
        Self {
            prompts: self.prompts.clone(),
            cancel: Some(cancel),
        }
    }

    /// Sends `asked`, framed by `framing`, and waits for the answer; `None` when the console
    /// closed or the job was cancelled meanwhile, which cancels the question.
    fn wait(&self, asked: Asked, framing: Option<&Framing>) -> Option<Reply> {
        let (reply, answer) = mpsc::channel();
        let framing = framing.cloned().map(Box::new);
        self.prompts
            .send(Prompt::Ask {
                asked,
                framing,
                reply,
                cancel: self.cancel.clone(),
            })
            .ok()?;
        answer.recv().ok()
    }

    fn question(&self, question: &Question, framing: Option<&Framing>) -> Answer {
        match self.wait(Asked::Question(question.clone()), framing) {
            Some(Reply::Answer(answer)) => answer,
            Some(Reply::Secret(_)) | None => Answer::Cancelled,
        }
    }

    fn secret(&self, message: &str, framing: Option<&Framing>) -> SecretAnswer {
        match self.wait(Asked::Secret(message.to_owned()), framing) {
            Some(Reply::Secret(answer)) => answer,
            Some(Reply::Answer(_)) | None => SecretAnswer::Cancelled,
        }
    }
}

impl Prompter for ConsolePrompter {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        Ok(self.question(question, None))
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        Ok(self.question(question, Some(framing)))
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        Ok(self.secret(message, None))
    }

    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        Ok(self.secret(message, Some(framing)))
    }

    fn begin_sequence(&self) {
        // A console that closed takes no question either.
        let _ = self.prompts.send(Prompt::Begin);
    }

    fn end_sequence(&self) {
        let _ = self.prompts.send(Prompt::End);
    }

    fn take_back(&self) {
        let _ = self.prompts.send(Prompt::TakeBack);
    }
}
