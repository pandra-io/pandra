//! The server name a TLS client sends in its `ClientHello`, read before any byte goes upstream.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::dns::{HOST_ALIAS_NAME, Names, Standing};
use crate::{Egress, NetConfig, Refusal, RefusalReason, Rules, Target, TcpFlow};

/// Of the stream, record headers included.
pub(crate) const MAX_HELLO_BYTES: usize = 16 * 1024;
pub(crate) const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const TLS_PORT: u16 = 443;

const HANDSHAKE_RECORD: u8 = 0x16;
const CLIENT_HELLO: u8 = 0x01;
const RECORD_HEADER_BYTES: usize = 5;
const MAX_RECORD_BYTES: usize = 16 * 1024;
const SERVER_NAME_EXTENSION: u16 = 0;
const HOST_NAME_ENTRY: u8 = 0;
const MAX_SESSION_ID_BYTES: usize = 32;
const MAX_NAME_BYTES: usize = 253;

/// What the start of a connection says about its server name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClientHello {
    /// The host name, lower case without a trailing dot.
    Name(String),
    /// A `ClientHello` without a host name.
    NoName,
    /// Not a TLS `ClientHello`, or one Pandra does not read.
    NotTls,
}

/// Reads a `ClientHello` as its bytes arrive: each call reads only the records completed since
/// the last, and no record after the one that completes the hello, such as early data.
#[derive(Debug, Default)]
struct HelloReader {
    handshake: Vec<u8>,
    /// The bytes of the records already joined into `handshake`.
    consumed: usize,
}

impl HelloReader {
    /// Reads `bytes`, everything received so far; `None` when more are needed.
    fn read(&mut self, bytes: &[u8]) -> Option<ClientHello> {
        match bytes.first() {
            None => return None,
            Some(&first) if first != HANDSHAKE_RECORD => return Some(ClientHello::NotTls),
            Some(_) => {}
        }
        while self
            .message_len()
            .is_none_or(|len| self.handshake.len() < len)
        {
            let at = self.consumed;
            let Some(header) = bytes.get(at..at + RECORD_HEADER_BYTES) else {
                break;
            };
            let len = usize::from(u16::from_be_bytes([header[3], header[4]]));
            if header[0] != HANDSHAKE_RECORD
                || header[1] != 0x03
                || !(1..=MAX_RECORD_BYTES).contains(&len)
            {
                return Some(ClientHello::NotTls);
            }
            let end = at + RECORD_HEADER_BYTES + len;
            let Some(payload) = bytes.get(at + RECORD_HEADER_BYTES..end) else {
                break;
            };
            self.handshake.extend_from_slice(payload);
            self.consumed = end;
        }
        match self.handshake.first() {
            None => return None,
            Some(&kind) if kind != CLIENT_HELLO => return Some(ClientHello::NotTls),
            Some(_) => {}
        }
        let body = self.handshake.get(4..self.message_len()?)?;
        Some(read_body(body).unwrap_or(ClientHello::NotTls))
    }

    /// The handshake message's length with its 4-byte header, once the header has arrived.
    fn message_len(&self) -> Option<usize> {
        let header = self.handshake.get(..4)?;
        Some(
            4 + (usize::from(header[1]) << 16
                | usize::from(header[2]) << 8
                | usize::from(header[3])),
        )
    }
}

/// A cursor over a `ClientHello`'s body; every read past the end is `None`.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.bytes.split_at_checked(len)?;
        self.bytes = tail;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let bytes = self.take(2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    /// A vector whose length is one byte.
    fn short(&mut self) -> Option<&'a [u8]> {
        let len = self.u8()?;
        self.take(usize::from(len))
    }

    /// A vector whose length is two bytes.
    fn long(&mut self) -> Option<&'a [u8]> {
        let len = self.u16()?;
        self.take(usize::from(len))
    }
}

/// Reads a complete body; `None` is a body that breaks the format.
fn read_body(body: &[u8]) -> Option<ClientHello> {
    let mut reader = Reader { bytes: body };
    reader.take(2 + 32)?;
    if reader.short()?.len() > MAX_SESSION_ID_BYTES {
        return None;
    }
    reader.long()?;
    reader.short()?;
    if reader.bytes.is_empty() {
        return Some(ClientHello::NoName);
    }
    let mut extensions = Reader {
        bytes: reader.long()?,
    };
    while !extensions.bytes.is_empty() {
        let kind = extensions.u16()?;
        let data = extensions.long()?;
        if kind == SERVER_NAME_EXTENSION {
            return read_server_names(data);
        }
    }
    Some(ClientHello::NoName)
}

