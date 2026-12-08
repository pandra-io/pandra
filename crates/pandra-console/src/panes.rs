//! The six panels and the section each shows, which of them has the focus, the main pane that
//! shows the selected item in tabs, and the jumps that Escape goes back through, as lazydocker
//! keeps its side panels and main panel (`pkg/gui/panels/side_list_panel.go`) and a tab per panel
//! (`pkg/gui/panels/context_state.go`), and lazygit a window's tabs (`gui.sidePanels`).

#[cfg(test)]
mod tests;

use pandra_protocol::HarnessKind;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::frame::Back;
use crate::item::{HarnessRow, Item, ItemId, Known, Open, Tab};
use crate::jobs::ScreenId;
use crate::layout::{ScreenMode, View};
use crate::screen::Screen;
use crate::screens::agent::Focus as TreeFocus;
use crate::screens::parts::Opener;
use crate::sections::{Panel, Section};
use crate::text::cell;

/// Which way `[` and `]` move through a panel's or the main pane's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Previous,
    Next,
}

impl Step {
    /// The index after or before `at` among `count`, wrapping.
    fn from(self, at: usize, count: usize) -> usize {
        match self {
            Step::Previous => (at + count - 1) % count,
            Step::Next => (at + 1) % count,
        }
    }
}

/// What has the focus outside a pop-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Panel(Section),
    Main,
}

/// A screen of the panes, with the number its loads are kept under.
pub(crate) struct Pane {
    pub(crate) id: ScreenId,
    pub(crate) screen: Box<dyn Screen>,
}

impl Pane {
    pub(crate) fn new(screen: Box<dyn Screen>) -> Self {
        Self {
            id: ScreenId::next(),
            screen,
        }
    }
}

/// The view the main pane shows, and the item and tab it shows.
struct Main {
    pane: Pane,
    section: Section,
    item: ItemId,
    tab: Tab,
}

/// Where Escape on a panel goes back to: the main pane as it was when Enter opened a part in its
/// own panel, kept whole, so its selected row and what it read stay.
struct Jump {
    main: Main,
    /// The title of the item it came from, which the bottom line names.
    title: String,
    /// The part it opened, which gets `opener` while it is the one selected.
    target: (Section, ItemId),
    opener: Option<Opener>,
}

/// Where a screen is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Panel(Section),
    Main,
    Popup,
}

/// The panels, the main pane, and the focus.
pub(crate) struct Panes {
    /// One list per section, in [`Section::ALL`]'s order.
    panels: Vec<Pane>,
    /// The section each panel shows, in [`Panel::ALL`]'s order: the tab of its title it showed
    /// last.
    shown: [Section; 6],
    /// The tab each section shows, by its index among the section's tabs, in [`Section::ALL`]'s
    /// order.
    tabs: [usize; 7],
    focus: Focus,
    /// The panel the main pane follows: the one with the focus, or the one that had it last.
    followed: Section,
    main: Option<Main>,
    jumps: Vec<Jump>,
    /// An item to select once its panel's next load arrives, since the panel has no such row yet;
    /// the main pane shows it until the panel selects it or a key moves the panel's selection.
    pending: Option<(Section, ItemId)>,
    /// Whether a link opened the item `pending` waits for, so that the main pane takes the focus
    /// once the panel selects it.
    pending_link: bool,
    /// What the panels' last loads read that the views show.
    known: Known,
    /// The screens to read now, and those whose loads are dropped, for the console to act on.
    stale: Vec<ScreenId>,
    forgotten: Vec<ScreenId>,
}

/// Escape, which a table takes to clear a kept filter.
fn escape() -> KeyEvent {
    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
}

impl Panes {
    /// The panes of `panels`, one per section in [`Section::ALL`]'s order, the focus on Agents;
    /// every section's list is read at once.
    pub(crate) fn new(panels: Vec<Box<dyn Screen>>) -> Self {
        let panels: Vec<Pane> = panels.into_iter().map(Pane::new).collect();
        let stale = panels.iter().map(|pane| pane.id).collect();
        Self {
            panels,
            shown: Panel::ALL.map(|panel| panel.sections()[0]),
            tabs: [0; 7],
            focus: Focus::Panel(Section::Agents),
            followed: Section::Agents,
            main: None,
            jumps: Vec::new(),
            pending: None,
            pending_link: false,
            known: Known::default(),
            stale,
            forgotten: Vec::new(),
        }
    }

