//! Claude Code's background work as the codec reads it from `system/background_tasks_changed`
//! and `system/init`: which tasks count, which hold the run, and whether one just ended.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use pandra_harness::{BackgroundTasks, BackgroundWork};
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

/// The most tasks a list may hold; Claude Code lists a few.
const MAX_TASKS: usize = 1000;

/// The most bytes of a task's ID, type, or parent; Claude Code's are a few dozen.
const MAX_FIELD: usize = 256;

/// One entry of `background_tasks_changed`.
#[derive(Debug)]
pub(super) struct BackgroundTask {
    task_id: String,
    /// Such as `local_bash` for a command or a Monitor watch, or `local_agent` for a subagent.
    task_type: Option<String>,
    /// The subagent that started the task, sent by 2.1.292 and later.
    parent_task_id: Option<String>,
    /// Set on a task Claude Code runs for itself, which no turn waits for.
    ambient: Option<bool>,
}

/// Reads `line`, a `system/background_tasks_changed` message, without the tagged message types,
/// which would buffer the whole line: the list is read one entry at a time, and a list of more
/// than [`MAX_TASKS`] entries, or an entry with a field over [`MAX_FIELD`] bytes, is refused, so
/// the list and the IDs the codec keeps from it stay bounded in total.
pub(super) fn read_tasks(line: &[u8]) -> Result<Vec<BackgroundTask>, serde_json::Error> {
    #[derive(Deserialize)]
    struct List {
        tasks: Tasks,
    }
    serde_json::from_slice::<List>(line).map(|list| list.tasks.0)
}

/// The tasks of a list, read under its bounds.
struct Tasks(Vec<BackgroundTask>);

impl<'de> Deserialize<'de> for Tasks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(BoundedTasks)
    }
}

struct BoundedTasks;

impl<'de> Visitor<'de> for BoundedTasks {
    type Value = Tasks;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a list of at most {MAX_TASKS} background tasks")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Tasks, A::Error> {
        let mut tasks = Vec::new();
        while let Some(entry) = seq.next_element::<Entry<'de>>()? {
            if tasks.len() == MAX_TASKS {
                return Err(de::Error::custom(format_args!(
                    "more than {MAX_TASKS} background tasks"
                )));
            }
            tasks.push(entry.owned()?);
        }
        Ok(Tasks(tasks))
    }
}

/// An entry as the line holds it, its text borrowed until its length is checked.
#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(borrow)]
    task_id: Cow<'a, str>,
    #[serde(borrow)]
    task_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    parent_task_id: Option<Cow<'a, str>>,
    ambient: Option<bool>,
}

impl Entry<'_> {
    fn owned<E: de::Error>(self) -> Result<BackgroundTask, E> {
        let field = |text: Cow<'_, str>| {
            if text.len() > MAX_FIELD {
                return Err(E::custom(format_args!(
                    "a background task's field is longer than {MAX_FIELD} bytes"
                )));
            }
            Ok(text.into_owned())
        };
        Ok(BackgroundTask {
            task_id: field(self.task_id)?,
            task_type: self.task_type.map(field).transpose()?,
            parent_task_id: self.parent_task_id.map(field).transpose()?,
            ambient: self.ambient,
        })
    }
}

/// The task type of a Bash command or a Monitor watch.
const LOCAL_BASH: &str = "local_bash";

/// Where Pandra's prompts are when a line arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Prompts {
    /// None was written yet.
    NoneYet,
    /// One waits for its turn's end.
    Pending,
    /// Every prompt written had its turn's end.
    Answered,
}

/// The background work, the tasks once listed as a subagent's, and whether the current turn showed
/// anything.
#[derive(Debug, Default)]
pub(super) struct BackgroundState {
    work: BackgroundWork,
    /// Whether the turn since the last `system/init` showed nothing yet: no message of the main
    /// conversation's model, and no message taken into it.
    turn_empty: bool,
    /// The IDs of the listed tasks that were ever listed with a `parent_task_id`, kept only while
    /// they are listed: Claude Code can list a subagent's command without its parent later.
    attributed: BTreeSet<String>,
}

