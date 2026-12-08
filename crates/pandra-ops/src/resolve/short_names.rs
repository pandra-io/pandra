//! Bare names and remote references the store has not installed: the installed agent a short
//! name names, the pins that hold an agent nobody installed, and the refusals that name them.

use std::path::PathBuf;

use pandra_package::{Digest, Escaped, Untrusted};
use pandra_protocol::{CommandLine, ErrorCode, Identity, Issue, IssueCode, LocalName, Reference};
use pandra_state::{HeldBy, LocalNames, PackageHolder, Pin, ReferenceRecord, Store, StoreError};
use serde_json::{Value, json};

use super::{REFERENCE_PLACEHOLDER, StepTaker, StoredAgent, missing_package, with_list_step};
use crate::pull::pinned_reference;
use crate::{Context, OpError, Remediation};

/// The reference `identity` is installed under with `key`, as a command takes it.
pub(crate) fn installed_reference(identity: &Identity, key: &str) -> String {
    PackageHolder {
        identity: identity.clone(),
        key: Some(key.to_owned()),
        held_by: HeldBy::Installed,
    }
    .command_text()
}

/// What holds `digest` in `record`: the installed reference, else the first pin; none when only
/// a fetch entry names it.
pub(crate) fn held_by(record: &ReferenceRecord, digest: &Digest) -> Option<HeldBy> {
    if record
        .installed
        .as_ref()
        .is_some_and(|held| held.digest == *digest)
    {
        return Some(HeldBy::Installed);
    }
    record
        .pins
        .iter()
        .find(|pin| pin.digest == *digest)
        .map(|pin| HeldBy::Pin {
            lockfile: pin.lockfile.clone(),
        })
}

/// The installed agent whose short name, its manifest `name`, is `name`.
///
/// # Errors
///
/// As [`installed_named`] gives them, and `store_corrupt` when the store no longer has the
/// package its installed reference holds.
pub(crate) fn by_short_name(store: &Store, name: &str) -> Result<Option<StoredAgent>, OpError> {
    let Some(record) = installed_named(store, name)? else {
        return Ok(None);
    };
    let Some(held) = &record.installed else {
        return Ok(None);
    };
    let package = store
        .package(&held.digest)?
        .ok_or_else(|| missing_package(&record.identity, &held.digest))?;
    let commit = record
        .packages
        .get(&held.digest)
        .and_then(|entry| entry.commit.as_deref());
    Ok(Some(StoredAgent {
        reference: pinned_reference(&record.identity, &held.digest, commit),
        identity: record.identity.clone(),
        package,
        held_by: HeldBy::Installed,
    }))
}

/// The record of the installed agent whose short name, its manifest `name`, is `name`, found
/// from the reference records alone, so a package the store lost does not hide it.
///
/// # Errors
///
/// `agent_ambiguous` when several installed references have it, one package under two
/// identities counting twice, with the installed references sorted in the message and in
/// `details.references`; and the errors of reading the records.
pub(crate) fn installed_named(
    store: &Store,
    name: &str,
) -> Result<Option<ReferenceRecord>, OpError> {
    let mut found: Vec<ReferenceRecord> = store
        .reference_records()?
        .into_iter()
        .filter(|record| {
            record
                .installed
                .as_ref()
                .and_then(|held| record.packages.get(&held.digest))
                .and_then(|entry| entry.name.as_ref())
                .is_some_and(|entry| entry.as_str() == name)
        })
        .collect();
    if found.len() > 1 {
        let mut references: Vec<String> = found
            .iter()
            .filter_map(|record| {
                let held = record.installed.as_ref()?;
                Some(installed_reference(&record.identity, &held.key))
            })
            .collect();
        references.sort();
        let shown: Vec<String> = references
            .iter()
            .map(|reference| Untrusted(reference).to_string())
            .collect();
        return Err(OpError::new(
            ErrorCode::AgentAmbiguous,
            format!(
                "{} names several agents; run one by its full reference: {}",
                Untrusted(name),
                shown.join(", ")
            ),
        )
        .with_details(json!({ "references": references })));
    }
    Ok(found.pop())
}

