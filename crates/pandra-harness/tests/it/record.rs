use pandra_harness::{Unreadable, record_type};

/// serde reads a struct of one field from an array of one element, so only such arrays need
/// the check that a line is an object: `[null,null]`, `"text"`, and `1` fail to parse anyway.
#[test]
fn a_record_line_that_is_not_a_json_object_is_unreadable() {
    assert_eq!(record_type(br#"["message"]"#), Err(Unreadable));
    assert_eq!(record_type(b"[null]"), Err(Unreadable));
    assert_eq!(
        record_type(br#"{"type":"message"}"#),
        Ok(Some("message".to_owned()))
    );
}