fn read_server_names(data: &[u8]) -> Option<ClientHello> {
    let mut entries = Reader {
        bytes: Reader { bytes: data }.long()?,
    };
    while !entries.bytes.is_empty() {
        let kind = entries.u8()?;
        let name = entries.long()?;
        if kind == HOST_NAME_ENTRY {
            return host_name(name).map(ClientHello::Name);
        }
    }
    Some(ClientHello::NoName)
}

/// A host name as a client may send it: lowercased, without its trailing dot.
fn host_name(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX_NAME_BYTES {
        return None;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?.to_ascii_lowercase();
    let name = text.strip_suffix('.').unwrap_or(&text);
    if name.split('.').any(str::is_empty) || name.parse::<Ipv4Addr>().is_ok() {
        return None;
    }
    Some(name.to_owned())
}

/// Reads until the `ClientHello` decides, [`MAX_HELLO_BYTES`] were read, [`HELLO_TIMEOUT`]
/// passed, or the input ended; the last three are `NotTls`. Returns every byte it read, which
/// the caller replays.
pub(crate) async fn read_client_hello<R: AsyncRead + Unpin>(
    input: &mut R,
) -> (ClientHello, Vec<u8>) {
    let mut bytes = Vec::new();
    let mut reader = HelloReader::default();
    let read = async {
        let mut chunk = [0; 4096];
        while bytes.len() < MAX_HELLO_BYTES {
            let room = (MAX_HELLO_BYTES - bytes.len()).min(chunk.len());
            match input.read(&mut chunk[..room]).await {
                Ok(0) | Err(_) => return ClientHello::NotTls,
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            }
            if let Some(hello) = reader.read(&bytes) {
                return hello;
            }
        }
        ClientHello::NotTls
    };
    let hello = tokio::time::timeout(HELLO_TIMEOUT, read)
        .await
        .unwrap_or(ClientHello::NotTls);
    (hello, bytes)
}

/// Where a connection whose server name was read goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NameDecision {
    /// Reset it: the refusal was reported.
    Refuse,
    /// An origin Pandra decrypts serves it.
    Serve(Target),
    /// Dial this target and relay.
    Dial(Target),
}

/// Decides a connection to `target`, allowed by its address, by the server name its client sent.
pub(crate) fn judge_name(
    hello: ClientHello,
    target: &Target,
    rules: &Rules,
    names: &Names,
    config: &NetConfig,
    now: Instant,
) -> Result<(Target, Target), Refusal> {
    let refuse = |host: String, reason| Refusal {
        host,
        port: Some(target.port),
        reason,
    };
    let host = || {
        target
            .name
            .clone()
            .unwrap_or_else(|| target.addr.to_string())
    };
    let sni = match hello {
        ClientHello::NotTls => return Err(refuse(host(), RefusalReason::NotTls)),
        ClientHello::NoName => return Err(refuse(host(), RefusalReason::NoServerName)),
        ClientHello::Name(sni) => sni,
    };
    let to_alias = target.addr == config.host_alias;
    let allowed = if to_alias {
        sni == HOST_ALIAS_NAME
    } else {
        rules.allows_name(&sni, target.port)
    };
    if !allowed {
        return Err(refuse(sni, RefusalReason::ServerNameNotAllowed));
    }
    // Only a name Pandra itself resolved to this address goes upstream as a name: the user's
    // proxy is never asked to resolve one Pandra did not.
    let resolved_here = to_alias
        || names
            .names_of(target.addr, now)
            .iter()
            .any(|&(name, standing)| name == sni && standing == Standing::Reachable);
    let dial = Target {
        name: resolved_here.then(|| sni.clone()),
        ..target.clone()
    };
    let by_name = Target {
        name: Some(sni),
        ..target.clone()
    };
    Ok((by_name, dial))
}

/// Carries out a decision on the flow whose server name was read.
pub(crate) async fn finish(mut flow: TcpFlow, decision: NameDecision, egress: &dyn Egress) {
    match decision {
        NameDecision::Refuse => flow.abort(),
        NameDecision::Serve(target) => egress.serve(flow, target).await,
        NameDecision::Dial(target) => match egress.dial(&target).await {
            Ok(mut upstream) => {
                // Either side that failed is dropped with the other; the flow then resets.
                let _ = tokio::io::copy_bidirectional(&mut flow, &mut upstream).await;
            }
            Err(_) => flow.abort(),
        },
    }
}

#[cfg(test)]
mod tests;
