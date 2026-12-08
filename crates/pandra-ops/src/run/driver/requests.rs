//! The requests a harness makes during a turn: who answers them, and how the controller hands
//! them to the caller or answers them itself.

use std::pin::Pin;

use pandra_fs::CancelToken;
use pandra_harness::{CodecIo, HarnessRequest, RequestAnswer, RequestId, headless_answer};
use tokio::sync::{mpsc, oneshot};

use super::{Controller, Next, Soft};

/// How many relayed requests may wait for their caller at once; one more is answered as in a
/// headless run.
pub(super) const RELAY_QUEUE: usize = 32;

/// Who answers the requests a harness makes during a turn.
#[derive(Debug)]
pub enum Requests {
    /// Nobody: each is answered as [`headless_answer`] says, without waiting.
    Headless,
    /// The receiver of this channel, which answers each through its [`RelayedRequest`].
    Relay(mpsc::Sender<RelayedRequest>),
}

impl Requests {
    /// Relayed requests, and the receiver they arrive at. The channel holds a bounded number;
    /// a request that finds it full, or the receiver gone, is answered as in a headless run.
    pub fn relay() -> (Requests, mpsc::Receiver<RelayedRequest>) {
        let (sender, receiver) = mpsc::channel(RELAY_QUEUE);
        (Requests::Relay(sender), receiver)
    }
}

/// A harness's request handed to its caller, with the way back for the answer.
///
/// A request is answered as [`headless_answer`] says when `answer` is dropped, when the turn is
/// cancelled or the run stops first, and an answer that comes after that is ignored. One still
/// waiting when the turn ends is dropped, since the harness no longer waits for it.
#[derive(Debug)]
pub struct RelayedRequest {
    /// What the harness asks.
    pub request: HarnessRequest,
    /// Where the answer goes.
    pub answer: oneshot::Sender<RequestAnswer>,
}

/// A relayed request whose answer the turn waits for beside the harness's output.
#[derive(Debug)]
pub(super) struct Relayed {
    pub(super) id: RequestId,
    pub(super) request: HarnessRequest,
    pub(super) answer: oneshot::Receiver<RequestAnswer>,
}

impl Controller {
    /// Hands the harness's request `id` to the caller, or answers it as in a headless run when
    /// nobody takes it; what stopped the writing, when something did.
    pub(super) async fn take_request(
        &mut self,
        hard: &CancelToken,
        id: RequestId,
        request: HarnessRequest,
        soft: Soft,
    ) -> Option<Next> {
        // The waiting ones are bounded too: a caller that takes requests and never answers them
        // would otherwise grow them for as long as the harness asks.
        if let Requests::Relay(caller) = &self.requests
            && self.relayed.len() < RELAY_QUEUE
        {
            let (answer, receiver) = oneshot::channel();
            let relayed = RelayedRequest {
                request: request.clone(),
                answer,
            };
            if caller.try_send(relayed).is_ok() {
                self.relayed.push(Relayed {
                    id,
                    request,
                    answer: receiver,
                });
                return None;
            }
        }
        self.answer_unattended(hard, &id, &request, soft).await
    }

    /// Answers the harness's request `id` as nobody can answer in a headless run; what stopped
    /// the writing, when something did.
    pub(super) async fn answer_unattended(
        &mut self,
        hard: &CancelToken,
        id: &RequestId,
        request: &HarnessRequest,
        soft: Soft,
    ) -> Option<Next> {
        self.answer(hard, id, headless_answer(request), soft).await
    }

    /// Answers the harness's request `id` with `answer`; what stopped the writing, when something
    /// did. An answer the codec cannot write, such as one for a request the harness withdrew or
    /// one that does not fit the request, writes nothing.
    pub(super) async fn answer(
        &mut self,
        hard: &CancelToken,
        id: &RequestId,
        answer: RequestAnswer,
        soft: Soft,
    ) -> Option<Next> {
        let mut io = CodecIo::default();
        self.codec.answer(id, answer, &mut io).ok()?;
        self.send(hard, io.take_lines(), soft).await
    }

    /// Answers the harness's request `id` with `answer`, or with `fallback` when the codec cannot
    /// write `answer` for it; what stopped the writing, when something did.
    pub(super) async fn answer_or(
        &mut self,
        hard: &CancelToken,
        id: &RequestId,
        answer: RequestAnswer,
        fallback: RequestAnswer,
        soft: Soft,
    ) -> Option<Next> {
        let mut io = CodecIo::default();
        match self.codec.answer(id, answer, &mut io) {
            Ok(()) => self.send(hard, io.take_lines(), soft).await,
            Err(_) => self.answer(hard, id, fallback, soft).await,
        }
    }

    /// Answers every relayed request that waits as in a headless run, so that no caller's
    /// silence holds a cancelled turn; what stopped the writing, when something did.
    pub(super) async fn withdraw_relayed(&mut self, hard: &CancelToken) -> Option<Next> {
        for relayed in std::mem::take(&mut self.relayed) {
            let answer = headless_answer(&relayed.request);
            if let Some(stopped) = self.answer(hard, &relayed.id, answer, Soft::Ignore).await {
                return Some(stopped);
            }
        }
        None
    }
}

/// Waits for the first of `relayed` to be answered, or for its answer sender to be dropped, and
/// returns its index with the answer.
pub(super) async fn first_answer(relayed: &mut [Relayed]) -> (usize, Option<RequestAnswer>) {
    std::future::poll_fn(|cx| {
        for (index, waiting) in relayed.iter_mut().enumerate() {
            if let std::task::Poll::Ready(answer) = Pin::new(&mut waiting.answer).poll(cx) {
                return std::task::Poll::Ready((index, answer.ok()));
            }
        }
        std::task::Poll::Pending
    })
    .await
}
