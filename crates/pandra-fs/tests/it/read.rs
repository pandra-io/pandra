//! The capped read of a file or a stream.

use std::io::{self, Read};

use pandra_fs::read_capped;

#[test]
fn reads_exactly_the_cap() {
    let read = read_capped(&b"head-and-tail"[..], 13).expect("read");

    assert_eq!(read.as_deref(), Some(&b"head-and-tail"[..]));
}

#[test]
fn refuses_one_byte_past_the_cap() {
    let read = read_capped(&b"head-and-tail"[..], 12).expect("read");

    assert_eq!(read, None);
}

/// A reader of `left` bytes of `x` that counts the bytes taken from it.
struct Counting {
    left: usize,
    taken: usize,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.left);
        buf[..n].fill(b'x');
        self.left -= n;
        self.taken += n;
        Ok(n)
    }
}

#[test]
fn reads_no_more_than_one_byte_past_the_cap() {
    let mut source = Counting {
        left: 110,
        taken: 0,
    };

    let read = read_capped(&mut source, 10).expect("read");

    assert_eq!(read, None);
    assert_eq!(source.taken, 11);
}
