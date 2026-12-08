//! What a panel's row is, the tabs the main pane shows it in, and what opening a part from
//! another place asks for.

use std::sync::Arc;

use pandra_ops::BuiltProject;
use pandra_protocol::{HarnessEntry, HarnessKind, InUse, SessionId};

use crate::screen::Screen;
use crate::screens::agent::{AgentScreen, Focus};
use crate::screens::harnesses::HarnessDetails;
use crate::screens::log::LogTab;
use crate::screens::message::ErrorScreen;
use crate::screens::parts::{Opener, PartKind, PartScreen};
use crate::screens::sessions::{Named, SessionScreen};
use crate::screens::settings::{Defaults, DefaultsTab};
use crate::text::ErrorView;

/// A tab of the main pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    /// The parts an agent uses, as a tree, and under them what `pandra agent inspect` shows of
    /// it.
    Agent,
    /// A part's, a harness's, or a session's fields.
    Details,
    /// A session's log.
    Log,
    /// The keys of `[defaults]`.
    Defaults,
}

impl Tab {
    /// Its name in the main pane's title.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tab::Agent => "Agent",
            Tab::Details => "Details",
            Tab::Log => "Log",
            Tab::Defaults => "Defaults",
        }
    }
}

/// A row of the Harnesses tab, as its own load read it, which the main pane shows without
/// reading anything itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HarnessRow {
    pub(crate) kind: HarnessKind,
    /// The installation as `harness list` lists it, or `None` for a harness that is not
    /// installed.
    pub(crate) installed: Option<HarnessEntry>,
    /// The targets of this harness, as the file has them, each with the agents that use it; one
    /// list for every row of the harness.
    pub(crate) users: Arc<[crate::used_by::DirectUser]>,
    /// Whether it is the harness of `defaults.target`.
    pub(crate) default: bool,
    /// Whether it is the one row a run of `defaults.target` uses, marked ` *`: this machine's
    /// installation that runs use, or the harness's `not installed` row.
    pub(crate) marked: bool,
}

impl HarnessRow {
    /// The program of the installation, or `None` for a harness that is not installed.
    pub(crate) fn path(&self) -> Option<&str> {
        self.installed.as_ref().map(|entry| entry.path.as_str())
    }

    /// The platform of another platform's installation, such as the VM guest's build; `None`
    /// for this machine's and for a `not installed` row.
    pub(crate) fn platform(&self) -> Option<&str> {
        self.installed.as_ref()?.platform.as_deref()
    }

    /// Whether runs use this installation.
    pub(crate) fn in_use(&self) -> bool {
        self.installed
            .as_ref()
            .is_some_and(|entry| entry.in_use != InUse::No)
    }
}

/// What the panels' last loads read that a view of another panel's item shows, so the view need
/// not read it again: the Harnesses tab's rows, which an agent's `Harness` row names, and the
/// local project as the Agents panel last built it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Known {
    pub(crate) harnesses: Vec<HarnessRow>,
    /// Each agent of the Agents panel's rows and whether it is ready.
    pub(crate) agents: Vec<crate::ready::AgentReady>,
    /// The names of the targets of the Targets tab's rows.
    pub(crate) targets: Vec<String>,
    pub(crate) project: Option<Arc<BuiltProject>>,
}

/// What a panel's selected row is.
#[derive(Debug, Clone)]
pub(crate) enum Item {
    /// An agent, by the reference a command takes, its row's text, already escaped, and what
    /// changes when its package or its state does.
    Agent {
        reference: String,
        title: String,
        mark: String,
    },
    /// A target, an MCP configuration, or a secret.
    Part {
        kind: PartKind,
        name: String,
    },
    Harness(HarnessRow),
    Session(Named),
    /// The Settings panel's row: the keys of `[defaults]` as its last load read them.
    Settings(Arc<Defaults>),
    /// A row that stands for an error, such as a local project that does not build: its title,
    /// already escaped, and the error.
    Error {
        title: String,
        error: ErrorView,
    },
}

