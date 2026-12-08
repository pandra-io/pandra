//! The server side of RFC 6455 for a client attached to a harness's server: the handshake's
//! answer, the client's frames assembled into messages, and the server's messages as frames.
//! Nothing here does I/O, so the run's tasks own the socket.
//!
//! Shortcut: pings and closes get no answer and are dropped, since the attached client sends no
//! pings and ends the connection right after its close frame (the design's harnesses page); both
//! are answered once a client needs it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};

/// The most bytes of a handshake's request head, its blank line included.
pub(crate) const MAX_HEAD: usize = 8 * 1024;

/// What RFC 6455 (section 4.2.2) appends to the client's key before hashing it.
const KEY_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The longest payload of a control frame (RFC 6455 section 5.5).
const MAX_CONTROL: usize = 125;

/// The bit of a frame's first byte that ends a message.
const FIN: u8 = 0x80;
/// The bits of a frame's first byte that an extension would define.
const RESERVED: u8 = 0x70;
/// The bit of a frame's second byte that says a mask follows the length.
const MASKED: u8 = 0x80;

const CONTINUATION: u8 = 0x0;
const TEXT: u8 = 0x1;
const BINARY: u8 = 0x2;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xA;
/// The opcode's bits of a frame's first byte.
const OPCODE: u8 = 0x0F;
/// The length's bits of a frame's second byte.
const LENGTH: u8 = 0x7F;
/// The length that says a 16-bit length follows.
const LENGTH_16: u8 = 126;
/// The length that says a 64-bit length follows.
const LENGTH_64: u8 = 127;
/// The longest header of a server's frame: two bytes and a 64-bit length.
const MAX_SERVER_HEADER: usize = 10;

/// Why a request is not a WebSocket handshake Pandra answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HandshakeError {
    #[error("the request head is longer than {MAX_HEAD} bytes")]
    TooLong,
    #[error("the request is not an HTTP/1.1 GET")]
    NotGet,
    #[error("the request does not ask for a WebSocket")]
    NotUpgrade,
    #[error("the request does not ask for WebSocket version 13")]
    Version,
    #[error("the request has no WebSocket key")]
    NoKey,
}

/// Why a client's frames break the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FrameError {
    #[error("a frame from the client is not masked")]
    Unmasked,
    #[error("a frame sets a reserved bit")]
    Reserved,
    #[error("a frame is binary")]
    Binary,
    #[error("a frame has the undefined opcode {0:#x}")]
    Opcode(u8),
    #[error("a control frame is fragmented or longer than 125 bytes")]
    Control,
    #[error("a continuation frame continues no message")]
    NoMessage,
    #[error("a message starts before the previous one ended")]
    Interleaved,
    #[error("a message is longer than {0} bytes")]
    TooLong(usize),
}

/// The length of the request head at the start of `buffer`, its blank line included, once the
/// whole head is there; the bytes after it are the client's first frames.
///
/// # Errors
///
/// [`HandshakeError::TooLong`] once `buffer` holds [`MAX_HEAD`] bytes and no head ends in them.
pub(crate) fn head_len(buffer: &[u8]) -> Result<Option<usize>, HandshakeError> {
    let searched = &buffer[..buffer.len().min(MAX_HEAD)];
    match searched.windows(4).position(|window| window == b"\r\n\r\n") {
        Some(start) => Ok(Some(start + 4)),
        None if buffer.len() >= MAX_HEAD => Err(HandshakeError::TooLong),
        None => Ok(None),
    }
}

/// The `101 Switching Protocols` answer to the request head `head`. Neither extensions nor
/// a client's own headers, such as a compression offer, are answered, so the connection carries
/// plain frames.
///
/// # Errors
///
/// A [`HandshakeError`] naming the first part of the request that is not a WebSocket handshake.
pub(crate) fn handshake(head: &[u8]) -> Result<Vec<u8>, HandshakeError> {
    let head = String::from_utf8_lossy(head);
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or_default();
    let mut parts = request.split(' ');
    let is_get = parts.next() == Some("GET")
        && parts.next().is_some_and(|path| !path.is_empty())
        && parts.next() == Some("HTTP/1.1")
        && parts.next().is_none();
    if !is_get {
        return Err(HandshakeError::NotGet);
    }
    let headers: Vec<(&str, &str)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim(), value.trim()))
        .collect();
    let header = |wanted: &str| {
        headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| *value)
    };
    let upgrade = header("upgrade").is_some_and(|value| {
        value
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("websocket"))
    });
    if !upgrade {
        return Err(HandshakeError::NotUpgrade);
    }
    if header("sec-websocket-version") != Some("13") {
        return Err(HandshakeError::Version);
    }
    let key = header("sec-websocket-key")
        .filter(|key| !key.is_empty())
        .ok_or(HandshakeError::NoKey)?;
    let hash = digest(
        &SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{KEY_GUID}").as_bytes(),
    );
    let accept = STANDARD.encode(hash.as_ref());
    Ok(format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )
    .into_bytes())
}

/// The client's frames, read as they arrive in any pieces, assembled into messages of at most
/// a bound. A frame's length is checked when its header is in, so a frame or a message over the
/// bound is refused before its payload is held.
#[derive(Debug)]
pub(crate) struct FrameReader {
    max_message: usize,
    /// Bytes that do not make a whole frame yet.
    pending: Vec<u8>,
    /// The fragments of a text message whose last frame has not come yet.
    message: Option<Vec<u8>>,
}

