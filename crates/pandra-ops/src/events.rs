//! Where an operation reports what happens while it runs.

use std::fmt;

use pandra_protocol::Event;

/// Receives the events of an operation, such as progress and warnings, as they happen.
///
/// The frontend decides how to show them; an operation never prints.
pub trait EventSink: Send + Sync + fmt::Debug {
    /// Takes one event.
    fn emit(&self, event: Event);
}

/// The sink of a context that was given none: it drops every event.
#[derive(Debug)]
pub(crate) struct DiscardEvents;

impl EventSink for DiscardEvents {
    fn emit(&self, _event: Event) {}
}
