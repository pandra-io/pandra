//! The sink of one run of a quest: it wraps each of the run's events in the step it belongs to.

use std::sync::Arc;

use pandra_protocol::Event;

use crate::events::EventSink;

/// Passes each event of one run to the quest's sink as `Event::Step`, naming the step or check.
#[derive(Debug)]
pub(crate) struct StepSink {
    /// The name of the step or check the run carries out.
    pub(crate) step: String,
    /// The quest's sink.
    pub(crate) inner: Arc<dyn EventSink>,
}

impl EventSink for StepSink {
    fn emit(&self, event: Event) {
        self.inner.emit(Event::Step {
            step: self.step.clone(),
            event: Box::new(event),
        });
    }
}
