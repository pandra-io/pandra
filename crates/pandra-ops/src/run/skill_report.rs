//! The skills a run loaded: which of the skills installed for it the session's conversation
//! loaded by the run's end, read from the harness's record as `pandra logs` reads it.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;

use pandra_harness::{Adapter, EntryBody};
use pandra_package::{Manifest, SkillRef, qualified_skill_name};
use pandra_protocol::{AddedSource, RunSkills, SessionId};
use pandra_state::{Environments, RunRecord, SessionRecord, SessionSkills};

use super::added::Added;
use super::ownership::Run;
use super::plan::RunPlan;
use super::roots::foreign_skills;
use crate::Context;
use crate::harness::adapter_for;
use crate::session::logs::{ConversationReader, EntryRuns, ReadEnd, RecordLine, run_skill_dirs};
use crate::skill::{PandraSkill, SKILL_DIRECTORY};

/// How many skills Pandra did not install `loaded` keeps, the first loaded, so that a record the
/// agent fills with made-up names cannot grow the lists without bound.
const MAX_OTHER_SKILLS: usize = 100;

/// The skills installed for a run, as Pandra names them, in the order of their names.
#[derive(Debug, Clone)]
pub(crate) struct SkillSet {
    installed: Vec<String>,
}

impl SkillSet {
    /// The skills a run of `plan` installs, with Pandra's own skill for `Include`, and the user's
    /// skills when its skill sources hold `home`.
    pub(crate) fn of_run(cx: &Context, plan: &RunPlan, skill: PandraSkill) -> Self {
        let user_skills = if plan.added.skill_sources.value.contains(&AddedSource::Home) {
            user_skill_names(plan.harness.adapter, cx.dirs().home())
        } else {
            Vec::new()
        };
        Self::new(
            plan.agent.package().manifest(),
            &plan.added,
            skill,
            &user_skills,
        )
    }

    /// The package's skills of `manifest`, qualified when namespaced, the Pandra-level skills of
    /// `added`, Pandra's own skill for `Include`, and the user's skills `user_skills` names.
    fn new(manifest: &Manifest, added: &Added, skill: PandraSkill, user_skills: &[String]) -> Self {
        // `skills` lists every skill, the namespaced ones too.
        let namespaces = manifest.skill_namespaces();
        let mut installed: Vec<String> = manifest
            .skills
            .iter()
            .map(|skill| qualified_skill_name(namespaces.get(skill.as_str()).copied(), skill))
            .chain(added.skills.iter().map(|skill| skill.name.to_string()))
            .chain((skill == PandraSkill::Include).then(|| SKILL_DIRECTORY.to_owned()))
            .chain(user_skills.iter().cloned())
            .collect();
        installed.sort_unstable();
        installed.dedup();
        Self { installed }
    }
}

/// The names of the user's skills that the harness of `adapter` reads from its directory in
/// `user_home`: the skills directly below it, by the names the directory lists. Empty when the
/// harness reads no such directory, and when the walk passes its bounds, since the walk only feeds
/// the report and the run goes on.
fn user_skill_names(adapter: &dyn Adapter, user_home: &Path) -> Vec<String> {
    let Some(dir) = adapter.home_skill_dir() else {
        return Vec::new();
    };
    foreign_skills(
        user_home,
        user_home,
        Some(user_home),
        &[],
        std::slice::from_ref(&dir),
    )
    .map_or_else(|_| Vec::new(), |found| found.home_names)
}

