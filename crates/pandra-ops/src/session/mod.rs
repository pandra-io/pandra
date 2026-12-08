//! Operations on persisted sessions: where a run sits among nested runs, listing and removing
//! sessions, their worktrees, their logs, and selecting the one a resume continues.

pub(crate) mod ancestry;
mod commands;
mod duration;
mod list;
pub(crate) mod logs;
mod prune;
mod remove;
mod resources;
mod select;
mod send;
mod stop;
pub(crate) mod time;
mod unreadable;
mod wait;
pub(crate) mod worktree;

pub(crate) use ancestry::ancestry;
pub(crate) use commands::summarize;
pub(crate) use list::read_only_sessions;
pub(crate) use prune::{
    PruneCandidates, confirm_removal, count, prune_candidates, remove_candidates,
};
pub(crate) use remove::{
    Locked, STOP_WAIT, lock_session, owner_socket, remove_locked, stop_leftover_harness,
};
pub(crate) use select::{
    check_home_free, lock_for_resume, no_conversation, select_session, session_label,
    session_selector, unavailable_error, unavailable_reason,
};
pub(crate) use stop::stop_through;
pub(crate) use wait::{Deadline, pause};
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the public path of these items"
)]
pub use {
    crate::run::approval::{ResumedAgent, resumed_agent},
    crate::run::resume::{ResumePrompt, ResumeRequest, resume, resume_in},
    commands::{
        InspectSessionsRequest, ListRequest, ListScope, RemoveSessionsRequest, session_inspect,
        session_ls, session_rm,
    },
    duration::parse_duration,
    list::{
        SESSION_COLUMNS, SESSION_CUTTABLE, SessionListing, find_session, list_sessions,
        session_cells, state_name,
    },
    logs::since::{ParseSinceError, Since},
    logs::text::{log_plan_line, log_run_summary, log_text, tool_status_mark},
    logs::{LogSelection, LogsRequest, session_logs, session_logs_read},
    prune::{PruneAnswer, PruneOutcome, session_prune, session_prune_outcome, skipped_reason},
    remove::{RemoveRefusal, Removed, remove_session, remove_session_in, stop_reserved_leftover},
    select::{PickScope, SessionChoice},
    send::{SendRequest, session_send, session_send_in},
    stop::{StopSessionsRequest, session_stop, session_stop_in},
    wait::{WaitRequest, find_run, session_wait, wait_for_run},
};

use pandra_protocol::QuestId;
use pandra_state::SessionRecord;

/// The quest the session `record` worked for, if it was a quest's member.
pub(crate) fn quest_id(record: &SessionRecord) -> Option<QuestId> {
    Some(record.guild.as_ref()?.quest.as_ref()?.id)
}