/// What a row is, without what it shows, so that the main pane knows when the selection moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItemId {
    /// An agent's row by the reference it holds.
    Agent(String),
    /// An agent by its identity, as a `Used by` row names it: the row of the revision its
    /// selector chooses.
    Identity(String),
    Part(PartKind, String),
    /// A harness by its kind and its program, `None` for one that is not installed.
    Harness(HarnessKind, Option<String>),
    Session(SessionId),
    Settings,
    Error(String),
}

impl Item {
    /// What the bottom line calls it, escaped, such as the trail's `esc back to work`.
    pub(crate) fn title(&self) -> String {
        match self {
            Item::Agent { title, .. } | Item::Error { title, .. } => title.clone(),
            Item::Part { name, .. } => crate::text::cell(name),
            Item::Harness(row) => row.kind.to_string(),
            Item::Session(named) => named.title.clone(),
            Item::Settings(_) => "Settings".to_owned(),
        }
    }

    pub(crate) fn id(&self) -> ItemId {
        match self {
            Item::Agent { reference, .. } => ItemId::Agent(reference.clone()),
            Item::Part { kind, name } => ItemId::Part(*kind, name.clone()),
            Item::Harness(row) => ItemId::Harness(row.kind, row.path().map(str::to_owned)),
            Item::Session(named) => ItemId::Session(named.id),
            Item::Settings(_) => ItemId::Settings,
            Item::Error { title, .. } => ItemId::Error(title.clone()),
        }
    }

    /// The view of `tab` of it: `opener`, the agent a part was opened for, decides whether a change
    /// may be a copy, and `focus` is the row an agent's tree selects first.
    pub(crate) fn view(
        &self,
        tab: Tab,
        opener: Option<Opener>,
        focus: Option<Focus>,
    ) -> Box<dyn Screen> {
        match (self, tab) {
            (
                Item::Agent {
                    reference,
                    title,
                    mark,
                },
                _,
            ) => {
                Box::new(AgentScreen::new(reference.clone(), title.clone(), mark.clone()).at(focus))
            }
            (Item::Part { kind, name }, _) => {
                Box::new(PartScreen::new(*kind, name.clone(), opener))
            }
            (Item::Harness(row), _) => Box::new(HarnessDetails::new(row.clone())),
            (Item::Session(named), Tab::Log) => Box::new(LogTab::new(named.clone())),
            (Item::Session(named), _) => Box::new(SessionScreen::new(named.clone())),
            (Item::Settings(defaults), _) => Box::new(DefaultsTab::new(Arc::clone(defaults))),
            (Item::Error { error, .. }, _) => Box::new(ErrorScreen::new(error.clone())),
        }
    }
}

/// A part to open in its own panel, from a row that links to it or from a pop-up whose work
/// ended on it.
#[derive(Debug, Clone)]
pub(crate) enum Open {
    /// An agent's pane, its tree selecting `focus` first.
    Agent {
        reference: String,
        focus: Option<Focus>,
    },
    /// An agent's pane by its identity, at the revision its selector chooses.
    Identity(String),
    /// A part's `Details`, opened for `opener`.
    Part {
        kind: PartKind,
        name: String,
        opener: Option<Opener>,
    },
    /// The row of the harness that runs use, else that harness's first row.
    Harness(HarnessKind),
    /// The Harnesses tab as it is, for a blocker that names no harness.
    Harnesses,
}

impl Open {
    /// The name of the part it opens, escaped, which `y` copies of a row that links to it.
    pub(crate) fn name(&self) -> Option<String> {
        match self {
            Open::Agent { reference, .. } => Some(crate::text::cell(reference)),
            Open::Identity(identity) => Some(crate::text::cell(identity)),
            Open::Part { name, .. } => Some(crate::text::cell(name)),
            Open::Harness(kind) => Some(kind.to_string()),
            Open::Harnesses => None,
        }
    }
}
