//! `pandra config mcp set --package` of a package the public registry lacks.

use pandra_mcp::PackageKind;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Confirmations, ContextOptions, Interaction, McpSetRequest, ReplacementRequest,
    ServerChangeRequest, config_mcp_set,
};
use pandra_protocol::{CommandLine, ErrorCode};
use pandra_test_support::{MissingPackages, hermetic_env};

use super::{Fixture, secret, set};

/// A package without a version that the public registry lacks, as one a private registry holds
/// is, gets the whole command with `VERSION`, left to the user since it allows the server; the
/// file named by `--config-file` is not written.
#[tokio::test]
async fn an_unpinned_package_another_registry_holds_gives_the_version_step() {
    let f = Fixture::new().await;
    let registries = MissingPackages::start();
    let mut vars = hermetic_env(f.base.path());
    vars.extend(registries.vars().map(|(name, value)| (name.into(), value)));
    let cx = ContextBuilder::new(f.project())
        .vars(vars)
        .options(ContextOptions {
            interaction: Interaction::NonInteractive,
            confirmations: Confirmations::AssumeYes,
            config_file: Some(f.file()),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context");
    let before = f.text();

    let error = config_mcp_set(
        &cx,
        McpSetRequest {
            change: Some(ServerChangeRequest::Replace(ReplacementRequest::Package {
                kind: PackageKind::Npm,
                name: "@acme/slack-mcp".to_owned(),
                version: None,
                env: vec![("SLACK_TOKEN".to_owned(), "{token}".to_owned())],
                args: vec!["--stdio".to_owned()],
            })),
            secrets: vec![("token".to_owned(), secret("slack-token"))],
            ..set("corp-slack", "notifier", "slack")
        },
    )
    .await
    .expect_err("no such package");

    let file = f.file().to_str().expect("UTF-8").to_owned();
    let step = CommandLine::new([
        "pandra",
        "--config-file",
        &file,
        "config",
        "mcp",
        "set",
        "corp-slack",
        "--agent",
        "notifier",
        "--server",
        "slack",
        "--secret",
        "token=slack-token",
        "--package",
        "npm:@acme/slack-mcp@VERSION",
        "--server-env",
        "SLACK_TOKEN={token}",
        "--",
        "--stdio",
    ]);
    let object = error.to_error_object();
    assert_eq!(
        (object.code, object.message.as_str()),
        (
            ErrorCode::SourceInvalid,
            "npm:@acme/slack-mcp: the package does not exist on registry.npmjs.org"
        )
    );
    assert!(error.offers(&step), "{:?}", object.remediation);
    assert_eq!(
        object
            .remediation
            .iter()
            .map(|step| (step.needs_user, step.description.as_str()))
            .collect::<Vec<_>>(),
        [(
            true,
            "give the exact version of a package from another registry"
        )]
    );
    assert_eq!(f.text(), before);
}
