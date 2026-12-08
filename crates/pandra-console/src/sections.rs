//! The console's seven sections, the six panels that show them, the list each section shows, and
//! the tabs the main pane shows its items in.

use pandra_ops::{Context, OpError, config_validate};

use crate::item::Tab;
use crate::screen::Screen;
use crate::screens::agents::Agents;
use crate::screens::harnesses::Harnesses;
use crate::screens::parts::{PartKind, PartsScreen};
use crate::screens::sessions::Sessions;
use crate::screens::settings::SettingsPanel;

/// A section of the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Settings,
    Sessions,
    Agents,
    Targets,
    Harnesses,
    Mcp,
    Secrets,
}

/// A panel down the left of the terminal, which shows one section, or one of its tabs' sections at
/// a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Panel {
    Settings,
    Sessions,
    Agents,
    Targets,
    Mcp,
    Secrets,
}

impl Panel {
    /// Every panel, in their order down the column and of the keys `0` to `5`.
    pub(crate) const ALL: [Panel; 6] = [
        Panel::Settings,
        Panel::Sessions,
        Panel::Agents,
        Panel::Targets,
        Panel::Mcp,
        Panel::Secrets,
    ];

    /// The sections it shows, as the tabs of its title.
    pub(crate) fn sections(self) -> &'static [Section] {
        match self {
            Panel::Settings => &[Section::Settings],
            Panel::Sessions => &[Section::Sessions],
            Panel::Agents => &[Section::Agents],
            Panel::Targets => &[Section::Targets, Section::Harnesses],
            Panel::Mcp => &[Section::Mcp],
            Panel::Secrets => &[Section::Secrets],
        }
    }

    /// The panel that shows `section`.
    pub(crate) fn of(section: Section) -> Panel {
        match section {
            Section::Settings => Panel::Settings,
            Section::Sessions => Panel::Sessions,
            Section::Agents => Panel::Agents,
            Section::Targets | Section::Harnesses => Panel::Targets,
            Section::Mcp => Panel::Mcp,
            Section::Secrets => Panel::Secrets,
        }
    }

    /// Its place in [`Panel::ALL`], which is its number.
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&panel| panel == self)
            .expect("every panel is in Panel::ALL")
    }

    /// The panel after it, the first after the last.
    pub(crate) fn next(self) -> Panel {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// The panel before it, the last before the first.
    pub(crate) fn previous(self) -> Panel {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

impl Section {
    /// Every section, the panels' tabs in their order.
    pub(crate) const ALL: [Section; 7] = [
        Section::Settings,
        Section::Sessions,
        Section::Agents,
        Section::Targets,
        Section::Harnesses,
        Section::Mcp,
        Section::Secrets,
    ];

    /// Its place in [`Section::ALL`].
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&each| each == self)
            .expect("every section is in Section::ALL")
    }

    /// Its name in its panel's title.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Section::Agents => "Agents",
            Section::Targets => "Targets",
            Section::Mcp => "MCP configurations",
            Section::Secrets => "Secrets",
            Section::Harnesses => "Harnesses",
            Section::Sessions => "Sessions",
            Section::Settings => "Settings",
        }
    }

    /// The section of `kind`'s parts.
    pub(crate) fn of(kind: PartKind) -> Section {
        match kind {
            PartKind::Target => Section::Targets,
            PartKind::Mcp => Section::Mcp,
            PartKind::Secret => Section::Secrets,
        }
    }

    /// The tabs the main pane shows its items in, the first shown first.
    pub(crate) fn tabs(self) -> &'static [Tab] {
        match self {
            Section::Agents => &[Tab::Agent],
            Section::Sessions => &[Tab::Details, Tab::Log],
            Section::Settings => &[Tab::Defaults],
            _ => &[Tab::Details],
        }
    }

    /// Its panel's list.
    pub(crate) fn panel(self) -> Box<dyn Screen> {
        match self {
            Section::Agents => Box::new(Agents::new()),
            Section::Targets => Box::new(PartsScreen::new(PartKind::Target)),
            Section::Mcp => Box::new(PartsScreen::new(PartKind::Mcp)),
            Section::Secrets => Box::new(PartsScreen::new(PartKind::Secret)),
            Section::Harnesses => Box::new(Harnesses::new()),
            Section::Sessions => Box::new(Sessions::new()),
            Section::Settings => Box::new(SettingsPanel::new()),
        }
    }
}

/// Refuses a configuration file that cannot be used, so that a view whose listing does not read
/// it shows the file's problems as every other view does.
pub(crate) fn usable(cx: &Context) -> Result<(), OpError> {
    match cx.config_path() {
        Some(_) => config_validate(cx).map(drop),
        // With `--no-config` there is no file to refuse.
        None => Ok(()),
    }
}
