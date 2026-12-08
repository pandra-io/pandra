//! `policy allow host --save`: the approval is made first, then kept in `allow-hosts` of the
//! session's agent's `policy` table, with the file's text kept and never past a run's bound.

use pandra_ops::{PolicyAllowHost, SavePolicy, policy_allow_host_in};
use pandra_protocol::{ErrorCode, IssueCode, PolicyDocument, SessionId};
use pandra_test_support::TempDir;

use super::{disk_policy, finished_run, fixture};
use crate::common::runs::RunFixture;

/// `policy allow host SESSION DESTINATION --save` in `cx`.
async fn save_in(
    f: &RunFixture,
    cx: &pandra_ops::Context,
    session: &SessionId,
    destination: &str,
) -> Result<PolicyDocument, pandra_ops::OpError> {
    let request = PolicyAllowHost {
        session: session.to_string(),
        destinations: vec![destination.to_owned()],
        save: SavePolicy::Configuration,
    };
    policy_allow_host_in(cx, request, f.temp.path()).await
}

/// [`save_in`] in `f`'s context.
async fn save(
    f: &RunFixture,
    session: &SessionId,
    destination: &str,
) -> Result<PolicyDocument, pandra_ops::OpError> {
    save_in(f, &f.context(&[]), session, destination).await
}

/// The configuration file of `f`.
fn config_file(f: &RunFixture) -> std::path::PathBuf {
    f.options().config_file.expect("a configuration file")
}

/// An idle VM session of `f` whose configuration is the staged one with `extra` after it, and
/// the text written.
async fn session_with(f: &RunFixture, extra: &str) -> (SessionId, String) {
    let session = finished_run(f).await;
    let staged = std::fs::read_to_string(config_file(f)).expect("the configuration");
    let text = format!("{staged}\n{extra}");
    std::fs::write(config_file(f), &text).expect("the configuration");
    (session, text)
}

/// `--save` appends to the agent's `allow-hosts`, once, and leaves every other byte of the file;
/// a file without the table gets it, and a table written inline gains the entry.
#[tokio::test]
async fn save_writes_the_agents_table() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let identity = f.identity();
    let header = format!(
        "# Kept as written.\n[agents.\"{identity}\".policy]\nallow-hosts = [\"a.example.com\"] # mine\n\n[agents.other.policy]\nallow-hosts = [\"z.example.com\"]\n"
    );
    let (session, before) = session_with(&f, &header).await;

    let first = save(&f, &session, "b.example.com").await.expect("saved");
    save(&f, &session, "b.example.com")
        .await
        .expect("saved again");
    // The list holds `a.example.com`, which is `a.example.com:443` written without its port.
    save(&f, &session, "a.example.com:443")
        .await
        .expect("saved, listed already");

    let after = std::fs::read_to_string(config_file(&f)).expect("the configuration");
    assert_eq!(
        after,
        before.replace(
            "[\"a.example.com\"] # mine",
            "[\"a.example.com\", \"b.example.com:443\"] # mine"
        )
    );
    let saved = first.saved.expect("saved");
    assert_eq!(
        (saved.file, saved.table),
        (
            config_file(&f).to_string_lossy().into_owned(),
            format!("agents.\"{identity}\".policy")
        )
    );

    for (row, extra, expected) in [
        (
            "no table",
            String::new(),
            format!("[agents.\"{identity}\"]\npolicy.allow-hosts = [\"c.example.com:443\"]\n"),
        ),
        (
            "inline",
            format!("[agents.\"{identity}\"]\npolicy = {{ allow-hosts = [\"a.example.com\"] }}\n"),
            format!(
                "[agents.\"{identity}\"]\npolicy = {{ allow-hosts = [\"a.example.com\", \"c.example.com:443\"] }}\n"
            ),
        ),
    ] {
        let staged = format!(
            "{}\n",
            before
                .split('#')
                .next()
                .expect("the staged lines")
                .trim_end()
        );
        std::fs::write(config_file(&f), format!("{staged}\n{extra}")).expect("the configuration");

        save(&f, &session, "c.example.com").await.expect(row);

        let after = std::fs::read_to_string(config_file(&f)).expect("the configuration");
        assert!(after.starts_with(&staged), "{row}: {after}");
        assert_eq!(after[staged.len()..].trim(), expected.trim(), "{row}");
    }
}

/// A save after which a run of the agent would add more than 1,024 destinations, counting both
/// `policy` tables and the hosts of its tokens, is refused and writes nothing; the approval stays.
#[tokio::test]
async fn save_stops_at_the_run_bound() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let identity = f.identity();
    let hosts = |prefix: &str, count: usize| -> String {
        (0..count)
            .map(|index| format!("\"{prefix}{index}.example.com\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let extra = format!(
        "[policy]\nallow-hosts = [{}]\n\n[agents.\"{identity}\".policy]\nallow-hosts = [{}]\n\n[secrets.gh]\ncommand = \"printf t\"\n\n[vm.tokens.t]\nsecret = \"gh\"\nhosts = [\"t0.example.com\", \"t1.example.com\", \"t2.example.com\"]\n",
        hosts("c", 1000),
        hosts("a", 20)
    );
    let (session, _) = session_with(&f, &extra).await;

    save(&f, &session, "one.example.com")
        .await
        .expect("1,024 together");
    let before = std::fs::read_to_string(config_file(&f)).expect("the configuration");
    let error = save(&f, &session, "two.example.com")
        .await
        .expect_err("1,025 together");

    assert_eq!(error.code(), ErrorCode::ConfigurationInvalid);
    assert!(
        error
            .to_string()
            .starts_with("allowed for the session, but not saved: "),
        "{error}"
    );
    let issues = error.to_error_object().issues;
    assert_eq!(
        issues.iter().map(|issue| issue.code).collect::<Vec<_>>(),
        [IssueCode::ValueInvalid]
    );
    assert!(
        disk_policy(&f, &session)
            .allowed_hosts
            .contains("two.example.com:443")
    );
    assert_eq!(
        std::fs::read_to_string(config_file(&f)).expect("the configuration"),
        before
    );
}

/// `--save` without a configuration file is refused before anything is allowed.
#[tokio::test]
async fn save_without_a_configuration_file_changes_nothing() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    let cx = f.context_with(
        pandra_ops::ContextOptions {
            no_config: true,
            config_file: None,
            ..f.options()
        },
        &[],
    );

    let error = save_in(&f, &cx, &session, "example.com")
        .await
        .expect_err("no file");

    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(
        disk_policy(&f, &session),
        pandra_state::DiskPolicy::default()
    );
}

/// A save that fails after the approval reports both: its message says the destinations were
/// allowed, its details list them, and the file is unchanged.
#[tokio::test]
async fn a_failed_save_keeps_the_approval() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let identity = f.identity();
    let (session, before) = session_with(
        &f,
        &format!("[agents.\"{identity}\".policy]\nallow-hosts = \"a.example.com\"\n"),
    )
    .await;

    let error = save(&f, &session, "example.com")
        .await
        .expect_err("not a list");

    assert!(
        error
            .to_string()
            .starts_with("allowed for the session, but not saved: "),
        "{error}"
    );
    assert_eq!(
        error.to_error_object().details,
        Some(serde_json::json!({ "allowed": ["example.com:443"] }))
    );
    assert!(
        disk_policy(&f, &session)
            .allowed_hosts
            .contains("example.com:443")
    );
    assert_eq!(
        std::fs::read_to_string(config_file(&f)).expect("the configuration"),
        before
    );
}
