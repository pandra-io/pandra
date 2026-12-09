//! The keys that page what scrolls: `PageDown` and `PageUp`, and Ctrl-F, Ctrl-B, Ctrl-D, and
//! Ctrl-U as less, vim, and lazygit's main view take them.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A move that a paging key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Paging {
    Down(Amount),
    Up(Amount),
}

/// How far a paging key moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Amount {
    Page,
    Half,
}

impl Amount {
    /// The rows it moves in a view of `page` rows, at least one.
    pub(crate) fn rows(self, page: usize) -> usize {
        match self {
            Self::Page => page,
            Self::Half => page / 2,
        }
        .max(1)
    }
}

/// The move `key` asks for, if it is a paging key.
pub(crate) fn paging(key: KeyEvent) -> Option<Paging> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::PageDown => Some(Paging::Down(Amount::Page)),
        KeyCode::PageUp => Some(Paging::Up(Amount::Page)),
        KeyCode::Char('f') if control => Some(Paging::Down(Amount::Page)),
        KeyCode::Char('b') if control => Some(Paging::Up(Amount::Page)),
        KeyCode::Char('d') if control => Some(Paging::Down(Amount::Half)),
        KeyCode::Char('u') if control => Some(Paging::Up(Amount::Half)),
        _ => None,
    }
}
