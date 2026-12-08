//! The user's Git identity from the host's global configuration.

use std::fs;

use pandra_git::{GitIdentity, global_identity};
use pandra_test_support::{TempDir, git_env};

/// The identity comes from an included file, and nothing else of the configuration does: not
/// an alias, the hooks' path, or the signing key.
#[test]
fn the_identity_follows_includes_and_takes_nothing_else() {
    let home = TempDir::new();
    fs::write(
        home.path().join("identity.gitconfig"),
        "[user]\n\tname = A \"B\" C\n\temail = a@example.test\n",
    )
    .expect("write the included file");
    fs::write(
        home.path().join(".gitconfig"),
        "[alias]\n\tco = checkout\n[core]\n\thooksPath = /tmp/hooks\n[user]\n\tsigningkey = ABC123\n[include]\n\tpath = identity.gitconfig\n",
    )
    .expect("write the configuration");

    let identity = global_identity(&git_env(home.path())).expect("read");

    assert_eq!(
        identity,
        GitIdentity {
            name: Some("A B C".to_owned()),
            email: Some("a@example.test".to_owned()),
        }
    );
}

/// A configuration without the keys, and no configuration at all, give no identity.
#[test]
fn no_keys_give_no_identity() {
    for (row, config) in [
        ("without the keys", Some("[alias]\n\tco = checkout\n")),
        ("without a file", None),
    ] {
        let home = TempDir::new();
        if let Some(config) = config {
            fs::write(home.path().join(".gitconfig"), config).expect("write");
        }

        let identity = global_identity(&git_env(home.path())).expect("read");

        assert_eq!(identity, GitIdentity::default(), "{row}");
    }
}