/// The pins `matches` picks, each as its pinned reference and its lockfile.
///
/// # Errors
///
/// The errors of reading the records.
pub(crate) fn pins_of(
    store: &Store,
    matches: impl Fn(&ReferenceRecord, &Pin) -> bool,
) -> Result<Vec<(String, PathBuf)>, OpError> {
    let mut pins = Vec::new();
    for record in store.reference_records()? {
        pins.extend(record_pins(&record, |pin| matches(&record, pin)));
    }
    Ok(pins)
}

/// The pins of `record` that `matches` picks, each as its pinned reference and its lockfile.
pub(crate) fn record_pins(
    record: &ReferenceRecord,
    matches: impl Fn(&Pin) -> bool,
) -> Vec<(String, PathBuf)> {
    record
        .pins
        .iter()
        .filter(|pin| matches(pin))
        .map(|pin| {
            let commit = record
                .packages
                .get(&pin.digest)
                .and_then(|entry| entry.commit.as_deref());
            (
                pinned_reference(&record.identity, &pin.digest, commit),
                pin.lockfile.clone(),
            )
        })
        .collect()
}

/// The refusal of the bare name `name` when no local name and no installed agent has it:
/// `agent_not_found` listing the pins of an agent with that short name, with no step, since no
/// command removes a pin its lockfile still names; otherwise `name_not_found` with the step
/// `pandra agent list`. The errors of reading the records come as they are.
pub(crate) fn bare_name_not_found(cx: &Context, store: &Store, name: LocalName) -> OpError {
    let pins = pins_of(store, |record, pin| {
        record
            .packages
            .get(&pin.digest)
            .and_then(|entry| entry.name.as_ref())
            .is_some_and(|entry| entry.as_str() == name.as_str())
    });
    match pins {
        Err(error) => error,
        Ok(pins) if !pins.is_empty() => not_installed(name.as_str(), &pins),
        Ok(_) => with_list_step(cx, StoreError::NameNotFound { name }.into()),
    }
}

/// The refusal of `input`, which nothing installed names while `pins` hold it: `agent_not_found`
/// listing each pin in the message and in `details.pins`. A command adds its steps through
/// [`super::with_reference_steps`].
pub(crate) fn not_installed(input: &str, pins: &[(String, PathBuf)]) -> OpError {
    let shown: Vec<String> = pins
        .iter()
        .map(|(reference, lockfile)| {
            format!(
                "{} (pinned by {})",
                Untrusted(reference),
                Escaped(lockfile.display())
            )
        })
        .collect();
    let details: Vec<Value> = pins
        .iter()
        .map(|(reference, lockfile)| {
            json!({ "reference": reference, "lockfile": lockfile.to_string_lossy() })
        })
        .collect();
    OpError::new(
        ErrorCode::AgentNotFound,
        format!(
            "{} is not installed; a lockfile pins it: {}",
            Untrusted(input),
            shown.join(", ")
        ),
    )
    .with_details(json!({ "pins": details }))
}