/// The skills of the conversation of the session of `record` by the end of the run of `run`, both
/// records as the run holds them, among the skills `set` installs; `None` when they are unknown:
/// the harness has no adapter, the session names no record of its conversation, that record or an
/// earlier run's record cannot be read, or reading them spends what is left of `budget`.
///
/// Each earlier run's record is opened once and charged to `budget` at its size before it is
/// read, and the conversation's record as it is read, so the bytes read are at most `budget`
/// whatever the session's length; of an earlier run's record only its skill directories are kept.
/// The lists hold at most the installed skills and [`MAX_OTHER_SKILLS`] others, each a skill's
/// name.
pub(crate) fn run_skills(
    cx: &Context,
    record: &SessionRecord,
    run: &RunRecord,
    set: &SkillSet,
    budget: &mut usize,
) -> Option<RunSkills> {
    adapter_for(record.harness)?;
    record.conversation.as_ref()?;
    let sessions = cx.sessions().ok()?;
    let environments = Environments::open(cx.dirs()).ok()?;
    // The runs whose records stand, as `pandra logs` places entries among them.
    let mut activated = Vec::new();
    let mut dirs = Vec::new();
    let mut current = None;
    for session_run in &record.runs {
        if session_run.run_id == run.id {
            current = Some(activated.len());
            dirs.extend(run_skill_dirs(cx, &environments, record, run));
        } else {
            let mut left = u64::try_from(*budget).unwrap_or(u64::MAX);
            let earlier = sessions.read_run_within(&session_run.run_id, &mut left);
            *budget = usize::try_from(left).unwrap_or(usize::MAX);
            let Some(earlier) = earlier.ok()? else {
                continue;
            };
            dirs.extend(run_skill_dirs(cx, &environments, record, &earlier));
        }
        activated.push(session_run.activated_at);
    }
    let mut reader = ConversationReader::new(record, dirs);
    if reader.open(&environments, record).is_some() {
        return None;
    }
    let mut places = EntryRuns::new(activated);
    let mut loads = Loads::new(set);
    let end = reader.read(budget, &mut |line| {
        let RecordLine::Entry(entry) = line else {
            return ControlFlow::Continue(());
        };
        places.observe(entry.recorded_at);
        match entry.body {
            EntryBody::ToolCall { skills, .. } => {
                let in_run = places.place().is_some_and(|place| Some(place) == current);
                for name in &skills {
                    if let Some(name) = loads.add(name)
                        && in_run
                    {
                        loads.add_in_run(name);
                    }
                }
            }
            EntryBody::UserMessage { .. }
            | EntryBody::AgentMessage { .. }
            | EntryBody::Plan { .. } => {
                places.place();
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    (end.ok()? == ReadEnd::AtEnd).then(|| loads.lists(set, record))
}

/// The skills of the conversation active at the end of the run `run`, else of `launch`, the
/// session the run created or resumed, when its record keeps them, and the objects its record
/// keeps, in the order of `sessions_activated`: empty and `None` unless the run has its skills and
/// its harness started.
///
/// The conversation active at the end comes first and the others in the reverse of the order the
/// run first took them; they share one budget of `skill_report_bytes`, and the objects kept take
/// at most `skill_lists_bytes`, and no more than the record leaves of what a reader reads
/// (`RunRecord::skills_room`), so a session past either has none.
pub(crate) fn end_skills(
    cx: &Context,
    run: &Run,
    launch: Option<SessionId>,
) -> (Option<RunSkills>, Vec<SessionSkills>) {
    let record = run.record();
    let (Some(set), Some(_)) = (run.skill_set(), &record.launch) else {
        return (None, Vec::new());
    };
    let active = record.active_session.or(launch);
    let others = record
        .sessions_activated
        .iter()
        .rev()
        .filter(|session| Some(**session) != active);
    let mut budget = cx.limits().skill_report_bytes;
    let mut room = cx.limits().skill_lists_bytes.min(record.skills_room());
    let mut shown = None;
    let mut kept = Vec::new();
    for session in active.iter().chain(others) {
        let Some(skills) = run_skills(cx, run.session(session), record, set, &mut budget) else {
            continue;
        };
        let object = SessionSkills {
            session_id: *session,
            skills,
        };
        let Some(left) = room.checked_sub(object.record_bytes()) else {
            break;
        };
        room = left;
        // The lists the record cannot keep are unknown wherever they show.
        if Some(*session) == active {
            shown = Some(object.skills.clone());
        }
        kept.push(object);
    }
    let mut kept: HashMap<SessionId, SessionSkills> = kept
        .into_iter()
        .map(|object| (object.session_id, object))
        .collect();
    let mut ordered: Vec<SessionSkills> = record
        .sessions_activated
        .iter()
        .filter_map(|session| kept.remove(session))
        .collect();
    // The launch session, when the run's record could not name it.
    ordered.extend(kept.into_values());
    (shown, ordered)
}

/// The loads read so far.
struct Loads<'s> {
    installed: HashSet<&'s str>,
    loaded: Vec<String>,
    seen: HashSet<String>,
    others: usize,
    in_run: Vec<String>,
    seen_in_run: HashSet<String>,
}

impl<'s> Loads<'s> {
    fn new(set: &'s SkillSet) -> Self {
        Self {
            installed: set.installed.iter().map(String::as_str).collect(),
            loaded: Vec::new(),
            seen: HashSet::new(),
            others: 0,
            in_run: Vec::new(),
            seen_in_run: HashSet::new(),
        }
    }

    /// Counts a load of `name`, and gives the name when `loaded` holds it: a name that is no
    /// skill's is dropped, and so is a skill Pandra did not install once `loaded` holds
    /// [`MAX_OTHER_SKILLS`] of them.
    fn add<'n>(&mut self, name: &'n str) -> Option<&'n str> {
        let name = kept_name(name)?;
        if !self.seen.contains(name) {
            if !self.installed.contains(name) {
                if self.others == MAX_OTHER_SKILLS {
                    return None;
                }
                self.others += 1;
            }
            self.seen.insert(name.to_owned());
            self.loaded.push(name.to_owned());
        }
        Some(name)
    }

    /// Counts a load of `name`, which `loaded` holds, by the run itself.
    fn add_in_run(&mut self, name: &str) {
        if self.seen_in_run.insert(name.to_owned()) {
            self.in_run.push(name.to_owned());
        }
    }

    /// The four lists, with the preloaded skills of `record`.
    fn lists(self, set: &SkillSet, record: &SessionRecord) -> RunSkills {
        let preloaded: Vec<String> = record
            .preload
            .iter()
            .flat_map(|preload| preload.skills.iter().map(|skill| skill.name.clone()))
            .collect();
        let shown: HashSet<&str> = preloaded.iter().map(String::as_str).collect();
        let not_loaded = set
            .installed
            .iter()
            .filter(|name| !self.seen.contains(*name) && !shown.contains(name.as_str()))
            .cloned()
            .collect();
        RunSkills {
            loaded: self.loaded,
            preloaded,
            not_loaded,
            loaded_in_run: self.in_run,
        }
    }
}

/// `name` when it is a skill's name, with its namespace when it has one, so a name a Claude Code
/// record's Skill call or a crafted line holds that is no skill's is dropped.
fn kept_name(name: &str) -> Option<&str> {
    name.parse::<SkillRef>().ok().map(|_| name)
}
