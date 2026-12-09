use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pandra_protocol::ErrorCode;
use pandra_secrets::{SecretValue, ValueSource};
use pandra_test_support::{TempDir, hermetic_env};

use super::*;
use crate::config::secret_question::{Asking, select_or, text_or};
use crate::prompt::{
    Answer, ConfirmDefault, Framing, ItemFraming, ItemKind, PartFraming, PromptError, Prompter,
    Question, SecretAnswer, TextCheck,
};
use crate::testing::ContextBuilder;

/// A scripted answer, to a question or to a hidden value.
#[derive(Debug)]
enum Scripted {
    Ask(Answer),
    Hidden(SecretAnswer),
}

/// What was asked live: a question, or a hidden value by its message.
#[derive(Debug, Clone, PartialEq)]
enum Asked {
    Question(Question),
    Hidden(String),
}

/// Answers from a script in order and keeps what it was asked live.
#[derive(Debug, Default)]
struct Script {
    answers: Mutex<VecDeque<Scripted>>,
    asked: Mutex<Vec<Asked>>,
    /// The framing of each question asked live, `None` for one asked without.
    framings: Mutex<Vec<Option<Framing>>>,
    /// How many answers the sequence took back from it.
    taken_back: AtomicUsize,
}

impl Script {
    fn new(answers: Vec<Scripted>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            ..Self::default()
        })
    }

    fn framings(&self) -> Vec<Option<Framing>> {
        self.framings.lock().expect("framings").clone()
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().expect("asked").clone()
    }

    fn next(&self) -> Scripted {
        self.answers
            .lock()
            .expect("answers")
            .pop_front()
            .expect("an answer is scripted")
    }
}

impl Script {
    fn answer(&self, question: &Question) -> Answer {
        self.asked
            .lock()
            .expect("asked")
            .push(Asked::Question(question.clone()));
        match self.next() {
            Scripted::Ask(answer) => answer,
            Scripted::Hidden(_) => panic!("a hidden value scripted for {question:?}"),
        }
    }
}

impl Prompter for Script {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.framings.lock().expect("framings").push(None);
        Ok(self.answer(question))
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        self.framings
            .lock()
            .expect("framings")
            .push(Some(framing.clone()));
        Ok(self.answer(question))
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        self.framings.lock().expect("framings").push(None);
        Ok(self.hidden_answer(message))
    }

    fn ask_secret_framed(
        &self,
        message: &str,
        framing: &Framing,
    ) -> Result<SecretAnswer, PromptError> {
        self.framings
            .lock()
            .expect("framings")
            .push(Some(framing.clone()));
        Ok(self.hidden_answer(message))
    }

    fn take_back(&self) {
        self.taken_back.fetch_add(1, Ordering::SeqCst);
    }
}

impl Script {
    fn hidden_answer(&self, message: &str) -> SecretAnswer {
        self.asked
            .lock()
            .expect("asked")
            .push(Asked::Hidden(message.to_owned()));
        match self.next() {
            Scripted::Hidden(answer) => answer,
            Scripted::Ask(_) => panic!("an answer scripted for the hidden {message:?}"),
        }
    }
}

fn context(temp: &TempDir, script: &Arc<Script>) -> Context {
    ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set")
        .with_prompter(Arc::<Script>::clone(script))
}

fn quit() -> OpError {
    OpError::new(ErrorCode::Interrupted, "quit")
}

fn pick(index: usize) -> Scripted {
    Scripted::Ask(Answer::Selected(vec![index]))
}

fn typed(text: &str) -> Scripted {
    Scripted::Ask(Answer::Text(text.to_owned()))
}

fn hidden(value: &str) -> Scripted {
    Scripted::Hidden(SecretAnswer::Value(SecretValue::new(value.to_owned())))
}

fn back() -> Scripted {
    Scripted::Ask(Answer::Back)
}

/// Asks a list of three rows, `A`.
fn ask_a(cx: &Context) -> Result<usize, OpError> {
    select_or(cx, "A".to_owned(), &["0", "1", "2"], 0, quit)
}

