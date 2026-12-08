use tokio::io::AsyncWriteExt;

use super::*;

/// Reads the bytes in one go; `None` when more are needed.
fn parse_client_hello(bytes: &[u8]) -> Option<ClientHello> {
    HelloReader::default().read(bytes)
}

/// The parts of a `ClientHello` a row changes; the rest is fixed.
#[derive(Clone)]
struct Hello {
    session_id: Vec<u8>,
    /// `None`: the body ends after the compression methods.
    extensions: Option<Vec<u8>>,
}

impl Hello {
    fn new(extensions: Option<Vec<u8>>) -> Hello {
        Hello {
            session_id: vec![0x11; 32],
            extensions,
        }
    }

    /// The handshake message: type, length, and body.
    fn handshake(&self) -> Vec<u8> {
        let mut body = vec![0x03, 0x03];
        body.extend_from_slice(&[0x22; 32]);
        body.push(u8::try_from(self.session_id.len()).expect("a short session ID"));
        body.extend_from_slice(&self.session_id);
        // Two cipher suites.
        body.extend_from_slice(&[0, 4, 0x13, 0x01, 0x13, 0x02]);
        body.extend_from_slice(&[1, 0]);
        if let Some(extensions) = &self.extensions {
            body.extend_from_slice(
                &u16::try_from(extensions.len())
                    .expect("short")
                    .to_be_bytes(),
            );
            body.extend_from_slice(extensions);
        }
        let len = u32::try_from(body.len()).expect("short").to_be_bytes();
        let mut message = vec![0x01, len[1], len[2], len[3]];
        message.extend_from_slice(&body);
        message
    }

    /// The handshake in one record.
    fn bytes(&self) -> Vec<u8> {
        record(&self.handshake())
    }
}

fn record(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x16, 0x03, 0x01];
    bytes.extend_from_slice(
        &u16::try_from(payload.len())
            .expect("one record")
            .to_be_bytes(),
    );
    bytes.extend_from_slice(payload);
    bytes
}

fn extension(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_be_bytes().to_vec();
    bytes.extend_from_slice(&u16::try_from(data.len()).expect("short").to_be_bytes());
    bytes.extend_from_slice(data);
    bytes
}

/// A server-name extension with entries of (type, name).
fn server_names(entries: &[(u8, &[u8])]) -> Vec<u8> {
    let mut list = Vec::new();
    for (kind, name) in entries {
        list.push(*kind);
        list.extend_from_slice(&u16::try_from(name.len()).expect("short").to_be_bytes());
        list.extend_from_slice(name);
    }
    let mut data = u16::try_from(list.len())
        .expect("short")
        .to_be_bytes()
        .to_vec();
    data.extend_from_slice(&list);
    extension(0, &data)
}

fn named(name: &[u8]) -> Hello {
    let mut extensions = extension(10, &[0, 2, 0, 0x1d]);
    extensions.extend_from_slice(&server_names(&[(0, name)]));
    Hello::new(Some(extensions))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the rows compare with the parser's Option"
)]
fn name(n: &str) -> Option<ClientHello> {
    Some(ClientHello::Name(n.to_owned()))
}

#[test]
fn the_server_name_is_read() {
    let recorded = include_bytes!("../../tests/data/client_hello.bin");
    let two_names = server_names(&[(0, b"first.test"), (0, b"second.test")]);
    let rows: Vec<(&str, Vec<u8>, Option<ClientHello>)> = vec![
        (
            "a hello",
            named(b"example.com").bytes(),
            name("example.com"),
        ),
        (
            "case and trailing dot",
            named(b"EXAMPLE.com.").bytes(),
            name("example.com"),
        ),
        ("openssl's hello", recorded.to_vec(), name("example.com")),
        (
            "no server name",
            Hello::new(Some(extension(10, &[0, 2, 0, 0x1d]))).bytes(),
            Some(ClientHello::NoName),
        ),
        (
            "no extensions",
            Hello::new(None).bytes(),
            Some(ClientHello::NoName),
        ),
        (
            "only another entry type",
            Hello::new(Some(server_names(&[(1, b"x.test")]))).bytes(),
            Some(ClientHello::NoName),
        ),
        (
            "two host names",
            Hello::new(Some(two_names)).bytes(),
            name("first.test"),
        ),
    ];
    for (row, bytes, expected) in rows {
        assert_eq!(parse_client_hello(&bytes), expected, "{row}");
    }
}

#[tokio::test]
async fn a_hello_reads_the_same_whatever_the_reads_split() {
    let mut stream = named(b"example.com").bytes();
    stream.extend_from_slice(&[0x17, 0x03, 0x03, 0, 2, 0xab, 0xcd]);
    for at in 1..stream.len() {
        let (mut writer, mut reader) = tokio::io::duplex(64 * 1024);
        let (first, rest) = stream.split_at(at);
        let write = async {
            writer.write_all(first).await.expect("written");
            tokio::task::yield_now().await;
            writer.write_all(rest).await.expect("written");
        };
        let ((), (hello, _)) = tokio::join!(write, read_client_hello(&mut reader));
        assert_eq!(Some(hello), name("example.com"), "split at {at}");
    }
}

