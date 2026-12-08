//! Line framing of harness output and of a harness's record: lines split across reads, the line
//! limit, which the record skips and counts, and a fragment at the end of the output.

use pandra_harness::{LineFramer, LineTooLong, SkippingFramer};
use proptest::prelude::{Just, any, prop, prop_assert_eq, prop_oneof, proptest};

/// A limit no line of these tests reaches.
const ROOMY: usize = 1024;

#[test]
fn lines_survive_fragmentation() {
    let mut framer = LineFramer::new(ROOMY);
    let mut lines = Vec::new();
    for chunk in [&b"{\"a\""[..], b":1}\n{", b"}\r\n"] {
        lines.extend(framer.push(chunk).expect("within the limit"));
    }
    assert_eq!(lines, [&b"{\"a\":1}"[..], b"{}"]);
    assert_eq!(
        framer.finish(),
        None,
        "nothing is left after the last newline"
    );
}

#[test]
fn long_lines_are_refused() {
    let mut framer = LineFramer::new(8);
    assert_eq!(
        framer.push(b"12345678\n").expect("a line at the limit"),
        [b"12345678"]
    );
    assert_eq!(
        framer.push(b"12345678").expect("no line yet"),
        Vec::<Vec<u8>>::new()
    );
    assert!(
        matches!(framer.push(b"9"), Err(LineTooLong { max_line: 8 })),
        "the ninth byte of a line is refused before its newline arrives"
    );
}

#[test]
fn trailing_fragment_is_reported() {
    let mut framer = LineFramer::new(ROOMY);
    assert_eq!(
        framer.push(b"{}").expect("within the limit"),
        Vec::<Vec<u8>>::new()
    );
    assert_eq!(framer.finish(), Some(b"{}".to_vec()));
}

/// The lines framed from some output, and the fragment left at its end.
type Framed = (Vec<Vec<u8>>, Option<Vec<u8>>);

/// Reads `output` in pieces of `size` bytes, as a pipe may deliver it: the lines and the fragment, or
/// the limit's error.
fn frame(output: &[u8], size: usize, max_line: usize) -> Result<Framed, LineTooLong> {
    let mut framer = LineFramer::new(max_line);
    let mut lines = Vec::new();
    for piece in output.chunks(size) {
        lines.extend(framer.push(piece)?);
    }
    Ok((lines, framer.finish()))
}

proptest! {
    #[test]
    fn lines_do_not_depend_on_how_the_output_is_split(
        output in prop::collection::vec(prop_oneof![Just(b'\n'), Just(b'\r'), any::<u8>()], 0..40),
        size in 1..8_usize,
        max_line in 0..6_usize,
    ) {
        prop_assert_eq!(frame(&output, size, max_line), frame(&output, output.len().max(1), max_line));
    }
}

#[test]
fn a_line_past_the_limit_is_skipped_and_counted() {
    let mut framer = SkippingFramer::new(8);
    assert_eq!(
        framer.push(b"before\n12345678\n123456789\nafter\n"),
        [&b"before"[..], b"12345678", b"after"]
    );
    assert_eq!(framer.skipped(), 1);
}

#[test]
fn a_skipped_line_split_across_pushes_drops_its_tail() {
    let mut framer = SkippingFramer::new(8);
    let mut lines = Vec::new();
    for piece in [&b"before\n1234"[..], b"5678", b"9", b"tail\nafter", b"\n"] {
        lines.extend(framer.push(piece));
    }
    assert_eq!(lines, [&b"before"[..], b"after"]);
    assert_eq!(framer.skipped(), 1);
}

#[test]
fn an_unterminated_line_waits_for_its_newline() {
    let mut framer = SkippingFramer::new(8);
    assert_eq!(framer.push(b"{}\n123456789"), [b"{}"]);
    assert_eq!(
        framer.skipped(),
        0,
        "a line still being written is not counted"
    );
    assert_eq!(framer.push(b"\n"), Vec::<Vec<u8>>::new());
    assert_eq!(framer.skipped(), 1);
}

/// The lines a skipping framer returns from some output read in pieces of `size` bytes, and the
/// number it skipped.
fn skim(output: &[u8], size: usize, max_line: usize) -> (Vec<Vec<u8>>, u64) {
    let mut framer = SkippingFramer::new(max_line);
    let mut lines = Vec::new();
    for piece in output.chunks(size) {
        lines.extend(framer.push(piece));
    }
    (lines, framer.skipped())
}

proptest! {
    #[test]
    fn skipped_lines_do_not_depend_on_how_the_output_is_split(
        output in prop::collection::vec(prop_oneof![Just(b'\n'), Just(b'\r'), any::<u8>()], 0..40),
        size in 1..8_usize,
        max_line in 0..6_usize,
    ) {
        prop_assert_eq!(skim(&output, size, max_line), skim(&output, output.len().max(1), max_line));
    }
}