/// Asks `C`, a yes or no question, which only a yes passes.
fn ask_c(cx: &Context, message: &str) -> Result<(), OpError> {
    match cx.prompter().ask(&Question::Confirm {
        message: message.to_owned(),
        default: ConfirmDefault::No,
    })? {
        Answer::Yes => Ok(()),
        _ => Err(quit()),
    }
}

fn select_checked(asked: &Asked) -> Option<Vec<usize>> {
    match asked {
        Asked::Question(Question::Select { checked, .. }) => Some(checked.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn going_back_asks_the_earlier_question_from_its_answer() {
    let temp = TempDir::new();
    let script = Script::new(vec![pick(2), back(), pick(1), typed("x")]);
    let cx = context(&temp, &script);

    let answer = in_sequence(&cx, |cx| async move {
        let a = ask_a(&cx)?;
        let b = text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
        Ok((a, b))
    })
    .await
    .expect("the sequence ends");

    assert_eq!(answer, (1, "x".to_owned()));
    let asked = script.asked();
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert_eq!(select_checked(&asked[2]), Some(vec![2]));
}

#[tokio::test]
async fn an_answer_taken_back_leaves_the_frontend_and_starts_the_question_asked_again() {
    let temp = TempDir::new();
    let script = Script::new(vec![pick(1), typed("refused"), typed("kept")]);
    let cx = context(&temp, &script);

    let answer = in_sequence(&cx, |cx| async move {
        // Nothing is answered yet, so there is nothing to take back.
        cx.prompter().take_back();
        let a = ask_a(&cx)?;
        let refused = text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
        cx.prompter().take_back();
        let b = text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
        Ok((a, refused, b))
    })
    .await
    .expect("the sequence ends");

    assert_eq!(answer, (1, "refused".to_owned(), "kept".to_owned()));
    assert_eq!(script.taken_back.load(Ordering::SeqCst), 1);
    let Asked::Question(Question::Text { initial, .. }) = &script.asked()[2] else {
        panic!("not a line: {:?}", script.asked());
    };
    assert_eq!(initial, "refused");
}

#[tokio::test]
async fn another_answer_asks_the_questions_of_the_new_answer() {
    let temp = TempDir::new();
    let script = Script::new(vec![
        pick(0),
        typed("b"),
        back(),
        back(),
        pick(1),
        Scripted::Ask(Answer::Yes),
    ]);
    let cx = context(&temp, &script);

    let path = in_sequence(&cx, |cx| async move {
        if ask_a(&cx)? == 0 {
            let b = text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
            ask_c(&cx, "D")?;
            Ok(format!("B {b}"))
        } else {
            ask_c(&cx, "C")?;
            Ok("C".to_owned())
        }
    })
    .await
    .expect("the sequence ends");

    assert_eq!(path, "C");
    let asked = script.asked();
    let initial = asked.iter().find_map(|asked| match asked {
        Asked::Question(Question::Text { initial, .. }) if initial == "b" => Some(initial),
        _ => None,
    });
    assert_eq!(initial.map(String::as_str), Some("b"), "{asked:?}");
    assert!(
        matches!(asked.last(), Some(Asked::Question(Question::Confirm { message, .. })) if message == "C"),
        "{asked:?}"
    );
}

#[tokio::test]
async fn back_at_the_first_question_cancels() {
    let temp = TempDir::new();
    let script = Script::new(vec![back()]);
    let cx = context(&temp, &script);

    let error = in_sequence(&cx, |cx| async move {
        ask_a(&cx)?;
        text_or(&cx, "B", &TextCheck::NotEmpty, quit)
    })
    .await
    .expect_err("going back from the first question cancels");

    assert_eq!(error.to_error_object().message, "quit");
    assert_eq!(script.asked().len(), 1);
}

#[tokio::test]
async fn going_back_over_a_hidden_value_asks_it_again() {
    let flow = |cx: Context| async move {
        let a = ask_a(&cx)?;
        let SecretAnswer::Value(value) = cx.prompter().ask_secret("S")? else {
            return Err(quit());
        };
        ask_c(&cx, "C")?;
        Ok((a, value.expose().to_owned()))
    };

    let temp = TempDir::new();
    let script = Script::new(vec![
        pick(0),
        hidden("v1"),
        back(),
        hidden("v2"),
        Scripted::Ask(Answer::Yes),
    ]);
    let cx = context(&temp, &script);
    let answer = in_sequence(&cx, flow).await.expect("the sequence ends");
    assert_eq!(answer, (0, "v2".to_owned()));

    // Back twice: from C to S, then from S to A, which starts on its answer.
    let script = Script::new(vec![
        pick(0),
        hidden("v1"),
        back(),
        Scripted::Hidden(SecretAnswer::Back),
        pick(1),
        hidden("v3"),
        Scripted::Ask(Answer::Yes),
    ]);
    let cx = context(&temp, &script);
    let answer = in_sequence(&cx, flow).await.expect("the sequence ends");
    assert_eq!(answer, (1, "v3".to_owned()));
    assert_eq!(select_checked(&script.asked()[4]), Some(vec![0]));
}

#[tokio::test]
async fn a_read_is_not_repeated_after_going_back() {
    let temp = TempDir::new();
    let script = Script::new(vec![pick(0), back(), pick(0), typed("y")]);
    let cx = context(&temp, &script);
    let memo = ReadMemo::default();
    let reads = AtomicUsize::new(0);
    let source = ValueSource::Env {
        var: "TOKEN".to_owned(),
    };

    let value = in_sequence(&cx, |cx| {
        let (memo, reads, source) = (&memo, &reads, &source);
        async move {
            ask_a(&cx)?;
            let value = memo
                .get_or_read(source, async {
                    reads.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(SecretValue::new("v".to_owned())))
                })
                .await?
                .expect("a value");
            text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
            Ok(value.expose().to_owned())
        }
    })
    .await
    .expect("the sequence ends");

    assert_eq!(value, "v");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_replay_forwards_the_framing() {
    let temp = TempDir::new();
    let script = Script::new(vec![
        pick(2),
        Scripted::Hidden(SecretAnswer::Back),
        pick(1),
        hidden("x"),
        back(),
        hidden("y"),
        typed("b"),
    ]);
    let cx = context(&temp, &script);
    let framing = |question: &str| Framing {
        part: Some(Arc::new(PartFraming {
            label: "MCP server".to_owned(),
            name: "slack".to_owned(),
            of: None,
            details: Vec::new(),
            rows: Vec::new(),
            server: Some("slack".to_owned()),
        })),
        item: Some(ItemFraming {
            kind: ItemKind::Input,
            name: "token".to_owned(),
            hint: None,
            key: "token".to_owned(),
        }),
        question: question.to_owned(),
        refused: None,
        allowance: None,
        placeholder: None,
    };

    let (a, value) = in_sequence(&cx, |cx| {
        let (list, value) = (framing("A"), framing("Value"));
        async move {
            let asked = Asking {
                message: "A".to_owned(),
                framing: Some(list),
            };
            let a = select_or(&cx, asked, &["0", "1", "2"], 0, quit)?;
            let SecretAnswer::Value(typed) = cx.prompter().ask_secret_framed("Value", &value)?
            else {
                return Err(quit());
            };
            text_or(&cx, "B", &TextCheck::NotEmpty, quit)?;
            Ok((a, typed))
        }
    })
    .await
    .expect("the sequence ends");

    assert_eq!((a, value.expose()), (1, "y"));
    let (list, value) = (Some(framing("A")), Some(framing("Value")));
    assert_eq!(
        script.framings(),
        [
            list.clone(),
            value.clone(),
            list,
            value.clone(),
            None,
            value,
            None
        ],
        "a list and a hidden value asked again keep their framing"
    );
}
