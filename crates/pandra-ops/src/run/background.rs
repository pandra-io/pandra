//! The wait of a headless run for the harness's background work and its detached children: after
//! the turns of the prompt and its messages, the turns the harness takes by itself and those of a
//! message or an outcome that came during the wait, until one ends with no work left, no child
//! counting, and nothing waiting.

use pandra_harness::TurnEnd;
use pandra_protocol::{Event, Issue, IssueCode, Outcome, SessionId, Usage};

use super::Run;
use super::driver::{Controller, DriveError, Waited};
use super::plan::PlannedSchema;
use super::prepare::driver_limits;
use super::report::{Report, add_usage};
use crate::{Context, OpError};

/// Waits for the background work the harness reports after `first`, the completed last turn of
/// the prompt and its messages, and for the run's detached children, and returns the last turn:
/// the first that ends with no work left, no child counting, and no outcome waiting, or that
/// fails, or the last before the limit, the settle, or the harness's exit. `report`'s usage
/// becomes that of every turn, and the limit warns. Under an output schema `schema`, the
/// harness's work is waited for only once a turn gave an answer the schema accepts or while an
/// answer may still follow ([`Controller::answer_may_follow`]), as after an answer refused while
/// work of the main conversation runs; children are waited for after any completed turn. The
/// run ends only once no child counts, in the decision that refuses the next; every other end
/// closes the children's links before it returns.
///
/// # Errors
///
/// As [`Controller::wait_background`]: an interrupted run, a harness that exits during a turn,
/// and the other failures that stop the harness.
pub(super) async fn wait_for_background(
    cx: &Context,
    controller: &mut Controller,
    run: &mut Run,
    session: &SessionId,
    schema: Option<&PlannedSchema>,
    first: TurnEnd,
    report: &mut Report,
) -> Result<TurnEnd, DriveError> {
    let harness_waits = |controller: &Controller| {
        controller.waits()
            && (schema.is_none()
                || controller.accepted().is_some()
                || controller.answer_may_follow())
    };
    // The usage of the prompt's and its messages' turns, and of the turns the harness took by
    // itself during the wait.
    let mut turns = first.usage;
    let mut follow_ups: Option<Usage> = None;
    let mut last = first;
    // Whether the settle passed with no turn since, so the harness's work no longer keeps the
    // run waiting.
    let mut settled = false;
    loop {
        if (settled || !harness_waits(controller)) && !controller.children_hold() {
            // A harness that will not read what it took ends the run, whatever still counts.
            if controller.takes_no_more() {
                controller.close_children();
                break;
            }
            if controller.end_children() {
                break;
            }
            // A child came in since: wait for it.
            continue;
        }
        cx.emit(Event::BackgroundWait);
        let waited = match controller.wait_background(cx, run, session).await {
            Ok(waited) => waited,
            Err(error) => {
                // A message's turns that failed, or ended before a failure without a turn.
                if let Some(usage) = error
                    .turn()
                    .map(|turn| turn.usage)
                    .or_else(|| controller.ended_usage())
                {
                    turns = usage;
                }
                report.usage = total(turns, follow_ups);
                return Err(error);
            }
        };
        let turn = match waited {
            Waited::Turn(turn) => {
                follow_ups = Some(follow_ups.map_or(turn.usage, |sum| add_usage(sum, turn.usage)));
                settled = false;
                turn
            }
            Waited::Turns(turn) => {
                turns = turn.usage;
                settled = false;
                turn
            }
            Waited::Children => continue,
            // The limit ends the run only in the decision that refuses the next child, so a child
            // admitted as the limit passed keeps the run waiting, with no limit while it counts.
            Waited::Elapsed if !controller.takes_no_more() && !controller.end_children() => {
                continue;
            }
            Waited::Elapsed => {
                report.warnings.push(background_work_stopped(cx));
                report.work_stopped = true;
                controller.close_children();
                break;
            }
            Waited::Settled => {
                settled = true;
                continue;
            }
            Waited::Exited => {
                controller.close_children();
                break;
            }
        };
        let failed = turn.outcome != Outcome::Completed;
        last = turn;
        if failed {
            controller.close_children();
            break;
        }
    }
    report.usage = total(turns, follow_ups);
    Ok(last)
}

/// The usage of the loop's `turns` and the wait's `follow_ups`.
fn total(turns: Usage, follow_ups: Option<Usage>) -> Usage {
    follow_ups.map_or(turns, |sum| add_usage(turns, sum))
}

/// The minutes of the wait's limit.
fn limit_minutes(cx: &Context) -> u64 {
    driver_limits(cx).background_idle.as_secs() / 60
}

/// The warning that the wait's limit stopped the harness's background work.
fn background_work_stopped(cx: &Context) -> Issue {
    let minutes = limit_minutes(cx);
    Issue {
        code: IssueCode::BackgroundWorkStopped,
        message: format!(
            "the agent's background work was still running {minutes} minutes after its last turn and was stopped; the answer is what its turns gave so far"
        ),
        details: None,
    }
}

/// `mismatch`, the run's `output_schema_mismatch`, and when the wait's limit stopped the
/// harness's background work (`report.work_stopped`), with a message that says first why no turn
/// gave an answer: Pandra refused the agent's answers while its work ran, and the limit stopped
/// that work.
pub(super) fn stopped_answer(cx: &Context, report: &Report, mismatch: OpError) -> OpError {
    if !report.work_stopped {
        return mismatch;
    }
    let minutes = limit_minutes(cx);
    let message = format!(
        "Pandra refuses the agent's structured answers while its background work runs, and that work was stopped {minutes} minutes after the agent's last turn; {}",
        mismatch.message()
    );
    mismatch.with_message(message)
}