impl BackgroundState {
    /// Takes the latest list, the whole set of tasks that run. A task Claude Code runs for
    /// itself (`ambient`) does not count; a command of the main conversation holds, and a list of
    /// only tasks that subagents started is `Subagents`. A list that
    /// empties during a turn, a prompt's or Claude Code's own, leaves the tasks `JustEnded` until
    /// the next turn starts.
    pub(super) fn replace(
        &mut self,
        tasks: &[BackgroundTask],
        prompts: Prompts,
    ) -> Option<BackgroundWork> {
        let turn_running = prompts == Prompts::Pending || self.work.in_turn;
        let live: Vec<&BackgroundTask> = tasks
            .iter()
            .filter(|task| task.ambient != Some(true))
            .collect();
        self.attributed = live
            .iter()
            .filter(|task| task.parent_task_id.is_some() || self.attributed.contains(&task.task_id))
            .map(|task| task.task_id.clone())
            .collect();
        let holds = |task: &&BackgroundTask| {
            task.task_type.as_deref() == Some(LOCAL_BASH)
                && !self.attributed.contains(&task.task_id)
        };
        // A task that just ended stays so until a turn starts: a list of only Claude Code's own
        // tasks after it does not replace the settle with the limit.
        let tasks = if live.is_empty() {
            if self.work.tasks == BackgroundTasks::JustEnded
                || (turn_running && self.work.tasks != BackgroundTasks::None)
            {
                BackgroundTasks::JustEnded
            } else {
                BackgroundTasks::None
            }
        } else if live.iter().any(holds) {
            BackgroundTasks::Holding
        } else if live
            .iter()
            .any(|task| !self.attributed.contains(&task.task_id))
        {
            BackgroundTasks::Running
        } else {
            BackgroundTasks::Subagents
        };
        self.set(BackgroundWork { tasks, ..self.work })
    }

    /// Takes a `system/init`, the start of a turn: one Claude Code took by itself when every
    /// prompt was answered. A task that just ended no longer does.
    pub(super) fn turn_started(&mut self, prompts: Prompts) -> Option<BackgroundWork> {
        self.turn_empty = true;
        let tasks = match self.work.tasks {
            BackgroundTasks::JustEnded => BackgroundTasks::None,
            tasks => tasks,
        };
        self.set(BackgroundWork {
            tasks,
            in_turn: self.work.in_turn || prompts == Prompts::Answered,
        })
    }

    /// Takes a message of the main conversation's model, or a message taken into the turn.
    pub(super) fn turn_shown(&mut self) {
        self.turn_empty = false;
    }

    /// Takes an empty result of a turn Claude Code took by itself: the end of a turn that showed
    /// nothing since its `system/init`, and nothing within a turn that did.
    pub(super) fn empty_turn_ended(&mut self) -> Option<BackgroundWork> {
        if self.turn_empty {
            self.follow_up_ended()
        } else {
            None
        }
    }

    /// Whether a task of the main conversation is listed: a subagent, or a command or a watch
    /// that no subagent started.
    pub(super) fn main_work_listed(&self) -> bool {
        matches!(
            self.work.tasks,
            BackgroundTasks::Running | BackgroundTasks::Holding
        )
    }

    /// Whether Claude Code is in a turn it took by itself.
    pub(super) fn in_turn(&self) -> bool {
        self.work.in_turn
    }

    /// Takes the end of a turn Claude Code took by itself. Another can start at once, as the turn
    /// for a subagent's notification follows the turn its hand-back gave, so with no task left
    /// the tasks just ended until the next turn starts.
    pub(super) fn follow_up_ended(&mut self) -> Option<BackgroundWork> {
        let tasks = match self.work.tasks {
            BackgroundTasks::None if self.work.in_turn => BackgroundTasks::JustEnded,
            tasks => tasks,
        };
        self.set(BackgroundWork {
            tasks,
            in_turn: false,
        })
    }

    fn set(&mut self, work: BackgroundWork) -> Option<BackgroundWork> {
        (work != self.work).then(|| {
            self.work = work;
            work
        })
    }
}
