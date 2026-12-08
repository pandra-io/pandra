//! Questions the user can go back through one at a time (cli.md, Questions on a terminal).
//!
//! A flow of questions runs as it is written, asking one question after another, and depends on
//! the answers it gets and the values it reads. Going back runs the flow again from its start,
//! answering its questions from the answers recorded before the one the user went back from, so
//! that the flow takes the same path to the question before it and asks that one again. A value
//! read in the sequence is kept, so that running the flow again reads nothing twice.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_secrets::{SecretValue, ValueSource};

use super::{Answer, Framing, PromptError, Prompter, Question, SecretAnswer};
use crate::{Context, OpError};

/// Runs `ask`, a flow of questions, as one sequence: Escape at a question after the first goes
/// back to the question before it, and at the first cancels.
///
/// `ask` gets a context whose prompter answers from the answers recorded so far and asks the rest.
/// When the user goes back, its question gives [`Answer::Cancelled`], which the flow turns into
/// its error at once; the error is dropped, the last recorded answer taken away, and `ask` runs
/// again, its first question asked live starting from that answer.
///
/// # Errors
///
/// The error `ask` returns when the user did not go back.
pub(crate) async fn in_sequence<T, F, Fut>(cx: &Context, ask: F) -> Result<T, OpError>
where
    F: Fn(Context) -> Fut,
    Fut: Future<Output = Result<T, OpError>>,
{
    let prompter = cx.shared_prompter();
    prompter.begin_sequence();
    let _end = EndSequence(Arc::clone(&prompter));
    let record = Arc::new(Mutex::new(Record::default()));
    loop {
        lock(&record).start_pass();
        let replay = Replay {
            prompter: Arc::clone(&prompter),
            record: Arc::clone(&record),
        };
        let result = ask(cx.clone().with_prompter(Arc::new(replay))).await;
        let mut record = lock(&record);
        if !record.went_back {
            return result;
        }
        record.go_back();
    }
}

/// Ends the sequence on every path out of [`in_sequence`].
struct EndSequence(Arc<dyn Prompter>);

impl Drop for EndSequence {
    fn drop(&mut self) {
        self.0.end_sequence();
    }
}

fn lock(record: &Mutex<Record>) -> MutexGuard<'_, Record> {
    record
        .lock()
        .expect("the record of answers is not poisoned")
}

/// An answer a sequence recorded. A hidden value is a [`SecretValue`], whose `Debug` shows none
/// of it.
#[derive(Debug)]
enum Recorded {
    Answer(Answer),
    Hidden(SecretValue),
}

impl Recorded {
    fn copy(&self) -> Self {
        match self {
            Self::Answer(answer) => Self::Answer(answer.clone()),
            Self::Hidden(value) => Self::Hidden(value.duplicate()),
        }
    }
}

/// The answers of a sequence, and where the current pass stands in them.
#[derive(Debug, Default)]
struct Record {
    /// The answers given, in the order the flow asked.
    answers: Vec<Recorded>,
    /// How many answers this pass has replayed.
    replayed: usize,
    /// The answer the first question asked live in this pass starts from.
    start: Option<Recorded>,
    /// Whether the user went back in this pass.
    went_back: bool,
}

impl Record {
    fn start_pass(&mut self) {
        self.replayed = 0;
        self.went_back = false;
    }

    /// Takes away the last answer, which the next pass's first live question starts from.
    fn go_back(&mut self) {
        self.start = self.answers.pop();
    }

    /// The next recorded answer of this pass, when it is one `matches` takes; an answer of
    /// another kind means the flow took another path, so it and the answers after it go.
    fn replay(&mut self, matches: fn(&Recorded) -> bool) -> Option<Recorded> {
        let answer = self.answers.get(self.replayed)?;
        if !matches(answer) {
            self.answers.truncate(self.replayed);
            return None;
        }
        self.replayed += 1;
        Some(answer.copy())
    }

    /// Records `answer`, given live.
    fn record(&mut self, answer: Recorded) {
        self.answers.truncate(self.replayed);
        self.answers.push(answer);
        self.replayed += 1;
    }

    /// Takes back the last answer this pass gave, which the next question asked live starts
    /// from; returns whether there was one.
    fn take_back(&mut self) -> bool {
        if self.replayed == 0 {
            return false;
        }
        self.answers.truncate(self.replayed);
        self.replayed -= 1;
        self.start = self.answers.pop();
        true
    }

    /// Whether going back from the question now asked has an answer to go back to; the pass is
    /// marked as gone back when it has.
    fn back(&mut self) -> bool {
        self.went_back = self.replayed > 0;
        self.went_back
    }
}

