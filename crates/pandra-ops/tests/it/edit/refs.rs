//! `--tag`, `--branch`, and `--rev` beside `SOURCE`.

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::AddSource;
use pandra_project::GitRef;
use pandra_protocol::{ComponentKind, ErrorCode};

use super::{add_in, definition, tdd};

/// `--tag`, `--branch`, and `--rev` belong to `--git`: beside `SOURCE` they are refused before
/// anything is fetched or written, with the `--git` form only for a repository that names no ref,
/// and a source that cannot be read gets its own error. The message never repeats `SOURCE`, which
/// can carry a signed query or a password.
#[tokio::test]
async fn a_ref_beside_source_is_refused_before_any_change() {
    let fixture = Fixture::new();
    fixture.define("");
    let before = definition(&fixture);
    let repository = fixture.git_url();
    let rows = [
        (
            "a repository without a ref",
            ComponentKind::Skill,
            format!("{repository}//skills/tdd"),
            "--tag applies only to --git, not to SOURCE",
            vec![format!(
                "pandra add --git {repository} --path skills/tdd --tag v1 --skill tdd"
            )],
        ),
        (
            "a reference with a ref",
            ComponentKind::Skill,
            tdd(&fixture, "v1"),
            "SOURCE names its ref already",
            Vec::new(),
        ),
        (
            "a local directory",
            ComponentKind::Skill,
            "./skills/tdd".to_owned(),
            "SOURCE is a local path",
            Vec::new(),
        ),
        (
            "a signed download",
            ComponentKind::Skill,
            "https://downloads.example/tdd.tar.gz?X-Amz-Signature=SIGNED".to_owned(),
            "SOURCE is an HTTPS download",
            Vec::new(),
        ),
        (
            "an OCI base",
            ComponentKind::Base,
            "ghcr.io/acme/reviewer".to_owned(),
            "SOURCE is an OCI reference",
            Vec::new(),
        ),
        (
            "a pinned OCI base",
            ComponentKind::Base,
            "ghcr.io/acme/reviewer:v1".to_owned(),
            "SOURCE is an OCI reference",
            Vec::new(),
        ),
        (
            "a source that cannot be read",
            ComponentKind::Skill,
            format!("{repository}?tab=readme"),
            "a skill is a directory",
            Vec::new(),
        ),
    ];

    for (case, kind, text, says, steps) in rows {
        let source = AddSource::Input {
            text,
            path: None,
            git_ref: Some(GitRef::Tag("v1".to_owned())),
        };
        let error = add_in(&fixture, NetworkMode::Online, source, kind, &["tdd"])
            .await
            .expect_err(case);

        assert_eq!(error.code(), ErrorCode::UsageError, "{case}");
        let object = error.to_error_object();
        assert!(object.message.contains(says), "{case}: {}", object.message);
        assert!(
            !object.message.contains("SIGNED"),
            "{case}: {}",
            object.message
        );
        let commands: Vec<String> = object
            .remediation
            .into_iter()
            .filter_map(|step| step.command)
            .collect();
        assert_eq!(commands, steps, "{case}");
    }
    assert_eq!(definition(&fixture), before);
    assert_eq!(fixture.server.requests().len(), 0, "no request");
}

/// The `--git` form of an offline command stays offline.
#[tokio::test]
async fn the_git_form_of_an_offline_add_is_offline() {
    let fixture = Fixture::new();
    fixture.define("");
    let repository = fixture.git_url();
    let source = AddSource::Input {
        text: format!("{repository}//skills/tdd"),
        path: None,
        git_ref: Some(GitRef::Tag("v1".to_owned())),
    };

    let error = add_in(
        &fixture,
        NetworkMode::Offline,
        source,
        ComponentKind::Skill,
        &["tdd"],
    )
    .await
    .expect_err("a ref beside SOURCE");

    let commands: Vec<String> = (error.to_error_object().remediation.into_iter())
        .filter_map(|step| step.command)
        .collect();
    assert_eq!(
        commands,
        [format!(
            "pandra add --git {repository} --path skills/tdd --tag v1 --skill tdd --offline"
        )]
    );
}
