//! Canonical JSON (RFC 8785, JCS) for every JSON document the specification defines.

use std::fmt::Write as _;
use std::iter;

use serde::Serialize;
use serde_json::{Map, Number, Value};

use crate::display::Untrusted;

/// The most bytes of one JSON document read on its own (`agent.json`, an OCI manifest,
/// `index.json`), bounding memory for untrusted input.
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

/// The most digits ECMAScript writes before the decimal point without exponential notation, so
/// that numbers below 10^21 are written in full.
const MAX_DIGITS_BEFORE_POINT: usize = 21;

/// How many zeros ECMAScript writes after `0.` before it switches to exponential notation, as in
/// `0.000001` and `1e-7`.
const MAX_ZEROS_AFTER_POINT: usize = 5;

/// The reason JSON could not be produced or accepted as canonical.
#[derive(Debug, thiserror::Error)]
pub enum JcsError {
    /// The value could not be serialized. The message shows the reason, which can quote the
    /// input, escaped, so the reason is not also the source.
    #[error("cannot serialize canonical JSON: {}", Untrusted(.0))]
    Serialize(serde_json::Error),
    /// The bytes are not valid JSON. The message shows the reason, which can quote the input,
    /// escaped, so the reason is not also the source.
    #[error("invalid JSON: {}", Untrusted(.0))]
    Parse(serde_json::Error),
    /// The bytes are valid JSON but differ from their canonical form.
    #[error("JSON is not in canonical form")]
    NotCanonical,
}

/// Serializes `value` as canonical JSON, with no byte order mark and no trailing newline.
///
/// Object members are sorted by the UTF-16 code units of their names, strings are escaped as
/// RFC 8785 (section 3.2.2.2) says, and every number is written as ECMAScript writes the
/// double it denotes (section 3.2.2.3).
///
/// `value` goes through [`serde_json::Value`], whose numbers are always finite, so every number
/// this crate serializes comes from parsed JSON or from an integer. A Rust `f64` field holding
/// NaN or an infinity would be written as `null` where RFC 8785 requires an error; no type in
/// this crate has such a field. The number writer also assumes `serde_json` is built without its
/// `arbitrary_precision` feature.
///
/// # Errors
///
/// Returns [`JcsError::Serialize`] when `value` cannot be serialized.
pub fn to_canonical_vec<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, JcsError> {
    let value = serde_json::to_value(value).map_err(JcsError::Serialize)?;
    let mut out = String::new();
    write_value(&mut out, &value);
    Ok(out.into_bytes())
}

/// Appends the canonical form of `value` to `out`.
fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => write_number(out, number),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(members) => write_object(out, members),
    }
}

/// Appends an object with its members sorted by the UTF-16 code units of their names.
fn write_object(out: &mut String, members: &Map<String, Value>) {
    let mut sorted: Vec<(&String, &Value)> = members.iter().collect();
    sorted.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    out.push('{');
    for (index, (name, value)) in sorted.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_string(out, name);
        out.push(':');
        write_value(out, value);
    }
    out.push('}');
}

/// Appends `text` in quotes, escaping `"`, `\`, and the control characters U+0000 to U+001F,
/// with the two-character escapes where JSON has them and `\u00xx` otherwise.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\0'..='\u{1f}' => {
                // RFC 8785 (section 3.2.2.2) requires lowercase hex digits.
                write!(out, "\\u{:04x}", u32::from(c)).expect("writing to a String cannot fail");
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

/// Returns `value` in exponential notation, `d[.ddd]e[-]x`, with the fewest significant digits
/// that read back as `value` and, among those, the digits closest to it, ties going to an even
/// last digit, as ECMAScript chooses them.
///
/// Rust's shortest form has the fewest digits but breaks a tie upwards: 1424953923781206.25 is
/// written `1424953923781206.3`, where ECMAScript writes `.2`. Rust's fixed-precision form rounds
/// the exact value to the nearest, ties to even, so it is used whenever it also reads back.
fn shortest_digits(value: f64) -> String {
    let shortest = format!("{value:e}");
    let (mantissa, _) = shortest
        .split_once('e')
        .expect("exponential formatting writes an exponent");
    let fraction_digits = mantissa.len().saturating_sub(2);
    let nearest = format!("{value:.fraction_digits$e}");
    let reads_back = nearest
        .parse::<f64>()
        .is_ok_and(|read| read.to_bits() == value.to_bits());
    if reads_back { nearest } else { shortest }
}