#[test]
fn a_hello_split_across_records_reads_the_same() {
    let handshake = named(b"example.com").handshake();
    for at in 1..handshake.len() {
        let mut bytes = record(&handshake[..at]);
        bytes.extend_from_slice(&record(&handshake[at..]));
        assert_eq!(
            parse_client_hello(&bytes),
            name("example.com"),
            "split at {at}"
        );
    }
}

#[test]
fn a_prefix_of_a_hello_needs_more_bytes() {
    let recorded = include_bytes!("../../tests/data/client_hello.bin");
    for len in 0..recorded.len() {
        assert_eq!(
            parse_client_hello(&recorded[..len]),
            None,
            "a prefix of {len} bytes"
        );
    }
}

#[test]
fn what_is_not_a_readable_hello_is_not_tls() {
    let mut zero_record = vec![0x16, 0x03, 0x01, 0, 0];
    zero_record.extend_from_slice(&named(b"a.test").handshake());
    let mut long_record = vec![0x16, 0x03, 0x01, 0x40, 0x01];
    long_record.extend_from_slice(&[0; 8]);
    let mut server_hello = named(b"a.test").handshake();
    server_hello[0] = 2;
    let mut long_session = named(b"a.test");
    long_session.session_id = vec![0; 33];
    let mut suites_past_the_end = named(b"a.test").handshake();
    // The cipher suites' length, after type (1), length (3), version (2), random (32), and the
    // session ID (1 + 32).
    suites_past_the_end[4 + 2 + 32 + 33..4 + 2 + 32 + 33 + 2].copy_from_slice(&[0x7f, 0xff]);
    let mut extension_past_the_end = Hello::new(Some(extension(10, &[0, 2, 0, 0x1d])));
    extension_past_the_end.extensions = extension_past_the_end.extensions.map(|mut e| {
        e[2..4].copy_from_slice(&[0, 9]);
        e
    });
    let label = [b'a'; 63];
    let name_254 = [&label[..], b".", &label, b".", &label, b".", &[b'b'; 62]].concat();
    let rows: Vec<(&str, Vec<u8>)> = vec![
        ("application data", vec![0x17, 0x03, 0x03, 0, 1, 0]),
        ("an HTTP request", b"GET / HTTP/1.1\r\n".to_vec()),
        ("a record version of 2", vec![0x16, 0x02, 0x00, 0, 1, 1]),
        ("a server hello", record(&server_hello)),
        ("a record of 0 bytes", zero_record),
        ("a record of 16,385 bytes", long_record),
        ("a session ID of 33 bytes", long_session.bytes()),
        ("cipher suites past the end", record(&suites_past_the_end)),
        ("an extension past the end", extension_past_the_end.bytes()),
        ("a name of 254 bytes", named(&name_254).bytes()),
        ("a name with a space", named(b"a b.test").bytes()),
        ("an address", named(b"10.0.0.1").bytes()),
        ("an empty label", named(b"a..test").bytes()),
    ];
    for (row, bytes) in rows {
        assert_eq!(
            parse_client_hello(&bytes),
            Some(ClientHello::NotTls),
            "{row}"
        );
    }
}

/// A hello padded with a padding extension to exactly `total` bytes of stream.
fn padded(total: usize) -> Vec<u8> {
    let bare = named(b"example.com").bytes();
    // The padding extension's own header takes 4 bytes.
    let padding = vec![0; total - bare.len() - 4];
    let mut named = named(b"example.com");
    named.extensions = named.extensions.map(|mut e| {
        e.extend_from_slice(&extension(21, &padding));
        e
    });
    let bytes = named.bytes();
    assert_eq!(bytes.len(), total, "the padded hello's size");
    bytes
}

#[tokio::test]
async fn a_hello_is_read_up_to_its_bound() {
    for (total, expected) in [
        (16_384, ClientHello::Name("example.com".to_owned())),
        (16_385, ClientHello::NotTls),
    ] {
        let hello = padded(total);
        let (mut writer, mut reader) = tokio::io::duplex(64 * 1024);
        writer.write_all(&hello).await.expect("written");
        let (read, bytes) = read_client_hello(&mut reader).await;
        assert_eq!(read, expected, "{total} bytes");
        assert_eq!(
            bytes,
            hello[..total.min(16_384)],
            "{total} bytes: what was read is returned"
        );
    }
}

/// Polls a future once.
async fn poll_once<F: std::future::Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx)))
        .await
}

#[tokio::test(start_paused = true)]
async fn half_a_hello_is_not_tls_after_the_timeout() {
    let hello = named(b"example.com").bytes();
    let half = &hello[..hello.len() / 2];
    let (mut writer, mut reader) = tokio::io::duplex(64 * 1024);
    writer.write_all(half).await.expect("written");
    let mut read = Box::pin(read_client_hello(&mut reader));
    assert!(poll_once(&mut read).await.is_pending(), "started");
    tokio::time::advance(Duration::from_millis(4999)).await;
    assert!(
        poll_once(&mut read).await.is_pending(),
        "not before the timeout"
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    match poll_once(&mut read).await {
        std::task::Poll::Ready((hello, bytes)) => {
            assert_eq!(hello, ClientHello::NotTls);
            assert_eq!(bytes, half);
        }
        std::task::Poll::Pending => panic!("not TLS at the timeout"),
    }
}