/// `error`, the refusal of a reference the store has not installed, with the steps that name what
/// the store holds instead, which `taker` may take: the command `step` builds with the installed
/// reference that `details.installed` names; else with the pinned reference of
/// [`not_installed`]'s pins, or `AGENT` when several pins hold the agent, then `pandra pull` with
/// it; `error` as it is for any other refusal.
pub(crate) fn with_installed_steps(
    error: OpError,
    step: impl FnOnce(&str) -> CommandLine,
    taker: StepTaker,
) -> OpError {
    let needs_user = taker == StepTaker::User;
    let installed = error
        .details()
        .and_then(|details| details.get("installed"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(installed) = installed {
        let command = step(&installed);
        return error.with_remediation(Remediation {
            command,
            needs_user,
            description: "use the installed reference".to_owned(),
        });
    }
    let pins: Vec<&str> = error
        .details()
        .and_then(|details| details.get("pins"))
        .and_then(Value::as_array)
        .map_or_default(|pins| {
            pins.iter()
                .filter_map(|pin| pin.get("reference").and_then(Value::as_str))
                .collect()
        });
    let reference = match pins.as_slice() {
        [] => return error,
        [one] => (*one).to_owned(),
        _ => REFERENCE_PLACEHOLDER.to_owned(),
    };
    let command = step(&reference);
    error
        .with_remediation(Remediation {
            command,
            needs_user,
            description: "use the pinned package".to_owned(),
        })
        .with_remediation(Remediation {
            command: CommandLine::new(["pandra", "pull", reference.as_str()]),
            needs_user: false,
            description: "install it".to_owned(),
        })
}

/// The refusal of the remote reference `input`, which resolved to nothing the store installed or
/// pinned: `agent_not_found` naming the identity's installed reference in the message and in
/// `details.installed`, else [`not_installed`] with the identity's pins; none when the store
/// neither installed nor pinned the identity, which the caller refuses its own way. A command
/// adds its steps through [`super::with_reference_steps`].
pub(crate) fn installed_instead(cx: &Context, input: &str) -> Option<OpError> {
    let identity = match Reference::parse(input) {
        Ok(Reference::Oci(oci)) => Identity::of_oci(&oci),
        Ok(Reference::Git(git)) => Identity::of_git(&git),
        _ => return None,
    };
    let record = match Store::read_only(cx.dirs()).reference_record(&identity) {
        Ok(Some(record)) => record,
        Ok(None) => return None,
        Err(error) => return Some(error.into()),
    };
    if let Some(held) = &record.installed {
        let installed = installed_reference(&identity, &held.key);
        let error = OpError::new(
            ErrorCode::AgentNotFound,
            format!(
                "{} is not installed; {} is installed under {}",
                Untrusted(input),
                Untrusted(identity.to_string()),
                Untrusted(&installed)
            ),
        );
        return Some(error.with_details(json!({ "installed": installed })));
    }
    let pins = record_pins(&record, |_| true);
    if pins.is_empty() {
        return None;
    }
    Some(not_installed(input, &pins))
}

/// The refusal of a remote reference the store has not installed, as [`installed_instead`]
/// gives it, else `agent_not_found` with the step that pulls it.
pub(crate) fn not_installed_remote(cx: &Context, input: &str) -> OpError {
    installed_instead(cx, input).unwrap_or_else(|| super::not_in_store(input))
}

/// The warning that `name`, the short name of `identity`'s agent, is also another installed
/// agent's short name or a local name, naming them in `details.references`: the other installed
/// references, then the local name. For a local name `identity`, the installed agents are the ones
/// that now run only by their full reference. `records` are the store's reference records.
pub(crate) fn shared_names(
    records: &[ReferenceRecord],
    names: &LocalNames,
    identity: &Identity,
    name: &str,
) -> Option<Issue> {
    let mut references = Vec::new();
    for record in records {
        let Some(held) = &record.installed else {
            continue;
        };
        let same_name = record
            .packages
            .get(&held.digest)
            .and_then(|entry| entry.name.as_ref())
            .is_some_and(|entry| entry.as_str() == name);
        if same_name && record.identity != *identity {
            references.push(installed_reference(&record.identity, &held.key));
        }
    }
    references.sort();
    let shown = |references: &[String]| {
        references
            .iter()
            .map(|reference| Untrusted(reference).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let local = LocalName::try_new(name)
        .ok()
        .filter(|local| names.get(local).is_some());
    let message = match (identity, &local, references.is_empty()) {
        (Identity::LocalName(_), _, true) | (_, None, true) => return None,
        (Identity::LocalName(_), _, false) => format!(
            "{} is also the name of {}, which now runs only by its full reference",
            Untrusted(name),
            shown(&references)
        ),
        (_, Some(_), _) => format!(
            "{} is also a local name, which wins; run {} by its full reference",
            Untrusted(name),
            Untrusted(identity.to_string())
        ),
        (_, None, false) => format!(
            "{} is also the name of {}; run {} by its full reference",
            Untrusted(name),
            shown(&references),
            Untrusted(identity.to_string())
        ),
    };
    if !matches!(identity, Identity::LocalName(_)) {
        references.extend(local.map(|local| local.as_str().to_owned()));
    }
    Some(Issue {
        code: IssueCode::NameShared,
        message,
        details: Some(json!({ "references": references })),
    })
}
