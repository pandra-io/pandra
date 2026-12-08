//! The events a headless run keeps for `pandra session wait`: what passes through the run's sink
//! after its `session` event that tells how the run ended.

use std::sync::{Arc, Mutex, PoisonError};

use pandra_protocol::{Event, EventDetail, Issue, IssueCode, RunId, StreamEvent};
use pandra_state::Sessions;

use super::report::Report;
use crate::{Context, EventSink, OpError};

/// `cx`, keeping in `report` the warnings and answers emitted through it from now on.
pub(super) fn keeping_events(cx: &Context, report: &mut Report) -> Context {
    let kept = Arc::new(KeptEvents {
        inner: cx.shared_events(),
        kept: Mutex::new(Vec::new()),
    });
    report.kept = Some(Arc::clone(&kept));
    cx.clone().with_events(kept)
}

/// Passes every event on to the sink it wraps, and keeps a copy of each warning and answer.
#[derive(Debug)]
pub(super) struct KeptEvents {
    inner: Arc<dyn EventSink>,
    kept: Mutex<Vec<Event>>,
}

impl KeptEvents {
    /// The warnings and answers emitted so far, in order.
    pub(super) fn events(&self) -> Vec<Event> {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl EventSink for KeptEvents {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Warning(_) | Event::Answer(_)) {
            self.kept
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event.clone());
        }
        self.inner.emit(event);
    }
}

/// Keeps the events that end a headless run in its session, for `pandra session wait`: those it
/// emitted after its `session` event and those `conclude` will emit. One that cannot be kept is a
/// warning, which the outcome does not depend on.
pub(super) fn keep_events(cx: &Context, run_id: &RunId, report: &mut Report) {
    let (Some(kept), Some(session)) = (&report.kept, report.session) else {
        return;
    };
    let events: Vec<StreamEvent> = kept
        .events()
        .into_iter()
        .chain(report.closing_events(cx))
        .filter_map(|event| StreamEvent::project(&event, EventDetail::Default))
        .collect();
    let kept = Sessions::open(cx.dirs())
        .and_then(|sessions| sessions.keep_events(&session, run_id, &events));
    if let Err(error) = kept {
        report.warnings.push(Issue {
            code: IssueCode::RecordInvalid,
            message: format!(
                "the events that end the run were not kept: {}",
                OpError::from(error).message()
            ),
            details: None,
        });
    }
}
