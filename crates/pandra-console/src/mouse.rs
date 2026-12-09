//! The mouse: a press of the left button selects what is under the pointer, and a press on what
//! the focused panel or a pop-up has selected acts as Enter does, as lazygit's list controller
//! treats a click on the selected line; the wheel moves what is under the pointer, as lazydocker's
//! wheel bindings scroll the view they are over. Each hit is a [`Rect::contains`] of the point in
//! the areas the last frame drew.

#[cfg(test)]
mod tests;

use std::ops::Range;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use crate::app::{App, Outcome};
use crate::frame;
use crate::panes::Focus;
use crate::sections::Panel;

/// Whether the console reads the mouse, as `console.mouse` sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mouse {
    On,
    Off,
}

/// What a press did in what it landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Click {
    /// It landed on no row.
    Missed,
    /// It selected a row.
    Selected,
    /// It landed on the row already selected, which is Enter.
    OnSelected,
    /// It landed on the main pane's selected row, which a click opens, such as an agent's cut
    /// instructions: Enter there, where a click on another selected row only selects it.
    Opens,
}

/// Which way the wheel turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wheel {
    Up,
    Down,
}

impl Wheel {
    /// The arrow key that moves the same way.
    pub(crate) fn key(self) -> KeyEvent {
        let code = match self {
            Wheel::Up => KeyCode::Up,
            Wheel::Down => KeyCode::Down,
        };
        KeyEvent::new(code, KeyModifiers::NONE)
    }
}

/// Where the last frame drew what a press can land on: each panel's and the main pane's outer
/// area and the area inside its border, the columns of each panel's and the main pane's tabs in
/// its title, and the pop-up's outer and inner area.
#[derive(Debug, Clone, Default)]
pub(crate) struct Areas {
    /// In [`Panel::ALL`]'s order, as `panel_tabs`.
    pub(crate) panels: [(Rect, Rect); 6],
    pub(crate) panel_tabs: [Vec<Range<u16>>; 6],
    pub(crate) main: (Rect, Rect),
    pub(crate) tabs: Vec<Range<u16>>,
    pub(crate) popup: Option<(Rect, Rect)>,
}

/// Enter, which a press on what is selected stands for.
fn enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

impl App {
    /// Takes a mouse event; returns what the console does after it, such as the handoff of the
    /// key a press on a selected row stands for, or `None` when it changed nothing, which draws no
    /// frame. It does nothing while the mouse is off or the terminal is too small for the
    /// console, since a terminal can still send one.
    pub(crate) fn mouse(&mut self, event: MouseEvent) -> Option<Outcome> {
        if self.mouse_setting() == Mouse::Off || !frame::fits(self.last_size()) {
            return None;
        }
        let point = Position::new(event.column, event.row);
        match event.kind {
            // A press after an event that changed the console since the last frame could land on
            // a row that frame did not draw there, so it is not taken.
            MouseEventKind::Down(MouseButton::Left) => {
                if self.unseen() {
                    return None;
                }
                // A press that changes nothing draws no frame, so it leaves the next press taken.
                let pressed = self.press(point);
                if pressed.is_some() {
                    self.mark_unseen();
                }
                pressed
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let wheel = if event.kind == MouseEventKind::ScrollUp {
                    Wheel::Up
                } else {
                    Wheel::Down
                };
                let turned = self.turn(point, wheel);
                if turned {
                    self.mark_unseen();
                }
                turned.then_some(Outcome::Continue)
            }
            _ => None,
        }
    }

    /// A press of the left button at `point`.
    fn press(&mut self, point: Position) -> Option<Outcome> {
        let areas = self.areas();
        if self.popup_open() {
            // A press outside a pop-up does nothing.
            let (_, inner) = areas.popup.filter(|(outer, _)| outer.contains(point))?;
            // The operations' questions show over the pop-up that asked them; between two
            // questions, none takes a press.
            let click = match self.questions_open() {
                Some(questions) => questions.click(point),
                None => self.stack.last_mut().map_or(Click::Missed, |top| {
                    top.screen.click(inner, point.x, point.y)
                }),
            };
            return Some(if click == Click::OnSelected {
                self.key(enter())
            } else {
                Outcome::Continue
            });
        }
        for ((panel, (outer, inner)), tabs) in Panel::ALL
            .into_iter()
            .zip(areas.panels)
            .zip(&areas.panel_tabs)
        {
            if !outer.contains(point) {
                continue;
            }
            // A press on a tab in the title shows it, as lazygit's `onViewTabClick`.
            if point.y == outer.y
                && let Some(tab) = tabs.iter().position(|tab| tab.contains(&point.x))
            {
                self.panes.show_panel_tab(panel.sections()[tab]);
                self.settle_panes();
                return Some(Outcome::Continue);
            }
            let section = self.panes.shown(panel);
            let focused = self.panes.focus() == Focus::Panel(section);
            if !focused {
                self.panes.focus_panel(section);
            }
            self.panes.release();
            let click = self
                .panes
                .panel_mut(section)
                .screen
                .click(inner, point.x, point.y);
            self.settle_panes();
            return Some(if focused && click == Click::OnSelected {
                self.key(enter())
            } else {
                Outcome::Continue
            });
        }
        let (outer, inner) = areas.main;
        if !outer.contains(point) {
            return None;
        }
        let mut click = None;
        if point.y == outer.y
            && let Some(tab) = areas.tabs.iter().position(|tab| tab.contains(&point.x))
        {
            self.panes.show_tab(tab);
        } else {
            self.panes.focus_main();
            click = self
                .panes
                .main_mut()
                .map(|main| main.screen.click(inner, point.x, point.y));
        }
        self.settle_panes();
        Some(if click == Some(Click::Opens) {
            self.key(enter())
        } else {
            Outcome::Continue
        })
    }

    /// The wheel turned `wheel` at `point`: what is under it moves, a panel taking the focus first.
    fn turn(&mut self, point: Position, wheel: Wheel) -> bool {
        let areas = self.areas();
        if self.popup_open() {
            if !areas.popup.is_some_and(|(outer, _)| outer.contains(point)) {
                return false;
            }
            match self.questions_open() {
                Some(questions) => {
                    // An arrow never answers a question.
                    let _ = questions.handle(wheel.key());
                }
                None => {
                    if let (Some(top), Some((_, inner))) = (self.stack.last_mut(), areas.popup) {
                        top.screen.wheel_at(inner, point.x, point.y, wheel);
                    }
                }
            }
            return true;
        }
        if let Some(section) = Panel::ALL
            .into_iter()
            .zip(areas.panels)
            .find_map(|(panel, (outer, _))| outer.contains(point).then(|| self.panes.shown(panel)))
        {
            if self.panes.focus() != Focus::Panel(section) {
                self.panes.focus_panel(section);
            }
            self.panes.release();
            self.panes.panel_mut(section).screen.wheel(wheel);
        } else if areas.main.0.contains(point) {
            if let Some(main) = self.panes.main_mut() {
                main.screen.wheel(wheel);
            }
        } else {
            return false;
        }
        self.settle_panes();
        true
    }
}
