//! The keys a raw terminal sends, decoded from its bytes across reads.

use std::fmt;

use zeroize::Zeroizing;

/// A key a question acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    /// The up arrow or `k`.
    Up,
    /// The down arrow or `j`.
    Down,
    /// Space, which toggles a row of a [`Selection::Many`](pandra_ops::Selection::Many).
    Toggle,
    /// Enter, which takes what is chosen.
    Enter,
    /// `q` where it is not typed text, Ctrl-C, or Ctrl-D.
    Cancel,
    /// Escape on its own, which goes back or cancels.
    Escape,
    /// Ctrl-U, which clears a typed line.
    ClearLine,
    /// A character typed into a line, or into a list that typing narrows, `j`, `k`, `q`, and
    /// space included.
    Char(char),
    /// Backspace, where text is typed.
    Backspace,
    /// Bytes that are not UTF-8, typed into a line or a list that typing narrows.
    Invalid,
    /// Any other key, which a list ignores.
    Other,
}

/// The byte that starts an escape sequence, and the Escape key on its own.
pub(super) const ESC: u8 = 0x1b;
/// The most bytes a decoder holds before it knows the key: more than an escape sequence it reads
/// or a UTF-8 character needs.
pub(super) const MAX_SEQUENCE: usize = 16;

/// What the bytes a decoder reads are for, which decides what a printable byte means.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Mode {
    /// A list's keys: `j`, `k`, `q`, and space act.
    #[default]
    Keys,
    /// Text that narrows a list, or a yes or no: printable ASCII and every UTF-8 character
    /// outside it are characters.
    Narrowed,
    /// A typed line: every UTF-8 character and the tab are characters.
    Line,
    /// A hidden line: as a typed line, and every control byte that no key uses is a character
    /// too, kept in the value.
    Hidden,
}

/// Decodes the bytes a raw terminal sends into keys, across reads: an arrow key's or a
/// character's bytes can arrive in several reads, and an `ESC` on its own is only known to be the
/// Escape key once nothing follows it. What it holds meanwhile lies in a fixed buffer that is
/// wiped when the decoder goes, since it can be part of a hidden value.
#[derive(Default)]
pub(super) struct KeyDecoder {
    /// The bytes of a key or a character that is not complete yet.
    pending: Zeroizing<[u8; MAX_SEQUENCE]>,
    /// How many bytes of `pending` are held.
    held: usize,
    mode: Mode,
}

