//! Guild labels for tests, with every field a test does not name set to a fixed value, so that a
//! new field changes these functions instead of every test that builds a label. A test sets what
//! it checks with struct-update syntax.
//!
//! Production code builds its labels in full, so the compiler makes it set each new field;
//! these functions exist only in this crate's tests and under the `test-util` feature.

use crate::{MemberLabel, QuestId, QuestLabel, RunGuildLabel};

/// The label of a `guild run` of `member` from the guild file `file`, outside a linked worktree
/// and with no profile.
///
/// # Panics
///
/// When `member` is not a valid name.
pub fn run_guild_label(file: &str, member: &str) -> RunGuildLabel {
    run_label_of(MemberLabel {
        file: file.to_owned(),
        identity: file.to_owned(),
        member: member.parse().expect("a member name"),
        profile: None,
    })
}

/// The label of a `guild run` of the member `guild` names, with no quest.
pub fn run_label_of(guild: MemberLabel) -> RunGuildLabel {
    RunGuildLabel { guild, quest: None }
}

/// The label of the step `step` of the quest `name` carried out as `id`, in its first attempt.
///
/// # Panics
///
/// When `name` or `step` is not a valid name.
pub fn quest_label(name: &str, id: QuestId, step: &str) -> QuestLabel {
    QuestLabel {
        name: name.parse().expect("a quest name"),
        id,
        attempt: 1,
        step: step.parse().expect("a step name"),
        check_of: None,
    }
}
