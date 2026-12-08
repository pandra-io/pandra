//! The session vocabulary: identifier forms, the name grammar, selector routing, and the JSON of
//! the enums and usage.

use pandra_protocol::{
    HarnessKind, InteractionMode, Outcome, PermissionMode, RunId, SessionId, SessionName,
    SessionSelector, SessionState, Usage,
};

const EXAMPLE: &str = "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6";

fn name(text: &str) -> SessionName {
    SessionName::try_new(text).expect(text)
}

#[test]
fn identifiers_set_the_version_bits_and_print_in_both_forms() {
    assert_eq!(
        SessionId::from_random_bytes([0xff; 16]).to_string(),
        "ffffffffffff4fffbfffffffffffffff"
    );
    assert_eq!(
        RunId::from_random_bytes([0; 16]).as_uuid(),
        "00000000-0000-4000-8000-000000000000"
    );
    let id: SessionId = "9f2c4e1a7b3d4c6e8f90a1b2c3d4e5f6".parse().expect("an ID");
    assert_eq!(id.short(), "9f2c4e1a7b3d");
}

#[test]
fn only_32_lowercase_hex_digits_are_an_identifier() {
    let example: SessionId = EXAMPLE.parse().expect("the specification's example");
    assert_eq!(
        example.to_string(),
        EXAMPLE,
        "version bits are not required"
    );
    for bad in [
        &EXAMPLE[..31],
        &format!("{EXAMPLE}0"),
        &EXAMPLE.to_uppercase(),
        "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5fg",
        "",
    ] {
        assert!(bad.parse::<SessionId>().is_err(), "{bad}");
    }
}

#[test]
fn names_follow_the_grammar() {
    for good in [
        "pr-12",
        "a.b_c-d",
        "abc",
        "9f2",
        "xyz1",
        "cafe",
        "decade",
        "2026",
        "abcd",
        "0123abcdef",
    ] {
        assert!(SessionName::try_new(good).is_ok(), "{good}");
    }
    for bad in ["-x", "_x", "", &"g".repeat(65), "a/b", "Pr", "a b"] {
        assert!(SessionName::try_new(bad).is_err(), "{bad}");
    }
    assert!(SessionName::try_new(&"g".repeat(64)).is_ok());
}

#[test]
fn selectors_route_by_shape() {
    let id: SessionId = "9f2c4e1a7b3d4c6e8f90a1b2c3d4e5f6".parse().expect("an ID");
    let rows = [
        ("9F2C", SessionSelector::NameOrPrefix(name("9f2c"))),
        ("cafe", SessionSelector::NameOrPrefix(name("cafe"))),
        ("9f2", SessionSelector::Name(name("9f2"))),
        ("pr-12", SessionSelector::Name(name("pr-12"))),
        ("Pr-12", SessionSelector::Name(name("pr-12"))),
        ("9f2c4e1a7b3d4c6e8f90a1b2c3d4e5f6", SessionSelector::Id(id)),
    ];
    for (input, want) in rows {
        assert_eq!(SessionSelector::parse(input), Ok(want), "{input}");
    }
    for bad in ["pr 12", "", "-x", "naïve"] {
        assert!(SessionSelector::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn json_uses_the_documented_spellings() {
    assert_eq!(
        serde_json::to_string(&SessionState::Unavailable).expect("serializes"),
        r#""unavailable""#
    );
    assert_eq!(
        serde_json::to_string(&HarnessKind::ClaudeCode).expect("serializes"),
        r#""claude-code""#
    );
    assert_eq!("claude-code".parse(), Ok(HarnessKind::ClaudeCode));
    assert_eq!(HarnessKind::Pi.to_string(), "pi");
    assert_eq!("antigravity".parse(), Ok(HarnessKind::Antigravity));
    let unknown = Usage {
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
    };
    assert_eq!(
        serde_json::to_string(&unknown).expect("serializes"),
        r#"{"input_tokens":null,"output_tokens":null,"cached_input_tokens":null,"cost_usd":null}"#
    );
}

/// Asserts that `value` writes as `json` and that `json` reads back as `value`.
fn assert_json<T>(value: &T, json: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(
        serde_json::to_string(value).expect("serializes"),
        json,
        "writing"
    );
    assert_eq!(
        &serde_json::from_str::<T>(json).expect(json),
        value,
        "reading {json}"
    );
}

#[test]
fn json_spellings_round_trip_and_bad_input_is_refused() {
    let session: SessionId = EXAMPLE.parse().expect("an ID");
    assert_json(&session, &format!("\"{EXAMPLE}\""));
    let run: RunId = EXAMPLE.parse().expect("an ID");
    assert_json(&run, &format!("\"{EXAMPLE}\""));
    assert_json(&name("pr-12"), r#""pr-12""#);
    assert_json(&InteractionMode::Headless, r#""headless""#);
    assert_json(&Outcome::Interrupted, r#""interrupted""#);
    assert_json(&PermissionMode::Bypass, r#""bypass""#);
    assert_json(&PermissionMode::ReadOnly, r#""read-only""#);
    assert_json(&SessionState::Removing, r#""removing""#);
    assert_json(&HarnessKind::Codex, r#""codex""#);
    assert_json(&HarnessKind::Pi, r#""pi""#);
    assert_json(&HarnessKind::Antigravity, r#""antigravity""#);
    assert_json(&HarnessKind::ClaudeCode, r#""claude-code""#);

    assert!(
        serde_json::from_str::<SessionName>(r#""Bad Name""#).is_err(),
        "a name outside the grammar is read"
    );
    assert!(
        serde_json::from_str::<SessionId>(r#""9f2c""#).is_err(),
        "a short ID is read"
    );
    assert!(
        serde_json::from_str::<HarnessKind>(r#""gemini""#).is_err(),
        "an unknown harness is read"
    );
}