    pub(crate) fn focus(&self) -> Focus {
        self.focus
    }

    pub(crate) fn followed(&self) -> Section {
        self.followed
    }

    /// What the arrangement of the panes in `mode` depends on: the followed section, whether the
    /// main pane has the focus, and the rows of the section each panel shows.
    pub(crate) fn view(&self, mode: ScreenMode) -> View {
        View {
            followed: self.followed,
            main_focused: self.focus == Focus::Main,
            // The most rows among a panel's tabs, so that changing the tab moves no border.
            rows: Panel::ALL.map(|panel| {
                panel
                    .sections()
                    .iter()
                    .map(|&section| self.panel(section).screen.rows())
                    .max()
                    .unwrap_or(1)
            }),
            mode,
        }
    }

    /// The section `panel` shows.
    pub(crate) fn shown(&self, panel: Panel) -> Section {
        self.shown[panel.index()]
    }

    /// What the panels' last loads read.
    pub(crate) fn known(&self) -> &Known {
        &self.known
    }

    /// The agent the followed panel's item is, or is opened for: its reference, for an agent's
    /// row, and the opener's, for a part a jump from an agent's tree opened.
    pub(crate) fn agent_shown(&self) -> Option<String> {
        match self.panel(self.followed).screen.item()? {
            Item::Agent { reference, .. } => Some(reference),
            item @ Item::Part { .. } => self
                .jumps
                .last()
                .filter(|jump| jump.target == (self.followed, item.id()))
                .and_then(|jump| jump.opener.as_ref())
                .map(|opener| opener.reference.clone()),
            _ => None,
        }
    }

