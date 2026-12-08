//! The JSON Schemas of the CLI's documents, embedded in the binary from the committed files.

use crate::SchemaKind;

/// One JSON Schema shipped inside the binary: a CLI document's, or one of the four file schemas
/// that `pandra-ops` adds from the crates that own them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSchema {
    /// The name `pandra schema` uses, such as `session-list`.
    pub name: &'static str,
    /// `File` for the four file schemas, `Cli` for every CLI document.
    pub kind: SchemaKind,
    /// The URL the specifications give a file schema; `None` for a CLI document.
    pub url: Option<&'static str>,
    /// The schema's JSON, exactly the committed file.
    pub json: &'static str,
}

/// Registers each CLI document once, by its `pandra schema` name and its type. The list expands
/// into the embedded schemas and, with the `schema` feature, into the generator list that
/// `tests/it/schemas.rs` compares with the committed files, so the two lists cannot differ.
macro_rules! documents {
    ($($name:literal => $document:ty),+ $(,)?) => {
        /// The schemas of the CLI's documents and event stream, in registration order.
        pub const EMBEDDED_SCHEMAS: &[EmbeddedSchema] = &[$(EmbeddedSchema {
            name: $name,
            kind: SchemaKind::Cli,
            url: None,
            // The directory is `SCHEMA_VERSION`'s; a bump changes both.
            json: include_str!(concat!("../schemas/1.0/", $name, ".schema.json")),
        }),+];

        /// The file name and generated JSON Schema of every document, and of one line of the event stream.
        #[cfg(feature = "schema")]
        pub fn schemas() -> Vec<(&'static str, serde_json::Value)> {
            vec![$((concat!($name, ".schema.json"), crate::schema::schema_of::<$document>($name))),+]
        }
    };
}

documents! {
    "version" => crate::VersionDocument,
    "error" => crate::ErrorDocument,
    "init" => crate::InitDocument,
    "build" => crate::BuildDocument,
    "load" => crate::LoadDocument,
    "agent-list" => crate::AgentListDocument,
    "config-show" => crate::ConfigShowDocument,
    "config-show-agent" => crate::ConfigShowAgentDocument,
    "setup" => crate::SetupDocument,
    "dry-run" => crate::DryRunDocument,
    "config-edit" => crate::ConfigEditDocument,
    "config-file" => crate::ConfigFileDocument,
    "config-write" => crate::ConfigWriteDocument,
    "target-set" => crate::TargetSetDocument,
    "target-use" => crate::TargetUseDocument,
    "target-unuse" => crate::TargetUnuseDocument,
    "target-list" => crate::TargetListDocument,
    "target-remove" => crate::TargetRemoveDocument,
    "mcp-set" => crate::McpSetDocument,
    "mcp-use" => crate::McpUseDocument,
    "mcp-unuse" => crate::McpUnuseDocument,
    "mcp-list" => crate::McpListDocument,
    "mcp-remove" => crate::McpRemoveDocument,
    "mcp-search" => crate::McpSearchDocument,
    "secret-set" => crate::SecretSetDocument,
    "secret-list" => crate::SecretListDocument,
    "config-secret-check" => crate::SecretCheckDocument,
    "secret-remove" => crate::SecretRemoveDocument,
    "inspect" => crate::InspectDocument,
    "agent-remove" => crate::AgentRemoveDocument,
    "save" => crate::SaveDocument,
    "run-event" => crate::StreamEvent,
    "session-list" => crate::SessionListDocument,
    "session-inspect" => crate::SessionInspectDocument,
    "session-logs-event" => crate::LogEvent,
    "session-remove" => crate::SessionRemoveDocument,
    "session-prune" => crate::SessionPruneDocument,
    "session-wait" => crate::SessionWaitDocument,
    "session-stop" => crate::SessionStopDocument,
    "session-send" => crate::SessionSendDocument,
    "policy" => crate::PolicyDocument,
    "run-detach" => crate::DetachedRunDocument,
    "system-prune" => crate::SystemPruneDocument,
    "add" => crate::AddDocument,
    "remove-components" => crate::RemoveComponentsDocument,
    "lock" => crate::LockDocument,
    "harness-list" => crate::HarnessListDocument,
    "harness-install" => crate::HarnessInstallDocument,
    "harness-remove" => crate::HarnessRemoveDocument,
    "harness-use" => crate::HarnessUseDocument,
    "harness-unuse" => crate::HarnessUnuseDocument,
    "schema-list" => crate::SchemaListDocument,
    "skill" => crate::SkillDocument,
    "sync" => crate::SyncDocument,
    "pull" => crate::PullDocument,
    "push" => crate::PushDocument,
    "trust" => crate::TrustDocument,
    "untrust" => crate::UntrustDocument,
    "auth-login" => crate::AuthLoginDocument,
    "auth-logout" => crate::AuthLogoutDocument,
    "auth-status" => crate::AuthStatusDocument,
    "guild-list" => crate::GuildListDocument,
    "guild-ps" => crate::GuildPsDocument,
    "guild-outcome" => crate::GuildDocument,
    "quest-inspect" => crate::QuestInspectDocument,
    "quest-list" => crate::QuestListDocument,
    "quest-wait" => crate::QuestWaitDocument,
    "quest-stop" => crate::QuestStopDocument,
    "quest-remove" => crate::QuestRemoveDocument,
    "quest-run-detach" => crate::DetachedQuestDocument,
    "quest-event" => crate::QuestEvent,
    "quest-logs-event" => crate::QuestLogLine,
}
