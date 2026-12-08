use super::*;

/// A row of `head_len_is_bounded`: its name, the bytes read, and the expected answer.
type HeadRow = (&'static str, Vec<u8>, Result<Option<usize>, HandshakeError>);

/// A row of the frame tables: its name, the bytes read, and the messages they complete.
type FrameRow = (&'static str, Vec<u8>, Result<Vec<Vec<u8>>, FrameError>);

/// The response to every accepted head of these tests: their key is RFC 6455's example
/// (section 1.3), whose accept value the RFC gives.
const ACCEPTED: &str = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";

#[test]
fn handshake() {
    let rows: [(&str, &str, Result<&str, HandshakeError>); 10] = [
        (
            "the RFC's example",
            "GET /chat HTTP/1.1\r\nHost: server.example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: http://example.com\r\nSec-WebSocket-Protocol: chat, superchat\r\nSec-WebSocket-Version: 13\r\n\r\n",
            Ok(ACCEPTED),
        ),
        (
            "Codex's request, with names in another case and the compression header",
            "GET /rpc HTTP/1.1\r\nhost: localhost\r\nconnection: Upgrade\r\nupgrade: WebSocket\r\nsec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nx-codex-app-server-compression: zstd-stream-v1\r\n\r\n",
            Ok(ACCEPTED),
        ),
        (
            "a POST",
            "POST /rpc HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::NotGet),
        ),
        (
            "HTTP/1.0",
            "GET /rpc HTTP/1.0\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::NotGet),
        ),
        (
            "no upgrade",
            "GET /rpc HTTP/1.1\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::NotUpgrade),
        ),
        (
            "an upgrade to another protocol",
            "GET /rpc HTTP/1.1\r\nUpgrade: h2c\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::NotUpgrade),
        ),
        (
            "version 8",
            "GET /rpc HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 8\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::Version),
        ),
        (
            "no version",
            "GET /rpc HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            Err(HandshakeError::Version),
        ),
        (
            "no key",
            "GET /rpc HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\r\n",
            Err(HandshakeError::NoKey),
        ),
        (
            "an empty key",
            "GET /rpc HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: \r\n\r\n",
            Err(HandshakeError::NoKey),
        ),
    ];
    for (name, head, want) in rows {
        let got = super::handshake(head.as_bytes());
        assert_eq!(got, want.map(|text| text.as_bytes().to_vec()), "{name}");
    }
}

#[test]
fn head_len_is_bounded() {
    // A head of `len` bytes, its blank line last.
    let head = |len: usize| {
        let mut head = b"GET /rpc HTTP/1.1\r\nX: ".to_vec();
        head.resize(len - 4, b'x');
        head.extend_from_slice(b"\r\n\r\n");
        head
    };
    let mut followed = head(64);
    followed.extend_from_slice(&[0x81, 0x80]);
    let rows: [HeadRow; 4] = [
        ("followed by a frame", followed, Ok(Some(64))),
        (
            "not complete yet",
            b"GET /rpc HTTP/1.1\r\n".to_vec(),
            Ok(None),
        ),
        ("at the bound", head(MAX_HEAD), Ok(Some(MAX_HEAD))),
        (
            "one byte over the bound",
            head(MAX_HEAD + 1),
            Err(HandshakeError::TooLong),
        ),
    ];
    for (name, buffer, want) in rows {
        assert_eq!(head_len(&buffer), want, "{name}");
    }
}

/// RFC 6455's example mask (section 5.7).
const MASK: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

/// A client's frame: `first` as its first byte, then `payload` masked with [`MASK`], with the
/// length in the form its size needs.
fn masked(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![first];
    match payload.len() {
        short @ 0..=125 => frame.push(0x80 | u8::try_from(short).expect("short")),
        medium @ 126..=0xFFFF => {
            frame.push(0x80 | 0x7E);
            frame.extend_from_slice(&u16::try_from(medium).expect("medium").to_be_bytes());
        }
        long => {
            frame.push(0x80 | 0x7F);
            frame.extend_from_slice(&u64::try_from(long).expect("long").to_be_bytes());
        }
    }
    frame.extend_from_slice(&MASK);
    frame.extend(
        payload
            .iter()
            .zip(MASK.iter().cycle())
            .map(|(byte, mask)| byte ^ mask),
    );
    frame
}

/// The frames of `frames`, one after another.
fn joined(frames: &[Vec<u8>]) -> Vec<u8> {
    frames.concat()
}

#[test]
fn frames() {
    let medium = vec![b'm'; 300];
    let bound = 70_000;
    let rows: Vec<FrameRow> = vec![
        (
            "the RFC's masked Hello",
            vec![
                0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
            ],
            Ok(vec![b"Hello".to_vec()]),
        ),
        (
            "a 16-bit length",
            masked(0x81, &medium),
            Ok(vec![medium.clone()]),
        ),
        (
            "a message in three fragments",
            joined(&[masked(0x01, b"a"), masked(0x00, b"b"), masked(0x80, b"c")]),
            Ok(vec![b"abc".to_vec()]),
        ),
        (
            "a ping between fragments, dropped",
            joined(&[masked(0x01, b"a"), masked(0x89, b"p"), masked(0x80, b"b")]),
            Ok(vec![b"ab".to_vec()]),
        ),
        ("a pong, dropped", masked(0x8A, b"p"), Ok(Vec::new())),
        (
            "a close, dropped",
            masked(0x88, &[0x03, 0xE8]),
            Ok(Vec::new()),
        ),
        (
            "a message at the bound, with a 64-bit length",
            masked(0x81, &vec![b'x'; bound]),
            Ok(vec![vec![b'x'; bound]]),
        ),
    ];
    for (name, bytes, want) in rows {
        let mut reader = FrameReader::new(bound);
        assert_eq!(reader.push(&bytes), want, "{name}");
    }
}

#[test]
fn refused_frames() {
    let bound = 70_000;
    let rows: Vec<FrameRow> = vec![
        (
            "an unmasked frame",
            vec![0x81, 0x02, b'h', b'i'],
            Err(FrameError::Unmasked),
        ),
        (
            "a reserved bit",
            masked(0xC1, b"hi"),
            Err(FrameError::Reserved),
        ),
        (
            "a binary frame",
            masked(0x82, b"hi"),
            Err(FrameError::Binary),
        ),
        (
            "an undefined data opcode",
            masked(0x83, b"hi"),
            Err(FrameError::Opcode(0x3)),
        ),
        (
            "an undefined control opcode",
            masked(0x8B, b"hi"),
            Err(FrameError::Opcode(0xB)),
        ),
        (
            "a fragmented ping",
            masked(0x09, b"p"),
            Err(FrameError::Control),
        ),
        (
            "a close of 126 bytes",
            masked(0x88, &[0; 126]),
            Err(FrameError::Control),
        ),
        (
            "a continuation of no message",
            masked(0x80, b"b"),
            Err(FrameError::NoMessage),
        ),
        (
            "a message before the last one ended",
            joined(&[masked(0x01, b"a"), masked(0x81, b"b")]),
            Err(FrameError::Interleaved),
        ),
        (
            "fragments one byte over the bound together",
            joined(&[masked(0x01, &vec![b'x'; bound]), masked(0x80, b"y")]),
            Err(FrameError::TooLong(bound)),
        ),
        (
            "a declared length one byte over the bound, with nothing after the header",
            vec![0x81, 0x80 | 0x7F, 0, 0, 0, 0, 0, 1, 0x11, 0x71],
            Err(FrameError::TooLong(bound)),
        ),
    ];
    for (name, bytes, want) in rows {
        let mut reader = FrameReader::new(bound);
        assert_eq!(reader.push(&bytes), want, "{name}");
    }
}

#[test]
fn frames_arrive_in_pieces() {
    // A 16-bit and a 64-bit length, so a read can stop inside an extended length too.
    let bytes = joined(&[
        masked(0x01, &[b'a'; 300]),
        masked(0x80, &vec![b'b'; 70_000]),
    ]);
    let mut want = vec![b'a'; 300];
    want.extend_from_slice(&vec![b'b'; 70_000]);
    let mut reader = FrameReader::new(70_300);
    let mut incoming = Vec::new();
    for byte in bytes {
        incoming.extend(reader.push(&[byte]).expect("valid frames"));
    }
    assert_eq!(incoming, [want]);
}

#[test]
fn messages_go_in_one_frame() {
    let mut medium = vec![0x81, 0x7E, 0x01, 0x2C];
    medium.extend_from_slice(&[b'm'; 300]);
    let mut long = vec![0x81, 0x7F, 0, 0, 0, 0, 0, 1, 0x11, 0x70];
    long.extend_from_slice(&vec![b'l'; 70_000]);
    let rows: [(&str, Vec<u8>, Vec<u8>); 4] = [
        ("an empty message", text_frame(b""), vec![0x81, 0x00]),
        (
            "a 7-bit length",
            text_frame(b"abc"),
            vec![0x81, 0x03, b'a', b'b', b'c'],
        ),
        ("a 16-bit length", text_frame(&[b'm'; 300]), medium),
        ("a 64-bit length", text_frame(&vec![b'l'; 70_000]), long),
    ];
    for (name, got, want) in rows {
        assert_eq!(got, want, "{name}");
    }
}