/// A frame's header, read from its first bytes.
struct Header {
    fin: bool,
    opcode: u8,
    /// Where the payload starts.
    start: usize,
    len: usize,
    mask: [u8; 4],
}

impl FrameReader {
    /// A reader of messages of at most `max_message` bytes.
    pub(crate) fn new(max_message: usize) -> Self {
        Self {
            max_message,
            pending: Vec::new(),
            message: None,
        }
    }

    /// Takes the next bytes from the client and returns the text messages they complete, in
    /// order; control frames are dropped.
    ///
    /// # Errors
    ///
    /// A [`FrameError`] for the first frame that breaks the protocol or the bound; the reader is
    /// not used after one, since the connection ends.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, FrameError> {
        self.pending.extend_from_slice(bytes);
        let mut messages = Vec::new();
        let mut used = 0;
        while let Some(header) = self.header(&self.pending[used..])? {
            let end = header.start + header.len;
            let Some(frame) = self.pending.get(used..used + end) else {
                break;
            };
            let mut payload = frame[header.start..].to_vec();
            unmask(&mut payload, header.mask);
            used += end;
            if let Some(message) = self.complete(&header, payload) {
                messages.push(message);
            }
        }
        self.pending.drain(..used);
        Ok(messages)
    }

    /// The header at the start of `bytes`, once its length is in, checked against the protocol
    /// and the bound before any of the payload is needed.
    fn header(&self, bytes: &[u8]) -> Result<Option<Header>, FrameError> {
        let [first, second, ..] = *bytes else {
            return Ok(None);
        };
        if first & RESERVED != 0 {
            return Err(FrameError::Reserved);
        }
        let fin = first & FIN != 0;
        let opcode = first & OPCODE;
        match opcode {
            CONTINUATION | TEXT | CLOSE | PING | PONG => {}
            BINARY => return Err(FrameError::Binary),
            other => return Err(FrameError::Opcode(other)),
        }
        if second & MASKED == 0 {
            return Err(FrameError::Unmasked);
        }
        let (len, mut start) = match second & LENGTH {
            LENGTH_16 => match bytes.get(2..4) {
                Some(len) => (u64::from(u16::from_be_bytes([len[0], len[1]])), 4),
                None => return Ok(None),
            },
            LENGTH_64 => match bytes.get(2..10) {
                Some(len) => (u64::from_be_bytes(len.try_into().expect("eight bytes")), 10),
                None => return Ok(None),
            },
            short => (u64::from(short), 2),
        };
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        if opcode >= CLOSE {
            if !fin || len > MAX_CONTROL {
                return Err(FrameError::Control);
            }
        } else {
            let held = match (opcode, &self.message) {
                (TEXT, Some(_)) => return Err(FrameError::Interleaved),
                (CONTINUATION, None) => return Err(FrameError::NoMessage),
                (_, message) => message.as_ref().map_or(0, Vec::len),
            };
            if len > self.max_message - held {
                return Err(FrameError::TooLong(self.max_message));
            }
        }
        let Some(mask) = bytes.get(start..start + 4) else {
            return Ok(None);
        };
        let mask = mask.try_into().expect("four bytes");
        start += 4;
        Ok(Some(Header {
            fin,
            opcode,
            start,
            len,
            mask,
        }))
    }

    /// The text message a whole frame completes, given its unmasked payload.
    fn complete(&mut self, header: &Header, payload: Vec<u8>) -> Option<Vec<u8>> {
        match header.opcode {
            CLOSE | PING | PONG => None,
            _ => {
                let message = match self.message.take() {
                    Some(mut message) => {
                        message.extend_from_slice(&payload);
                        message
                    }
                    None => payload,
                };
                if header.fin {
                    Some(message)
                } else {
                    self.message = Some(message);
                    None
                }
            }
        }
    }
}

/// Unmasks `payload` in place, eight bytes at a time: byte by byte, a debug build, such as the
/// tests', takes a third of a second for a 16 MiB message.
fn unmask(payload: &mut [u8], mask: [u8; 4]) {
    let half = u64::from(u32::from_ne_bytes(mask));
    let word = half << 32 | half;
    let (words, rest) = payload.as_chunks_mut::<8>();
    for chunk in words {
        *chunk = (u64::from_ne_bytes(*chunk) ^ word).to_ne_bytes();
    }
    // The rest starts at a multiple of eight, so at the mask's first byte.
    for (byte, mask) in rest.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
}

/// `message` as one unmasked text frame, as a server sends it, however long: the attached client
/// reads frames above the bound of a server line (the design's harnesses page).
pub(crate) fn text_frame(message: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(message.len() + MAX_SERVER_HEADER);
    frame.push(FIN | TEXT);
    // The length in its shortest form.
    match message.len() {
        short @ 0..=125 => frame.push(u8::try_from(short).expect("under 126")),
        medium @ 126..=0xFFFF => {
            frame.push(LENGTH_16);
            let medium = u16::try_from(medium).expect("16 bits");
            frame.extend_from_slice(&medium.to_be_bytes());
        }
        long => {
            frame.push(LENGTH_64);
            let long = u64::try_from(long).expect("a length fits 64 bits");
            frame.extend_from_slice(&long.to_be_bytes());
        }
    }
    frame.extend_from_slice(message);
    frame
}

#[cfg(test)]
mod tests;