    /// Where Escape goes from where the focus is: to the latest jump's row, or from the main pane
    /// to its panel.
    pub(crate) fn back_to(&self) -> Back<'_> {
        match (self.jumps.last(), self.focus) {
            (Some(jump), _) => Back::To(&jump.title),
            (None, Focus::Main) => Back::ToPanel(self.followed.name()),
            (None, Focus::Panel(_)) => Back::No,
        }
    }

    /// Where ← goes up to from the main pane, when Escape goes elsewhere: the followed panel's
    /// name while the trail holds a jump.
    pub(crate) fn up_to(&self) -> Option<&'static str> {
        (self.focus == Focus::Main && !self.jumps.is_empty()).then(|| self.followed.name())
    }

    pub(crate) fn panel(&self, section: Section) -> &Pane {
        &self.panels[section.index()]
    }

    pub(crate) fn panel_mut(&mut self, section: Section) -> &mut Pane {
        &mut self.panels[section.index()]
    }

    /// The main pane's view.
    pub(crate) fn main(&self) -> Option<&Pane> {
        self.main.as_ref().map(|main| &main.pane)
    }

    pub(crate) fn main_mut(&mut self) -> Option<&mut Pane> {
        self.main.as_mut().map(|main| &mut main.pane)
    }

    /// The tabs of the followed panel and the index of the one shown.
    pub(crate) fn tabs(&self) -> (&'static [Tab], usize) {
        (self.followed.tabs(), self.tabs[self.followed.index()])
    }

    /// What has the focus: the focused panel or the main pane's view.
    pub(crate) fn focused(&self) -> Option<&Pane> {
        match self.focus {
            Focus::Panel(section) => Some(self.panel(section)),
            Focus::Main => self.main(),
        }
    }

    pub(crate) fn focused_mut(&mut self) -> Option<&mut Pane> {
        match self.focus {
            Focus::Panel(section) => Some(self.panel_mut(section)),
            Focus::Main => self.main_mut(),
        }
    }

    /// Whether the main pane shows the item the panel it follows has selected, so a key the view
    /// does not take is that item's on the panel.
    pub(crate) fn shows_the_selection(&self) -> bool {
        let selected = self
            .panel(self.followed)
            .screen
            .item()
            .map(|item| item.id());
        self.main.as_ref().is_some_and(|main| {
            main.section == self.followed && Some(&main.item) == selected.as_ref()
        })
    }

    /// Where the screen `id` is, among the panels and the main pane.
    pub(crate) fn place(&self, id: ScreenId) -> Option<Place> {
        if self.main().is_some_and(|main| main.id == id) {
            return Some(Place::Main);
        }
        Section::ALL
            .into_iter()
            .find(|&section| self.panel(section).id == id)
            .map(Place::Panel)
    }

    /// The screen `id`, among the panels and the main pane.
    pub(crate) fn screen_mut(&mut self, id: ScreenId) -> Option<&mut Pane> {
        match self.place(id)? {
            Place::Main => self.main_mut(),
            Place::Panel(section) => Some(self.panel_mut(section)),
            Place::Popup => None,
        }
    }

    /// Every screen of the panes: the panels, then the main pane's view.
    pub(crate) fn every(&mut self) -> impl Iterator<Item = &mut Pane> {
        self.panels
            .iter_mut()
            .chain(self.main.as_mut().map(|main| &mut main.pane))
    }

    /// What every 2 seconds reads: the panel the main pane follows, the main pane, and Sessions,
    /// whose states change while the user looks elsewhere.
    pub(crate) fn due(&self) -> Vec<ScreenId> {
        let mut due = vec![self.panel(self.followed).id];
        due.extend(self.main().map(|main| main.id));
        let sessions = self.panel(Section::Sessions).id;
        if !due.contains(&sessions) {
            due.push(sessions);
        }
        due
    }

    /// Takes the screens to read now and those whose loads are dropped.
    pub(crate) fn take_changes(&mut self) -> (Vec<ScreenId>, Vec<ScreenId>) {
        (
            std::mem::take(&mut self.stale),
            std::mem::take(&mut self.forgotten),
        )
    }

    /// Focuses the panel of `section` showing `section`'s tab, by its number, Tab or Shift-Tab, an
    /// arrow, or a press on the panel, which clears the jumps; a section that did not have the focus
    /// is read again, and the one that had it loses its filter.
    pub(crate) fn focus_panel(&mut self, section: Section) {
        self.jumps.clear();
        self.show_panel_tab(section);
    }

    /// Focuses the panel of `section` showing `section`'s tab and keeps the jumps, as `[`, `]`,
    /// and a press on a panel's tab switch its tabs, so Escape still goes back.
    pub(crate) fn show_panel_tab(&mut self, section: Section) {
        self.pending = None;
        self.move_to(section);
        self.focus = Focus::Panel(section);
        self.sync();
    }

    /// Makes `section` the followed one and the tab its panel shows, reading it when it was not
    /// followed, and clearing the filter of the section the focus leaves.
    fn move_to(&mut self, section: Section) {
        self.shown[Panel::of(section).index()] = section;
        if section == self.followed {
            return;
        }
        let left = self.panel_mut(self.followed);
        if left.screen.filter().is_some() {
            // Escape clears a kept filter.
            let _ = left.screen.handle(escape());
        }
        self.followed = section;
        let id = self.panel(section).id;
        self.stale.push(id);
    }

    /// Lets the main pane follow the panel's selection again, as a key that moves it does.
    pub(crate) fn release(&mut self) {
        self.pending = None;
    }

    /// Closes the main pane's view and those the jumps keep, as the console closes, so a stream
    /// waiting to send to one of them ends instead of holding its thread past the close.
    pub(crate) fn close_views(&mut self) {
        let views = self
            .main
            .take()
            .into_iter()
            .chain(self.jumps.drain(..).map(|jump| jump.main));
        for main in views {
            self.forgotten.push(main.pane.id);
        }
    }

    /// Focuses the main pane, when it shows a view.
    pub(crate) fn focus_main(&mut self) {
        if self.main.is_some() {
            self.focus = Focus::Main;
        }
    }

    /// ← in the main pane: up to the panel of the item it shows, keeping the jumps.
    pub(crate) fn up(&mut self) {
        if self.focus == Focus::Main {
            self.focus = Focus::Panel(self.followed);
        }
    }

    /// Escape outside a pop-up and a filter: to the latest jump's row, from a panel or the main
    /// pane, and with no jump from the main pane to its panel; returns whether it went anywhere.
    pub(crate) fn back(&mut self) -> bool {
        // The trail first, from the main pane too, as lazygit's `ContextMgr.Pop` returns through
        // its stack; with none, the main pane gives the focus back to its panel.
        let Some(jump) = self.jumps.pop() else {
            if self.focus == Focus::Main {
                self.focus = Focus::Panel(self.followed);
                return true;
            }
            return false;
        };
        if let Some(main) = self.main.take() {
            self.forgotten.push(main.pane.id);
        }
        let Jump { main, .. } = jump;
        let section = main.section;
        self.move_to(section);
        self.tabs[section.index()] = section
            .tabs()
            .iter()
            .position(|&tab| tab == main.tab)
            .unwrap_or_default();
        self.select(section, &main.item);
        self.stale.push(main.pane.id);
        self.main = Some(main);
        self.focus = Focus::Main;
        true
    }

    /// Shows the tab before or after the current one, wrapping: the focused panel's own tab, for a
    /// panel that has tabs, else the main pane's, as lazygit's `[` and `]` switch the focused
    /// window's tabs and lazydocker's the main panel's.
    pub(crate) fn switch_tab(&mut self, step: Step) {
        if let Focus::Panel(section) = self.focus {
            let sections = Panel::of(section).sections();
            if sections.len() > 1 {
                let at = sections
                    .iter()
                    .position(|&each| each == section)
                    .unwrap_or_default();
                self.show_panel_tab(sections[step.from(at, sections.len())]);
                return;
            }
        }
        let count = self.followed.tabs().len();
        let at = &mut self.tabs[self.followed.index()];
        *at = step.from(*at, count);
        self.sync();
    }

    /// Shows the main pane's tab at `index`, as a press on it does.
    pub(crate) fn show_tab(&mut self, index: usize) {
        if index < self.followed.tabs().len() {
            self.tabs[self.followed.index()] = index;
            self.sync();
        }
    }

    /// Opens what `open` names in its own panel. From the main pane it is a link: the main pane as
    /// it was is kept as a jump, which Escape goes back to, and the focus goes to the main pane on
    /// the item opened when its panel lists it. From a pop-up, no jump is kept, the earlier ones are cleared, and the focus
    /// stays on the panel.
    pub(crate) fn open(&mut self, open: Open, from: Place) {
        // An identity is selected through its selector, and the row it selects is then shown.
        let mut id = None;
        let (item, opener, focus) = match open {
            Open::Identity(identity) => {
                id = Some(ItemId::Identity(identity.clone()));
                let title = cell(&identity);
                (
                    Item::Agent {
                        reference: identity,
                        title,
                        mark: String::new(),
                    },
                    None,
                    None,
                )
            }
            Open::Agent { reference, focus } => {
                let title = cell(&reference);
                let mark = String::new();
                (
                    Item::Agent {
                        reference,
                        title,
                        mark,
                    },
                    None,
                    focus,
                )
            }
            Open::Part { kind, name, opener } => (Item::Part { kind, name }, opener, None),
            Open::Harness(kind) => {
                let Some(row) = self.harness_row(kind) else {
                    self.open_panel(Section::Harnesses, from);
                    return;
                };
                (Item::Harness(row), None, None)
            }
            Open::Harnesses => {
                self.open_panel(Section::Harnesses, from);
                return;
            }
        };
        let section = section_of(&item);
        let id = id.unwrap_or_else(|| item.id());
        self.keep_jump(from, (section, id.clone()), opener.clone());
        self.move_to(section);
        self.focus = Focus::Panel(section);
        self.tabs[section.index()] = 0;
        // The part is selected however the panel is filtered.
        let panel = self.panel_mut(section);
        if panel.screen.filter().is_some() {
            let _ = panel.screen.handle(escape());
        }
        self.select(section, &id);
        self.pending_link = from == Place::Main && self.pending.is_some();
        // The panel's own row, once it is selected, such as the local project's for its directory.
        let item = match &self.pending {
            None => self.panel(section).screen.item().unwrap_or(item),
            Some(_) => item,
        };
        self.show(section, &item, opener, focus);
        // A link focuses its main pane once its row is selected, so that ← goes up to that row; a
        // row the panel's next load brings takes it then, and a part the panel does not list keeps
        // the focus on the panel.
        if from == Place::Main && self.pending.is_none() {
            self.focus = Focus::Main;
        }
    }

    /// Focuses the panel `section` as it is, for an [`Open`] that names no row of it.
    fn open_panel(&mut self, section: Section, from: Place) {
        if from != Place::Main {
            self.jumps.clear();
        }
        self.move_to(section);
        self.focus = Focus::Panel(section);
        self.sync();
    }

    /// Keeps the main pane as a jump when `from` is the main pane, else clears the jumps.
    fn keep_jump(&mut self, from: Place, target: (Section, ItemId), opener: Option<Opener>) {
        if from != Place::Main {
            self.jumps.clear();
            return;
        }
        if let Some(main) = self.main.take() {
            // Its loads are dropped; it is read again when Escape comes back to it.
            self.forgotten.push(main.pane.id);
            let title = self
                .panel(main.section)
                .screen
                .item()
                .map_or_default(|item| item.title());
            self.jumps.push(Jump {
                main,
                title,
                target,
                opener,
            });
        }
    }

    /// Selects `id` in the panel `section`, or once its next load arrives.
    fn select(&mut self, section: Section, id: &ItemId) {
        self.pending_link = false;
        self.pending = if self.panel_mut(section).screen.select_item(id) {
            None
        } else {
            Some((section, id.clone()))
        };
    }

    /// The Harnesses tab's row of `kind` that runs use, else its first row of this machine, such
    /// as its `not installed` row; never another platform's, which runs here never use.
    fn harness_row(&self, kind: HarnessKind) -> Option<HarnessRow> {
        let mut here = self
            .known
            .harnesses
            .iter()
            .filter(|row| row.kind == kind && row.platform().is_none());
        here.clone()
            .find(|row| row.in_use())
            .or_else(|| here.next())
            .cloned()
    }

    /// Learns that a load of the panel `section` arrived: an item waiting for it is selected, the
    /// main pane follows the selection, and the main pane learns what the panel read.
    pub(crate) fn loaded(&mut self, section: Section) {
        // A row just selected for what was waiting is not selected again by the main pane's item,
        // which names what was asked for, such as an identity, rather than the row chosen for it.
        let waited = self.pending.is_some();
        if let Some((waiting, id)) = self.pending.take() {
            let selected = waiting == section && self.panel_mut(section).screen.select_item(&id);
            if !selected {
                // A part the panel does not list, such as a project's directory, stays shown.
                self.pending = Some((waiting, id));
            } else if self.pending_link && self.focus == Focus::Panel(section) {
                self.focus = Focus::Main;
            }
        }
        // The item the main pane shows stays selected however the rows moved, as when a session
        // updated elsewhere sorts first.
        if !waited
            && let Some(main) = &self.main
            && main.section == section
            && section == self.followed
        {
            let item = main.item.clone();
            let _ = self.panel_mut(section).screen.select_item(&item);
        }
        let mut known = std::mem::take(&mut self.known);
        self.panel(section).screen.known(&mut known);
        if let Some(main) = &mut self.main {
            main.pane.screen.learn(&known);
        }
        self.known = known;
        self.sync();
    }

    /// Has the main pane show the selected item of the followed panel in its tab: a view is
    /// opened when the item or the tab changed, and told when the same item's row changed.
    pub(crate) fn sync(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(section, _)| *section == self.followed)
        {
            return;
        }
        let section = self.followed;
        let item = self.panel(section).screen.item();
        let tab = section.tabs()[self.tabs[section.index()]];
        let Some(item) = item else {
            if let Some(main) = self.main.take() {
                self.forgotten.push(main.pane.id);
            }
            if self.focus == Focus::Main {
                self.focus = Focus::Panel(section);
            }
            return;
        };
        let id = item.id();
        if let Some(main) = &mut self.main
            && main.section == section
            && main.item == id
            && main.tab == tab
        {
            if main.pane.screen.refreshed(&item) {
                self.stale.push(main.pane.id);
            }
            return;
        }
        // The opener is given while the jump's part is the one selected.
        let opener = self
            .jumps
            .last()
            .filter(|jump| jump.target == (section, id.clone()))
            .and_then(|jump| jump.opener.clone());
        self.show(section, &item, opener, None);
    }

    /// Opens the view of `item` in the followed panel's tab, in place of the main pane's.
    fn show(
        &mut self,
        section: Section,
        item: &Item,
        opener: Option<Opener>,
        focus: Option<TreeFocus>,
    ) {
        let tab = section.tabs()[self.tabs[section.index()]];
        if let Some(main) = self.main.take() {
            self.forgotten.push(main.pane.id);
        }
        let mut pane = Pane::new(item.view(tab, opener, focus));
        pane.screen.learn(&self.known);
        self.stale.push(pane.id);
        self.main = Some(Main {
            pane,
            section,
            item: item.id(),
            tab,
        });
    }
}

/// The section whose panel lists `item`.
fn section_of(item: &Item) -> Section {
    match item {
        Item::Agent { .. } | Item::Error { .. } => Section::Agents,
        Item::Part { kind, .. } => Section::of(*kind),
        Item::Harness(_) => Section::Harnesses,
        Item::Session(_) => Section::Sessions,
        Item::Settings(_) => Section::Settings,
    }
}
