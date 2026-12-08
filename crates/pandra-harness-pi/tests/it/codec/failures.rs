//! Turns whose last assistant message ended with an error: a 401 at the start of the error, as
//! Pi writes a status, is a rejected credential, and any other error a failure of the model's API.

use super::*;

#[test]
fn a_rejected_credential_fails_the_turn_as_an_authentication_failure() {
    let replay = replay("turn-error", start(Some("denied/small"), None));
    let Some(CodecEvent::TurnEnded(end)) = replay.events.last() else {
        panic!("the turn ends: {:?}", replay.events);
    };
    assert_eq!(
        (end.outcome, end.answer.as_deref(), &end.failure),
        (
            Outcome::Failed,
            None,
            &Some(HarnessFailure {
                kind: FailureKind::AuthenticationFailed,
                message: "401: {\"message\":\"Incorrect API key provided\",\"type\":\"invalid_request_error\",\"code\":\"invalid_api_key\"}".to_owned(),
            })
        )
    );
}

/// The status Pi puts at the start of a failed request's error, in the two forms its own status
/// check reads (a provider's `API error (STATUS):` prefix, or the SDK's bare status), decides
/// whether the credential was rejected; a 401 elsewhere in the text does not.
#[test]
fn a_failed_turn_is_an_authentication_failure_only_for_a_leading_401() {
    let rows = [
        (
            "prefixed",
            "OpenAI API error (401): Incorrect API key provided",
            FailureKind::AuthenticationFailed,
        ),
        (
            "provider id",
            "openrouter api error (401): No auth credentials found",
            FailureKind::AuthenticationFailed,
        ),
        (
            "bare status",
            "401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\"}}",
            FailureKind::AuthenticationFailed,
        ),
        (
            "bare status alone",
            "401",
            FailureKind::AuthenticationFailed,
        ),
        (
            "another status",
            "OpenAI API error (403): Forbidden",
            FailureKind::Api,
        ),
        (
            "401 in the body",
            "OpenAI API error (400): the field 401 is unknown",
            FailureKind::Api,
        ),
        (
            "401 later in the text",
            "Connection error: upstream said 401",
            FailureKind::Api,
        ),
        ("status with more digits", "4010: busy", FailureKind::Api),
        (
            "prefix that is not a name",
            "(x) API error (401): denied",
            FailureKind::Api,
        ),
    ];
    for (name, error, kind) in rows {
        let message = json!({"role": "assistant", "content": [], "stopReason": "error",
            "errorMessage": error});
        assert_eq!(
            failure_after(&message),
            Some(HarnessFailure {
                kind,
                message: error.to_owned(),
            }),
            "{name}"
        );
    }
}

/// The HTTP status of a response-failure diagnostic, which Pi writes for its own messages API and
/// for Bedrock, decides before the error's text does; any other diagnostic, or a status that is not
/// a number, leaves it to the text.
#[test]
fn a_response_failure_s_status_decides_before_the_text() {
    let bedrock =
        "UnrecognizedClientException: The security token included in the request is invalid.";
    let rows = [
        (
            "a 401 the text does not show",
            json!([{"type": "bedrock_response_failure", "timestamp": 1, "details": {"status": 401, "errorCode": "UnrecognizedClientException"}}]),
            bedrock,
            FailureKind::AuthenticationFailed,
        ),
        (
            "Pi's messages API",
            json!([{"type": "pi_messages_rewrite", "timestamp": 1, "details": {}},
                {"type": "pi_messages_response_failure", "timestamp": 2, "error": {"message": "x"}, "details": {"version": 1, "status": 401}}]),
            "Unauthorized",
            FailureKind::AuthenticationFailed,
        ),
        (
            "another status over a leading 401",
            json!([{"type": "pi_messages_response_failure", "timestamp": 1, "details": {"status": 500}}]),
            "401 looks like a status",
            FailureKind::Api,
        ),
        (
            "another diagnostic",
            json!([{"type": "anthropic_thread_fallback", "timestamp": 1, "details": {"status": 401}}]),
            bedrock,
            FailureKind::Api,
        ),
        (
            "a status that is not a number",
            json!([{"type": "bedrock_response_failure", "timestamp": 1, "details": {"status": "403"}}]),
            "OpenAI API error (401): denied",
            FailureKind::AuthenticationFailed,
        ),
        (
            "a status that is a list or an object",
            json!([{"type": "pi_messages_rewrite", "timestamp": 1, "details": {"status": [401, {"a": [1]}]}},
                {"type": "bedrock_response_failure", "timestamp": 2, "details": {"status": {"code": 401}}}]),
            "OpenAI API error (500): busy",
            FailureKind::Api,
        ),
        (
            "the provider's error body beside the status",
            json!([{"type": "pi_messages_response_failure", "timestamp": 1, "error": {"message": "x", "code": 7},
                "details": {"version": 1, "status": 401, "error": {"type": "authentication_error", "nested": [[{"deep": true}]]}, "body": "denied"}}]),
            "Unauthorized",
            FailureKind::AuthenticationFailed,
        ),
    ];
    for (name, diagnostics, error, kind) in rows {
        let message = json!({"role": "assistant", "content": [], "stopReason": "error",
            "errorMessage": error, "diagnostics": diagnostics});
        assert_eq!(
            failure_after(&message),
            Some(HarnessFailure {
                kind,
                message: error.to_owned(),
            }),
            "{name}"
        );
    }
}

/// The failure of a turn whose last assistant message is `message`.
fn failure_after(message: &Value) -> Option<HarnessFailure> {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec
        .submit(&submission(), "Say hi", &mut io)
        .expect("in order");
    let response = json!({"id": submission().as_uuid(), "type": "response", "command": "prompt",
        "success": true, "data": {"disposition": "started"}});
    let failed = json!({"type": "message_end", "message": message});
    let settled = json!({"type": "agent_settled", "aborted": false});
    let mut events = Vec::new();
    for line in [response, failed, settled] {
        events.extend(feed(&mut codec, &line).expect("Pi's lines read"));
    }
    let Some(CodecEvent::TurnEnded(end)) = events.pop() else {
        panic!("the turn ends: {events:?}");
    };
    end.failure
}
