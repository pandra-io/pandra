//! The backend of a quest's member: a quest runs no member in a VM.

use pandra_config::{Configuration, SetBy, resolve_backend};
use pandra_package::Escaped;
use pandra_project::{Guild, Member};
use pandra_protocol::{Backend, Issue, IssueCode};
use serde_json::json;

use super::nested;
use crate::remedy::{config_command, config_command_elsewhere};
use crate::{Context, Remediation};

/// The `vm_quest_unsupported` problem of a member whose configuration selects the VM backend,
/// which a quest does not run, with the step that sets the member's agent back to the host; `None`
/// for a member on the host, and for one whose identity cannot be worked out, which its planning
/// reports.
pub(super) fn vm_member(
    cx: &Context,
    guild: &Guild,
    member: &Member,
    config: Option<&Configuration>,
) -> Option<(Issue, Vec<Remediation>)> {
    let identity = cx.member_identity(guild, member).ok()?;
    let backend = resolve_backend(config, &identity, None);
    if backend.value != Backend::Vm {
        return None;
    }
    let shown = Escaped(&identity);
    let key = match &backend.origin {
        SetBy::Agent { .. } => format!("agents.\"{shown}\".backend"),
        _ => "defaults.backend".to_owned(),
    };
    let args = ["set", "--agent", identity.as_str(), "backend", "host"];
    let outside = nested(cx);
    let (command, description) = if outside {
        (
            config_command_elsewhere(cx, args),
            "run the member on the host; this command runs outside the agent",
        )
    } else {
        (config_command(cx, args), "run the member on the host")
    };
    let issue = Issue {
        code: IssueCode::VmQuestUnsupported,
        message: format!(
            "{key} selects the vm backend for {shown}, and a quest does not run members in a VM yet"
        ),
        details: Some(json!({ "agent": identity })),
    };
    Some((
        issue,
        vec![Remediation {
            command,
            needs_user: true,
            description: description.to_owned(),
        }],
    ))
}