impl fmt::Debug for KeyDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyDecoder")
            .field("held", &self.held)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl KeyDecoder {
    /// A decoder with nothing pending that reads its bytes as `mode` says.
    pub(super) fn new(mode: Mode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// Decodes `bytes`, which continue what earlier reads left pending.
    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<Key> {
        bytes
            .iter()
            .filter_map(|&byte| self.push_byte(byte))
            .collect()
    }

    /// Decodes one byte, which continues what is pending: the key it completes, if any. Ctrl-C and
    /// Ctrl-D cancel whatever is pending, so that no sequence or character can hide them.
    pub(super) fn push_byte(&mut self, byte: u8) -> Option<Key> {
        if matches!(byte, CTRL_C | CTRL_D) {
            return Some(self.settle(Key::Cancel));
        }
        let typed = matches!(self.mode, Mode::Narrowed | Mode::Line | Mode::Hidden);
        let Some(&first) = self.pending.get(..self.held).and_then(<[u8]>::first) else {
            return match byte {
                ESC => self.hold(byte),
                0x80.. if typed => match utf8_len(byte) {
                    Some(_) => self.hold(byte),
                    None => Some(Key::Invalid),
                },
                _ => Some(self.single(byte)),
            };
        };
        if first != ESC {
            return self.continue_character(first, byte);
        }
        match (self.held, self.pending[1]) {
            (1, _) => match byte {
                b'[' | b'O' => self.hold(byte),
                // An `ESC` followed by something else is not a sequence this decoder knows, such
                // as Alt with a letter; neither byte is a key here.
                _ => Some(self.settle(Key::Other)),
            },
            // A CSI sequence's parameter and intermediate bytes, as in Delete (`ESC [3~`) or Ctrl
            // with an arrow (`ESC [1;5A`): the key is known at the final byte. A sequence longer
            // than any key's is dropped.
            (_, b'[') if (0x20..=0x3f).contains(&byte) => {
                if self.held < MAX_SEQUENCE {
                    self.hold(byte)
                } else {
                    Some(self.settle(Key::Other))
                }
            }
            (held, _) => Some(self.settle(match byte {
                b'A' if held == 2 => Key::Up,
                b'B' if held == 2 => Key::Down,
                _ => Key::Other,
            })),
        }
    }

    /// Holds `byte` as part of what is pending.
    fn hold(&mut self, byte: u8) -> Option<Key> {
        self.pending[self.held] = byte;
        self.held += 1;
        None
    }

    /// Drops what is pending, giving `key`.
    fn settle(&mut self, key: Key) -> Key {
        self.held = 0;
        key
    }

    /// Takes `byte` after the start of a UTF-8 character that began with `first`.
    fn continue_character(&mut self, first: u8, byte: u8) -> Option<Key> {
        if byte & 0xc0 != 0x80 {
            return Some(self.settle(Key::Invalid));
        }
        self.hold(byte);
        if Some(self.held) != utf8_len(first) {
            return None;
        }
        let key = std::str::from_utf8(&self.pending[..self.held])
            .ok()
            .and_then(|text| text.chars().next())
            .map_or(Key::Invalid, Key::Char);
        Some(self.settle(key))
    }

    /// The key a single byte outside an escape sequence or a character means.
    fn single(&self, byte: u8) -> Key {
        /// The tab, a character of a typed line.
        const TAB: u8 = 0x09;
        match self.mode {
            Mode::Keys => plain_key(byte),
            Mode::Line | Mode::Hidden if byte == TAB => Key::Char('\t'),
            Mode::Narrowed | Mode::Line => typed_key(byte),
            Mode::Hidden => match typed_key(byte) {
                Key::Other => Key::Char(char::from(byte)),
                key => key,
            },
        }
    }

    /// Whether the last bytes may be the start of an escape sequence, so that the next read should
    /// give up after a moment instead of waiting for a key.
    pub(super) fn holds_escape(&self) -> bool {
        self.held > 0 && self.pending[0] == ESC
    }

    /// Settles what is pending once nothing followed it in time: an `ESC` on its own is the Escape
    /// key, and the start of a longer sequence is nothing.
    pub(super) fn timeout(&mut self) -> Vec<Key> {
        let lone_escape = self.held == 1 && self.pending[0] == ESC;
        self.held = 0;
        if lone_escape {
            vec![Key::Escape]
        } else {
            Vec::new()
        }
    }
}

/// How many bytes the UTF-8 character that starts with `first` has, `None` for a byte that starts
/// none.
fn utf8_len(first: u8) -> Option<usize> {
    match first {
        0xc2..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf4 => Some(4),
        _ => None,
    }
}

/// The key a single byte outside an escape sequence means where printable characters are text:
/// only control keys act, and a byte outside ASCII is ignored.
fn typed_key(byte: u8) -> Key {
    /// Backspace, as most terminals send it, and as some others do.
    const DEL: u8 = 0x7f;
    const CTRL_H: u8 = 0x08;
    match byte {
        b' '..=b'~' => Key::Char(char::from(byte)),
        DEL | CTRL_H => Key::Backspace,
        _ => match plain_key(byte) {
            key @ (Key::Enter | Key::Cancel | Key::ClearLine) => key,
            _ => Key::Other,
        },
    }
}

/// Ctrl-C with signals from keys turned off.
const CTRL_C: u8 = 0x03;
/// Ctrl-D, the end of input on a terminal.
const CTRL_D: u8 = 0x04;

/// The key a single byte outside an escape sequence means.
fn plain_key(byte: u8) -> Key {
    /// Ctrl-U, which kills the line in a terminal's own line editing.
    const CTRL_U: u8 = 0x15;
    match byte {
        b'k' => Key::Up,
        b'j' => Key::Down,
        b' ' => Key::Toggle,
        b'\r' | b'\n' => Key::Enter,
        b'q' | CTRL_C | CTRL_D => Key::Cancel,
        CTRL_U => Key::ClearLine,
        _ => Key::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Key::{Backspace, Cancel, Char, ClearLine, Down, Enter, Escape, Other, Toggle, Up};

    #[test]
    fn keys_are_decoded_across_reads() {
        let mut decoder = KeyDecoder::new(Mode::Keys);
        assert_eq!(
            decoder.push(b"\x1b[A\x1b[B jq"),
            [Up, Down, Toggle, Down, Cancel]
        );
        assert_eq!(decoder.push(b"\x1bOA"), [Up]);
        assert_eq!(decoder.push(b"\r"), [Enter]);
        assert_eq!(decoder.push(b"\x03"), [Cancel]);

        // An arrow key split over three reads.
        assert_eq!(decoder.push(b"\x1b"), []);
        assert!(decoder.holds_escape());
        assert_eq!(decoder.push(b"["), []);
        assert_eq!(decoder.push(b"A"), [Up]);
        assert!(!decoder.holds_escape());

        // A sequence that stays incomplete is dropped, not taken for Escape: only the `ESC` of a
        // lone Escape cancels, and the `A` that comes too late is a plain key.
        assert_eq!(decoder.push(b"\x1b["), []);
        assert_eq!(decoder.timeout(), []);
        assert!(!decoder.holds_escape());
        assert_eq!(decoder.push(b"A"), [Other]);

        // Escape on its own, known once nothing follows.
        assert_eq!(decoder.push(b"\x1b"), []);
        assert_eq!(decoder.timeout(), [Escape]);
        assert!(!decoder.holds_escape());
    }

    #[test]
    fn typed_keys_are_text_in_a_narrowed_list() {
        let mut decoder = KeyDecoder::new(Mode::Narrowed);
        assert_eq!(
            decoder.push(b"jq k\x7f\x08\x1b[B\r\x03"),
            [
                Char('j'),
                Char('q'),
                Char(' '),
                Char('k'),
                Backspace,
                Backspace,
                Down,
                Enter,
                Cancel,
            ]
        );
        // Delete and Ctrl with an arrow carry parameters; none of their bytes is typed.
        assert_eq!(
            decoder.push(b"\x1b[3~a\x1b[1;5Ab"),
            [Other, Char('a'), Other, Char('b')]
        );
    }

    #[test]
    fn escape_and_clear_line_are_keys() {
        let mut decoder = KeyDecoder::new(Mode::Keys);
        assert_eq!(decoder.push(b"\x1b"), []);
        assert_eq!(decoder.timeout(), [Escape]);
        assert_eq!(decoder.push(b"\x15"), [ClearLine]);
        assert_eq!(decoder.push(b"\x1b[B"), [Down]);

        let mut decoder = KeyDecoder::new(Mode::Narrowed);
        assert_eq!(decoder.push(b"q\x15"), [Char('q'), ClearLine]);
    }

    #[test]
    fn a_character_split_across_reads_is_one_key() {
        let mut decoder = KeyDecoder::new(Mode::Line);
        assert_eq!(decoder.push(&[0xc3]), []);
        assert_eq!(decoder.push(&[0xa9]), [Char('é')]);
        assert_eq!(decoder.push(&[0xff]), [Key::Invalid]);
        assert_eq!(decoder.push(&[0x09]), [Char('\t')]);
        // Ctrl-C or Ctrl-D in the middle of a character or a sequence still cancels.
        assert_eq!(decoder.push(&[0xc3, 0x03]), [Cancel]);
        assert_eq!(decoder.push(b"\x1b[\x04"), [Cancel]);
        assert!(!decoder.holds_escape());
        // A list that typing narrows takes a character outside ASCII too, split or whole, since a
        // package's choices can hold one.
        let mut decoder = KeyDecoder::new(Mode::Narrowed);
        assert_eq!(decoder.push(&[0xc3]), []);
        assert_eq!(decoder.push(&[0xa9]), [Char('é')]);
        assert_eq!(decoder.push("ü".as_bytes()), [Char('ü')]);
        assert_eq!(decoder.push(&[0xff]), [Key::Invalid]);
    }
}
