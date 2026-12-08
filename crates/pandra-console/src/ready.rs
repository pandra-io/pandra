//! Whether a save made an agent ready: a pop-up opened for an agent remembers whether the Agents
//! panel last read it as ready, and once its save ends and the panel reads the agent ready, the
//! bottom line says so.

use crate::text::Naming;

/// An agent as the Agents panel last read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentReady {
    /// The agent as a command names it.
    pub(crate) reference: String,
    /// Its identity, which a session names it by.
    pub(crate) identity: String,
    /// Its row's text, escaped.
    pub(crate) title: String,
    /// Whether nothing stops it from running.
    pub(crate) ready: bool,
}

/// The agent a change is made for, and whether it was ready before.
#[derive(Debug, Clone)]
struct Watched {
    reference: String,
    was_ready: bool,
}

/// The agent the pop-ups open now are for, and the one whose save ended until the panel reads
/// it again.
#[derive(Debug, Default)]
pub(crate) struct ReadyWatch {
    open: Option<Watched>,
    saved: Option<Watched>,
}

impl ReadyWatch {
    /// A pop-up opens over the panes for the agent `reference` names, as `agents` last read it;
    /// `None` for a pop-up of no agent's.
    pub(crate) fn opened(&mut self, reference: Option<String>, agents: &[AgentReady]) {
        self.open = reference.and_then(|reference| {
            let agent = agents.iter().find(|agent| agent.reference == reference)?;
            Some(Watched {
                was_ready: agent.ready,
                reference,
            })
        });
    }

    /// The pop-ups' change was saved: the agent is read again with the panels.
    pub(crate) fn saved(&mut self) {
        self.saved = self.open.take();
    }

    /// A key: what the bottom line said is gone, and so is the save it said it of.
    pub(crate) fn key(&mut self) {
        self.saved = None;
    }

    /// The Agents panel read `agents`: what the bottom line says when the agent of the save that
    /// ended was not ready and is now.
    pub(crate) fn read(&mut self, agents: &[AgentReady]) -> Option<Naming> {
        let saved = self.saved.as_ref()?;
        let agent = agents
            .iter()
            .find(|agent| agent.reference == saved.reference)?;
        if saved.was_ready {
            self.saved = None;
            return None;
        }
        agent.ready.then(|| {
            self.saved = None;
            Naming::new("Saved: ", &agent.title, " is ready (r run)")
        })
    }
}
