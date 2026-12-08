//! An unusable store record: the error names its file, and the step that removes it when a
//! command can give one.

use super::*;

/// A step's command and description.
type Step = (&'static str, &'static str);

/// An unusable store record is `record_invalid` with its file in `details.record`; one of an older
/// form gives the step that removes it, and a damaged one the step that deletes its file.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table lists every kind of unusable store record"
)]
fn store_record_errors_name_the_record_and_its_step() {
    let path = || PathBuf::from("/d/store/x.json");
    let older = |kind| {
        StoreError::OlderForm(OlderRecord {
            path: path(),
            reason: "invalid type".to_owned(),
            kind,
        })
    };
    let damaged = |kind| {
        StoreError::Damaged(DamagedRecord {
            path: path(),
            reason: "expected value".to_owned(),
            kind,
        })
    };
    let identity = || Identity::Oci("ghcr.io/acme/x".to_owned());
    let rows: Vec<(&str, StoreError, Option<Step>)> = vec![
        (
            "a record a newer Pandra wrote",
            StoreError::Newer {
                record: path(),
                version: 2,
            },
            None,
        ),
        (
            "a record that is not one of its kind",
            StoreError::InvalidRecord {
                record: path(),
                reason: "truncated".to_owned(),
            },
            None,
        ),
        (
            "a directory in the record's place",
            StoreError::NotRegular {
                record: path(),
                directory: true,
            },
            None,
        ),
        (
            "local names of an older form",
            older(OlderKind::Names(vec![
                LocalName::try_new("a").expect("a name"),
                LocalName::try_new("b").expect("a name"),
            ])),
            Some((
                "pandra agent remove --force a b",
                "remove the local names whose entries this version cannot use",
            )),
        ),
        (
            "a remote identity's record of an older form",
            older(OlderKind::Reference(identity())),
            Some((
                "pandra agent remove --force ghcr.io/acme/x",
                "remove the remote agent's record, with its installed reference and pins",
            )),
        ),
        (
            "a source approval of an older form",
            older(OlderKind::Approval(ApprovalSubject::Source(identity()))),
            Some(("pandra agent untrust ghcr.io/acme/x", "remove the approval")),
        ),
        (
            "a digest approval of an older form",
            older(OlderKind::Approval(ApprovalSubject::Digest(
                Digest::from_bytes([0xab; 32]),
            ))),
            Some((
                "pandra agent untrust sha256:abababababababababababababababababababababababababababababababab",
                "remove the approval",
            )),
        ),
        (
            "a damaged local names' record",
            damaged(StoreRecord::Names),
            Some((
                "rm -- /d/store/x.json",
                "delete the local names' record, which removes every local name; `pandra build` names each project's agent again, and a name `pandra agent load --name` gave needs that command again",
            )),
        ),
        (
            "a damaged remote identity's record",
            damaged(StoreRecord::Reference),
            Some((
                "rm -- /d/store/x.json",
                "delete the remote agent's record, which removes its installed reference and pins; `pandra pull` installs it again, and the next fetch for each lockfile pins it again",
            )),
        ),
        (
            "a damaged approval",
            damaged(StoreRecord::Approval),
            Some((
                "rm -- /d/store/x.json",
                "delete the approval, which `pandra agent trust` gives again",
            )),
        ),
    ];
    for (name, error, steps) in rows {
        let error = OpError::from(error);
        let object = error.to_error_object();
        let shown: Vec<(String, String)> = object
            .remediation
            .iter()
            .map(|step| {
                (
                    step.command.clone().unwrap_or_default(),
                    step.description.clone(),
                )
            })
            .collect();
        let expected: Vec<(String, String)> = steps
            .into_iter()
            .map(|(command, description)| (command.to_owned(), description.to_owned()))
            .collect();
        assert_eq!(
            (object.code, object.details, shown),
            (
                ErrorCode::RecordInvalid,
                Some(json!({"record": "/d/store/x.json"})),
                expected
            ),
            "{name}"
        );
    }
}

#[test]
fn a_directory_in_a_store_record_s_place_is_one_pandra_did_not_write() {
    let error = OpError::from(StoreError::NotRegular {
        record: PathBuf::from("/d/store/names.json"),
        directory: true,
    });

    assert_eq!(
        error.to_string(),
        "/d/store/names.json: the record cannot be used: it is a directory, which Pandra did not write"
    );
}

/// A step's text cannot give a path that is not UTF-8 as it is, and its lossy spelling could name
/// another file, so the error names the record and gives no step.
#[cfg(unix)]
#[test]
fn a_damaged_record_whose_path_is_not_utf8_gives_no_step() {
    use std::os::unix::ffi::OsStrExt;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/d/\xff/store/names.json"));

    let object = OpError::from(StoreError::Damaged(DamagedRecord {
        path,
        reason: "expected value".to_owned(),
        kind: StoreRecord::Names,
    }))
    .to_error_object();

    assert_eq!(
        (object.code, object.remediation),
        (ErrorCode::RecordInvalid, Vec::new())
    );
}