/// The prompter of one pass: the recorded answers first, then the user.
#[derive(Debug)]
struct Replay {
    prompter: Arc<dyn Prompter>,
    record: Arc<Mutex<Record>>,
}

impl Replay {
    /// The recorded answer to `question`, else the answer `live` gets, starting from the answer
    /// gone back from.
    fn replayed(
        &self,
        question: &Question,
        live: impl FnOnce(&Question) -> Result<Answer, PromptError>,
    ) -> Result<Answer, PromptError> {
        let start = {
            let mut record = lock(&self.record);
            if record.went_back {
                return Ok(Answer::Cancelled);
            }
            if let Some(Recorded::Answer(answer)) =
                record.replay(|answer| matches!(answer, Recorded::Answer(_)))
            {
                return Ok(answer);
            }
            record.start.take()
        };
        let answer = match start {
            Some(Recorded::Answer(answer)) => live(&starting_from(question, answer)),
            _ => live(question),
        }?;
        let mut record = lock(&self.record);
        match answer {
            Answer::Back => {
                record.back();
                Ok(Answer::Cancelled)
            }
            Answer::Cancelled => Ok(Answer::Cancelled),
            answer => {
                record.record(Recorded::Answer(answer.clone()));
                Ok(answer)
            }
        }
    }

    /// The recorded hidden value, else the one `live` gets.
    fn hidden(
        &self,
        live: impl FnOnce() -> Result<SecretAnswer, PromptError>,
    ) -> Result<SecretAnswer, PromptError> {
        {
            let mut record = lock(&self.record);
            if record.went_back {
                return Ok(SecretAnswer::Cancelled);
            }
            if let Some(Recorded::Hidden(value)) =
                record.replay(|answer| matches!(answer, Recorded::Hidden(_)))
            {
                return Ok(SecretAnswer::Value(value));
            }
            // A hidden value starts empty.
            record.start = None;
        }
        let answer = live()?;
        let mut record = lock(&self.record);
        match answer {
            SecretAnswer::Back => {
                record.back();
                Ok(SecretAnswer::Cancelled)
            }
            SecretAnswer::Cancelled => Ok(SecretAnswer::Cancelled),
            SecretAnswer::Value(value) => {
                record.record(Recorded::Hidden(value.duplicate()));
                Ok(SecretAnswer::Value(value))
            }
        }
    }
}

impl Prompter for Replay {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.replayed(question, |question| self.prompter.ask(question))
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        self.replayed(question, |question| {
            self.prompter.ask_framed(question, framing)
        })
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        self.hidden(|| self.prompter.ask_secret(message))
    }

    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        self.hidden(|| self.prompter.ask_secret_framed(message, framing))
    }

    fn take_back(&self) {
        // The frontend drops the answer's row too, so that going back erases the right one.
        if lock(&self.record).take_back() {
            self.prompter.take_back();
        }
    }
}

/// `question` starting from `answer`, its earlier answer: a list on the rows chosen, a line
/// holding the text typed. A yes or no question starts as asked.
fn starting_from(question: &Question, answer: Answer) -> Question {
    let mut question = question.clone();
    match (&mut question, answer) {
        (Question::Select { checked, .. }, Answer::Selected(chosen)) => *checked = chosen,
        (Question::Text { initial, .. }, Answer::Text(text)) => *initial = text,
        _ => {}
    }
    question
}

/// What each read of a sequence gave, by source, so that going back reads none of them again: a
/// value, or `None` for a variable or a file that a setup registers without one. A copy of each
/// value lives as long as the memo.
#[derive(Debug, Default)]
pub(crate) struct ReadMemo(Mutex<Vec<(ValueSource, Option<SecretValue>)>>);

impl ReadMemo {
    /// What `source` gave earlier, else what `read` gives, kept for the next call.
    ///
    /// # Errors
    ///
    /// The error of `read`, which keeps nothing.
    pub(crate) async fn get_or_read(
        &self,
        source: &ValueSource,
        read: impl Future<Output = Result<Option<SecretValue>, OpError>>,
    ) -> Result<Option<SecretValue>, OpError> {
        let kept = self
            .0
            .lock()
            .expect("the read values are not poisoned")
            .iter()
            .find(|(read, _)| read == source)
            .map(|(_, value)| value.as_ref().map(SecretValue::duplicate));
        if let Some(value) = kept {
            return Ok(value);
        }
        let value = read.await?;
        self.0
            .lock()
            .expect("the read values are not poisoned")
            .push((source.clone(), value.as_ref().map(SecretValue::duplicate)));
        Ok(value)
    }
}

#[cfg(test)]
mod tests;