/// Appends `number` as ECMAScript's `Number::toString` writes the double nearest to it
/// (ECMA-262, section 6.1.6.1.20), which RFC 8785 requires.
///
/// Every integer up to 2^53 is a double and is written with its exact digits; a larger integer
/// is written as the double it rounds to, as every RFC 8785 implementation reads it.
fn write_number(out: &mut String, number: &Number) {
    let value = number
        .as_f64()
        .expect("a JSON number without arbitrary precision is a finite double");
    let scientific = shortest_digits(value.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("exponential formatting writes an exponent");
    if mantissa == "0" {
        // Zero and negative zero.
        out.push('0');
        return;
    }
    if value.is_sign_negative() {
        out.push('-');
    }
    let digits = mantissa.replace('.', "");
    let exponent: i32 = exponent
        .parse()
        .expect("exponential formatting writes a decimal exponent");
    // The value is `0.digits` times 10^point.
    let point = exponent + 1;
    if let Ok(whole @ 1..=MAX_DIGITS_BEFORE_POINT) = usize::try_from(point) {
        if whole < digits.len() {
            out.push_str(&digits[..whole]);
            out.push('.');
            out.push_str(&digits[whole..]);
        } else {
            out.push_str(&digits);
            out.extend(iter::repeat_n('0', whole - digits.len()));
        }
    } else if let Ok(zeros @ 0..=MAX_ZEROS_AFTER_POINT) = usize::try_from(-point) {
        out.push_str("0.");
        out.extend(iter::repeat_n('0', zeros));
        out.push_str(&digits);
    } else {
        let (first, rest) = digits.split_at(1);
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        out.push('e');
        out.push(if exponent < 0 { '-' } else { '+' });
        out.push_str(&exponent.unsigned_abs().to_string());
    }
}

/// Parses `bytes` and requires that they equal the canonical form of the parsed value.
///
/// Comparing against the re-serialized value rejects whitespace, key order, escapes, number
/// forms, and duplicate keys (which parsing would otherwise merge silently) in one check. The
/// parsed value is written as it is, without the copy that [`to_canonical_vec`] makes, so the
/// peak memory is the value and one canonical text.
///
/// This function does not limit the input size: callers check `bytes.len()` against
/// [`MAX_JSON_BYTES`] first.
///
/// # Errors
///
/// Returns [`JcsError::Parse`] for invalid JSON and [`JcsError::NotCanonical`] when the bytes
/// differ from the canonical form.
pub fn parse_canonical(bytes: &[u8]) -> Result<serde_json::Value, JcsError> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(JcsError::Parse)?;
    let mut canonical = String::with_capacity(bytes.len());
    write_value(&mut canonical, &value);
    if canonical.as_bytes() == bytes {
        Ok(value)
    } else {
        Err(JcsError::NotCanonical)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn canonical(value: &Value) -> String {
        String::from_utf8(to_canonical_vec(value).unwrap()).unwrap()
    }

    #[test]
    fn numbers_are_written_as_ecmascript_writes_doubles() {
        // RFC 8785, appendix B: the IEEE 754 bits of a double and its serialization.
        for (bits, want) in [
            (0x0000_0000_0000_0000_u64, "0"),
            (0x8000_0000_0000_0000, "0"),
            (0x0000_0000_0000_0001, "5e-324"),
            (0x8000_0000_0000_0001, "-5e-324"),
            (0x7fef_ffff_ffff_ffff, "1.7976931348623157e+308"),
            (0xffef_ffff_ffff_ffff, "-1.7976931348623157e+308"),
            (0x4340_0000_0000_0000, "9007199254740992"),
            (0xc340_0000_0000_0000, "-9007199254740992"),
            (0x4430_0000_0000_0000, "295147905179352830000"),
            (0x44b5_2d02_c7e1_4af5, "9.999999999999997e+22"),
            (0x44b5_2d02_c7e1_4af6, "1e+23"),
            (0x44b5_2d02_c7e1_4af7, "1.0000000000000001e+23"),
            (0x444b_1ae4_d6e2_ef4e, "999999999999999700000"),
            (0x444b_1ae4_d6e2_ef4f, "999999999999999900000"),
            (0x444b_1ae4_d6e2_ef50, "1e+21"),
            (0x3eb0_c6f7_a0b5_ed8c, "9.999999999999997e-7"),
            (0x3eb0_c6f7_a0b5_ed8d, "0.000001"),
            (0x41b3_de43_5555_5553, "333333333.3333332"),
            (0x41b3_de43_5555_5554, "333333333.33333325"),
            (0x41b3_de43_5555_5555, "333333333.3333333"),
            (0x41b3_de43_5555_5556, "333333333.3333334"),
            (0x41b3_de43_5555_5557, "333333333.33333343"),
            (0xbecb_f647_612f_3696, "-0.0000033333333333333333"),
            (0x4314_3ff3_c1cb_0959, "1424953923781206.2"),
        ] {
            let value = json!(f64::from_bits(bits));
            assert_eq!(canonical(&value), want, "{bits:016x}");
        }
        // An integer above 2^53 is the double it rounds to, as for any other number.
        assert_eq!(canonical(&json!(u64::MAX)), "18446744073709552000");
    }

    #[test]
    fn serializes_the_rfc_examples() {
        // RFC 8785, section 3.2.2: numbers, a string with every kind of escape, and literals.
        let primitives = r#"{
            "numbers": [333333333.33333329, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],
            "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
            "literals": [null, true, false]
        }"#;
        // RFC 8785, section 3.2.3: names sorted by UTF-16 code units, which puts the emoji (a
        // surrogate pair from U+D83D) before U+FB33, where UTF-8 byte order would not.
        let sorting = r#"{
            "\u20ac": "Euro Sign",
            "\r": "Carriage Return",
            "\ufb33": "Hebrew Letter Dalet With Dagesh",
            "1": "One",
            "\ud83d\ude00": "Emoji: Grinning Face",
            "\u0080": "Control",
            "\u00f6": "Latin Small Letter O With Diaeresis"
        }"#;
        for (input, want) in [
            (
                primitives,
                r#"{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],"string":"€$\u000f\nA'B\"\\\\\"/"}"#,
            ),
            (
                sorting,
                "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",\"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",\"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}",
            ),
        ] {
            let value: Value = serde_json::from_str(input).unwrap();
            assert_eq!(canonical(&value), want);
        }
    }

    #[test]
    fn escapes_control_characters_with_the_short_forms_json_has() {
        assert_eq!(
            canonical(&json!("\u{8}\t\n\u{c}\r\u{0}\u{1f}\u{7f}\u{2028}")),
            "\"\\b\\t\\n\\f\\r\\u0000\\u001f\u{7f}\u{2028}\""
        );
    }

    #[test]
    fn accepts_canonical_non_ascii() {
        assert!(parse_canonical("{\"a\":\"é\",\"b\":\"🦀\"}".as_bytes()).is_ok());
    }

    #[test]
    fn numbers_parse_as_doubles() {
        // The number writer reads every number as a double, which holds only while serde_json is
        // built without `arbitrary_precision`; a crate in the build that turns the feature on
        // makes `1e400` parse, and this fails.
        assert!(matches!(parse_canonical(b"1e400"), Err(JcsError::Parse(_))));
    }

    #[test]
    fn rejects_non_canonical_bytes() {
        // One comparison rejects every non-canonical form; duplicate keys must not be merged silently.
        for bad in ["{ \"a\":1}", "{\"a\":1,\"a\":1}"] {
            assert!(
                matches!(parse_canonical(bad.as_bytes()), Err(JcsError::NotCanonical)),
                "{bad}"
            );
        }
    }
}
