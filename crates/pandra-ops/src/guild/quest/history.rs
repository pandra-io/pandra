//! A quest's history: every turn of each step and check, of every attempt, from the quest's
//! events taken in order.
//!
//! Every entry comes from an event of the output, which the caller read under the cap of a
//! quest's kept events, so the entries hold at most what that read held.

use std::collections::HashMap;

use pandra_protocol::{QuestEvent, QuestTurn, RecordedQuestEvent, StepResult, Tagged};

/// The turns of a quest, from its events taken in order: a `step` event starts a turn, and an
/// `answer` or `step_result` that names a step or check fills that one's latest turn, since a
/// step or check runs one turn at a time.
#[derive(Debug, Default)]
pub(crate) struct History {
    /// The attempt of the latest `quest` event, 0 before one.
    attempt: u32,
    /// The turns, in the order they started.
    turns: Vec<QuestTurn>,
    /// The index of each step's or check's latest turn, by its name.
    latest: HashMap<String, usize>,
}

impl History {
    /// Takes the next event of the quest's output.
    pub(crate) fn visit(&mut self, kept: &RecordedQuestEvent) {
        match &kept.event {
            QuestEvent::Quest { attempt, .. } => self.attempt = *attempt,
            QuestEvent::Step {
                step,
                check_of,
                turn,
                ..
            } => {
                self.latest.insert(step.clone(), self.turns.len());
                self.turns.push(QuestTurn {
                    attempt: self.attempt,
                    step: step.clone(),
                    check_of: check_of.clone(),
                    turn: *turn,
                    started_at: kept.recorded_at,
                    ended_at: None,
                    answer: None,
                    result: None,
                });
            }
            QuestEvent::Answer(Tagged {
                step: Some(step),
                event,
            }) => {
                if let Some(turn) = self.latest_turn(step) {
                    turn.answer = Some(event.clone());
                }
            }
            QuestEvent::StepResult(StepResult { step, result }) => {
                if let Some(turn) = self.latest_turn(step) {
                    turn.ended_at = Some(kept.recorded_at);
                    turn.result = Some(result.clone());
                }
            }
            _ => {}
        }
    }

    /// The latest turn of the step or check `step`, when it had one.
    fn latest_turn(&mut self, step: &str) -> Option<&mut QuestTurn> {
        let index = *self.latest.get(step)?;
        self.turns.get_mut(index)
    }

    /// The turns, in the order they started.
    pub(crate) fn into_turns(self) -> Vec<QuestTurn> {
        self.turns
    }
}

#[cfg(test)]
mod tests;
