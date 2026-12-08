//! Every message type the endpoint writes fits the vendored ACP v1 schema.

use std::collections::BTreeMap;

use pandra_acp::message::{
    ElicitationCreate, ElicitationSchema, ListResult, NewResult, PermissionOption,
    PermissionOptionKind, PermissionToolCall, PromptResult, PropertySchema, RequestPermission,
    RpcError, SessionInfo, SessionNotification, SessionUpdate, StopReason, TextBlock,
    ToolCallContent, initialize_result,
};
use pandra_protocol::{PlanEntry, PlanPriority, PlanStatus, ToolKind, ToolStatus};
use pandra_test_support::assert_valid_acp_as;
use serde_json::{Value, json};

fn value(message: impl serde::Serialize) -> Value {
    serde_json::to_value(message).expect("serializes")
}

fn notification(update: SessionUpdate) -> Value {
    value(SessionNotification {
        session_id: "0123456789abcdef0123456789abcdef".to_owned(),
        update,
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one row per message type the endpoint writes"
)]
fn every_outgoing_type_validates() {
    let form = ElicitationSchema::new(BTreeMap::from([
        (
            "go".to_owned(),
            PropertySchema::Boolean {
                description: "Continue?".to_owned(),
            },
        ),
        (
            "pick".to_owned(),
            PropertySchema::String {
                description: "Which one?".to_owned(),
                choices: Some(vec!["a".to_owned(), "b".to_owned()]),
            },
        ),
        (
            "name".to_owned(),
            PropertySchema::String {
                description: "Your name?".to_owned(),
                choices: None,
            },
        ),
    ]));
    let rows: Vec<(&str, &str, Value)> = vec![
        (
            "initialize",
            "InitializeResponse",
            initialize_result("0.1.0"),
        ),
        (
            "new",
            "NewSessionResponse",
            value(NewResult {
                session_id: "0123456789abcdef0123456789abcdef".to_owned(),
            }),
        ),
        (
            "prompt end_turn",
            "PromptResponse",
            value(PromptResult {
                stop_reason: StopReason::EndTurn,
            }),
        ),
        (
            "prompt cancelled",
            "PromptResponse",
            value(PromptResult {
                stop_reason: StopReason::Cancelled,
            }),
        ),
        (
            "list",
            "ListSessionsResponse",
            value(ListResult {
                sessions: vec![
                    SessionInfo {
                        session_id: "0123456789abcdef0123456789abcdef".to_owned(),
                        cwd: "/work".to_owned(),
                        title: Some("review".to_owned()),
                        updated_at: "2026-11-13T00:00:00Z".to_owned(),
                    },
                    SessionInfo {
                        session_id: "fedcba9876543210fedcba9876543210".to_owned(),
                        cwd: "/work".to_owned(),
                        title: None,
                        updated_at: "2026-11-12T00:00:00Z".to_owned(),
                    },
                ],
            }),
        ),
        (
            "agent message",
            "SessionNotification",
            notification(SessionUpdate::AgentMessageChunk {
                content: TextBlock {
                    text: "done".to_owned(),
                },
                message_id: "m1".to_owned(),
            }),
        ),
        (
            "tool call",
            "SessionNotification",
            notification(SessionUpdate::ToolCall {
                tool_call_id: "t1".to_owned(),
                title: "Bash".to_owned(),
                kind: ToolKind::Execute,
                status: ToolStatus::Pending,
                raw_input: Some(json!({"command": "ls"})),
            }),
        ),
        (
            "tool call update",
            "SessionNotification",
            notification(SessionUpdate::ToolCallUpdate {
                tool_call_id: "t1".to_owned(),
                status: ToolStatus::Completed,
                raw_output: Some(json!("a\nb")),
                content: vec![ToolCallContent {
                    content: TextBlock {
                        text: "a\nb".to_owned(),
                    },
                }],
            }),
        ),
        (
            "plan",
            "SessionNotification",
            notification(SessionUpdate::Plan {
                entries: vec![PlanEntry {
                    content: "read".to_owned(),
                    priority: PlanPriority::High,
                    status: PlanStatus::InProgress,
                }],
            }),
        ),
        (
            "permission",
            "RequestPermissionRequest",
            value(RequestPermission {
                session_id: "0123456789abcdef0123456789abcdef".to_owned(),
                tool_call: PermissionToolCall {
                    tool_call_id: "t1".to_owned(),
                    title: "rm -rf build".to_owned(),
                    raw_input: Some(json!({"command": "rm -rf build"})),
                },
                options: vec![
                    PermissionOption {
                        option_id: "allow_once".to_owned(),
                        name: "Allow".to_owned(),
                        kind: PermissionOptionKind::AllowOnce,
                    },
                    PermissionOption {
                        option_id: "allow_always".to_owned(),
                        name: "Allow for this session".to_owned(),
                        kind: PermissionOptionKind::AllowAlways,
                    },
                    PermissionOption {
                        option_id: "reject_once".to_owned(),
                        name: "Reject".to_owned(),
                        kind: PermissionOptionKind::RejectOnce,
                    },
                ],
            }),
        ),
        (
            "elicitation",
            "CreateElicitationRequest",
            value(ElicitationCreate::form(
                "0123456789abcdef0123456789abcdef".to_owned(),
                "The agent asks".to_owned(),
                form,
            )),
        ),
        (
            "error with data",
            "Error",
            value(
                RpcError::new(RpcError::INTERNAL_ERROR, "the harness failed")
                    .with_data(json!({"code": "harness_failed", "message": "it failed"})),
            ),
        ),
        (
            "error without data",
            "Error",
            value(RpcError::new(
                RpcError::RESOURCE_NOT_FOUND,
                "no such session",
            )),
        ),
    ];
    for (name, definition, message) in rows {
        eprintln!("row {name}");
        assert_valid_acp_as(definition, &message);
    }
}
