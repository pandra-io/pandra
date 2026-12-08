//! `agent untrust` of an approval this version cannot read because a later Pandra changed a field.

use std::collections::BTreeMap;
use std::fs;

use pandra_package::Digest;
use pandra_protocol::{ApprovalEntry, ApprovalKind};
use pandra_state::ApprovalSubject;
use pandra_test_support::TempDir;

use super::{approve_by_hand, context, oci, project};

#[test]
fn untrust_removes_an_approval_of_an_older_form() {
    struct Row {
        label: &'static str,
        subject: ApprovalSubject,
        /// The approval's file under the data directory.
        file: String,
        reference: String,
        entry: ApprovalEntry,
    }
    let digest = Digest::sha256(b"approved");
    let source = Digest::sha256(oci().kind_key().as_bytes()).hex();
    let rows = [
        Row {
            label: "a source",
            subject: ApprovalSubject::Source(oci()),
            file: format!("approvals/sources/{source}.json"),
            reference: "ghcr.io/acme/reviewer".to_owned(),
            entry: ApprovalEntry {
                subject: "ghcr.io/acme/reviewer".to_owned(),
                kind: ApprovalKind::Source,
                approved_digest: None,
                approved_at: None,
            },
        },
        Row {
            label: "a digest",
            subject: ApprovalSubject::Digest(digest),
            file: format!("approvals/digests/{}.json", digest.hex()),
            reference: digest.to_string(),
            entry: ApprovalEntry {
                subject: digest.to_string(),
                kind: ApprovalKind::Digest,
                approved_digest: None,
                approved_at: None,
            },
        },
    ];
    for row in rows {
        let temp = TempDir::new();
        let dir = project(&temp, "");
        let cx = context(&temp, &dir);
        approve_by_hand(&cx, row.subject, digest, BTreeMap::new());
        let file = cx.dirs().data_dir().join(&row.file);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).expect("read the approval")).expect("JSON");
        value["approved_at"] = serde_json::json!(5);
        fs::write(&file, serde_json::to_vec(&value).expect("JSON")).expect("write the approval");

        let document = crate::common::block_on(pandra_ops::agent_untrust(
            &cx,
            pandra_ops::UntrustRequest {
                reference: row.reference,
            },
        ))
        .unwrap_or_else(|error| panic!("{}: {error:?}", row.label));

        assert_eq!(document.removed, Some(row.entry), "{}", row.label);
        assert!(!file.exists(), "{}: the record is deleted", row.label);
    }
}
