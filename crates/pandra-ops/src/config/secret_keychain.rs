//! The keychain items Pandra stores: the item a removed secret leaves, deleted after the file is
//! saved, and the step that reads another program's item through a `command` source instead.

use pandra_config::Configuration;
use pandra_protocol::{CommandLine, Issue, RemovedValue, SecretName};
use pandra_secrets::{Secrets, ValueSource};
use serde_json::json;

use crate::Remediation;
use crate::config::template::basic_string;
use crate::run::secrets::secret_error;

/// The keychain item of a secret that a removal takes out of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovedItem {
    /// The secret's source is another store, which Pandra only refers to.
    None,
    /// The item, which no other secret of the file names, deleted once the file is saved.
    Delete {
        /// The item's service.
        service: String,
        /// The item's account.
        account: String,
    },
    /// The item stays, since this other secret of the file names it too: the first by name.
    KeptFor(SecretName),
}

/// The item that removing `name` from `config` leaves in the keychain.
pub(crate) fn removed_item(config: &Configuration, name: &SecretName) -> RemovedItem {
    let Some(source @ ValueSource::Keychain { service, account }) =
        config.secrets.get(name).map(|secret| &secret.value.source)
    else {
        return RemovedItem::None;
    };
    let other = config
        .secrets
        .iter()
        .find(|(other, secret)| *other != name && secret.value.source == *source);
    match other {
        Some((other, _)) => RemovedItem::KeptFor(other.clone()),
        None => RemovedItem::Delete {
            service: service.clone(),
            account: account.clone(),
        },
    }
}

/// Deletes the item that removing secret `name` left, as `item` says: what happened to the value,
/// and the warning of a deletion that failed, with the step that deletes the item. An item
/// already gone is no warning.
pub(crate) async fn delete_removed(
    secrets: &Secrets,
    name: &SecretName,
    item: &RemovedItem,
) -> (RemovedValue, Option<Issue>) {
    let (service, account) = match item {
        RemovedItem::None => return (RemovedValue::Untouched, None),
        RemovedItem::KeptFor(other) => {
            return (RemovedValue::KeptFor(other.as_str().to_owned()), None);
        }
        RemovedItem::Delete { service, account } => (service, account),
    };
    match secrets.delete_keychain(service, account).await {
        Ok(true) => (RemovedValue::Deleted, None),
        Ok(false) => (RemovedValue::Untouched, None),
        Err(error) => {
            let source = ValueSource::Keychain {
                service: service.clone(),
                account: account.clone(),
            };
            let (mut issue, _) = secret_error(name, &source, &error);
            issue.message = format!("{}; its value stays in the OS keychain", issue.message);
            let step = Remediation {
                command: delete_command(account),
                needs_user: true,
                description: "delete it from the keychain".to_owned(),
            };
            if let Some(details) = &mut issue.details {
                details["remediation"] = json!([step.step()]);
            }
            (RemovedValue::Untouched, Some(issue))
        }
    }
}

/// The OS's own command that deletes Pandra's item of `account`.
fn delete_command(account: &str) -> CommandLine {
    if cfg!(target_os = "macos") {
        CommandLine::new([
            "security",
            "delete-generic-password",
            "-s",
            pandra_secrets::KEYCHAIN_SERVICE,
            "-a",
            account,
        ])
    } else {
        secret_tool("clear", pandra_secrets::KEYCHAIN_SERVICE, account)
    }
}

/// `secret-tool VERB` of the item of `service` and `account`, with `--` before the attribute pairs
/// when a value starts with a dash, which `secret-tool` would otherwise take as an option.
fn secret_tool(verb: &str, service: &str, account: &str) -> CommandLine {
    let dash = [service, account]
        .iter()
        .any(|value| value.starts_with('-'))
        .then_some("--");
    CommandLine::new(
        ["secret-tool", verb]
            .into_iter()
            .chain(dash)
            .chain(["service", service, "account", account]),
    )
}

/// The step for a `keychain` source under another program's `service`: a `command` source that
/// reads the same item with the OS's own command, which the user writes in place of the source.
pub(crate) fn foreign_item_step(service: &str, account: &str) -> Remediation {
    let command = if cfg!(target_os = "macos") {
        CommandLine::new([
            "security",
            "find-generic-password",
            "-s",
            service,
            "-a",
            account,
            "-w",
        ])
    } else {
        secret_tool("lookup", service, account)
    };
    Remediation {
        command: CommandLine::new(Vec::<String>::new()),
        needs_user: true,
        // A TOML basic string that escapes every character but printable ASCII, so the line reads
        // back as the command and shows nothing raw.
        description: format!(
            "Read the item with the OS's own tool instead: replace the source with command = {}",
            basic_string(&command.render())
        ),
    }
}
