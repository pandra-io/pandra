use pandra_protocol::{
    NetworkDestination, NetworkPreset, NetworkSection, PolicyDocument, PolicyRefused,
    RefusedDestination, SavedPolicy,
};

use super::*;

/// A document with two destinations and, while the run `run_id` uses the disk, one refusal.
fn document(run_id: Option<&str>, beyond: u64) -> PolicyDocument {
    let run_id = run_id.map(|id| id.parse().expect("an ID"));
    let destination = |destination: &str, source: &str| NetworkDestination {
        destination: destination.to_owned(),
        source: source.to_owned(),
        origin: None,
    };
    PolicyDocument {
        schema_version: "1.0".to_owned(),
        session_id: "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6".parse().expect("an ID"),
        run_id,
        network: Some(NetworkSection {
            preset: NetworkPreset::Minimal,
            destinations: vec![
                destination("api.anthropic.com:443", "model"),
                destination("example.com:443", "approved for the session"),
            ],
            publish: Vec::new(),
        }),
        destinations_beyond_limit: beyond,
        refused: PolicyRefused {
            destinations: if run_id.is_some() {
                vec![RefusedDestination {
                    host: "registry.npmjs.org".to_owned(),
                    port: None,
                    allow_command: Some(
                        "pandra policy allow host 9f2c4e1a7b3d registry.npmjs.org".to_owned(),
                    ),
                }]
            } else {
                Vec::new()
            },
            refused_beyond_limit: 0,
        },
        saved: None,
        warnings: Vec::new(),
    }
}

#[test]
fn policy_list_shows_the_plans_sections() {
    let rows = [
        (
            "running",
            document(Some("0123456789abcdef0123456789abcdef"), 0),
            "Policy of session 9f2c4e1a7b3d (running)

Network     minimal
  api.anthropic.com:443  model
  example.com:443        approved for the session

refused 1 destination:
  registry.npmjs.org
    To allow it for this session:
      pandra policy allow host 9f2c4e1a7b3d registry.npmjs.org
",
        ),
        (
            "cut",
            document(None, 3),
            "Policy of session 9f2c4e1a7b3d (not running; what a resume would start with)

Network     minimal
  api.anthropic.com:443  model
  example.com:443        approved for the session
  and 3 more destinations
",
        ),
    ];
    for (row, document, expected) in rows {
        assert_eq!(list_text(&document), expected, "{row}");
    }
}

/// A save that failed after the change prints what was allowed from its details; another error
/// prints nothing.
#[test]
fn a_failed_save_prints_what_was_allowed() {
    let failed = OpError::new(
        pandra_protocol::ErrorCode::ConfigurationInvalid,
        "allowed for the session, but not saved: m",
    )
    .with_details(serde_json::json!({ "allowed": ["example.com:443", "b.test:8443"] }));
    let other = OpError::usage("m");

    assert_eq!(
        not_saved_lines(&failed),
        "allowed example.com:443\nallowed b.test:8443\n"
    );
    assert_eq!(not_saved_lines(&other), "");
}

/// `--save`'s line names the table as the configuration file spells it, its quotes kept.
#[test]
fn a_save_names_the_table_as_written() {
    let mut saved = document(None, 0);
    saved.saved = Some(SavedPolicy {
        file: "/home/o/.config/pandra/config.toml".to_owned(),
        table: "agents.\"/home/o/app\".policy".to_owned(),
    });

    assert_eq!(
        allowed_text(&saved, &["example.org".to_owned()]),
        "allowed example.org:443\nsaved to /home/o/.config/pandra/config.toml [agents.\"/home/o/app\".policy]\n"
    );
}

/// `policy remove host` names each destination as the session kept it, with its port.
#[test]
fn a_removal_names_each_destination_with_its_port() {
    assert_eq!(
        removed_text(&["example.org".to_owned(), "10.0.0.5:8080".to_owned()]),
        "removed example.org:443\nremoved 10.0.0.5:8080\n"
    );
}
