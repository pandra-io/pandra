use pandra_harness::ProtocolError;

/// A reason can quote a whole line of harness output, so it is cut at a character boundary at
/// or before 512 bytes, and `...` marks the cut.
#[test]
fn a_protocol_error_reason_is_cut_after_512_bytes() {
    // The two bytes of `é` are the 512th and 513th, so the cut falls before it.
    let long = format!("{}é{}", "a".repeat(511), "z".repeat(87));
    assert_eq!(long.len(), 600);
    let reason = ProtocolError::bounded(&long).reason;
    let kept = reason.as_bytes().strip_suffix(b"...");
    assert_eq!(kept, Some(&[b'a'; 511][..]), "{reason}");

    let whole = format!("{}z", "a".repeat(511));
    assert_eq!(whole.len(), 512);
    assert_eq!(ProtocolError::bounded(&whole).reason, whole);
}
