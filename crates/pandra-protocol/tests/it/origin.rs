//! How a dry run names where a value came from.

use pandra_protocol::{ValueOrigin, ValueOriginKind};

fn guild_origin(kind: ValueOriginKind, key: &str) -> ValueOrigin {
    ValueOrigin {
        kind,
        key: Some(key.to_owned()),
        file: Some("/w/pandra-guild.toml".to_owned()),
        line: Some(12),
    }
}

#[test]
fn a_guild_origin_reads_as_the_profile_or_the_member() {
    for (label, kind, key, word) in [
        (
            "a profile",
            ValueOriginKind::Profile,
            "profiles.cross-review.members.second-reviewer.harness",
            "profile cross-review",
        ),
        (
            "a control character in the name",
            ValueOriginKind::Profile,
            "profiles.cross\u{1b}review.members.second-reviewer.harness",
            "profile cross\\u{1b}review",
        ),
        (
            "a member",
            ValueOriginKind::Member,
            "members.second-reviewer.preload-skills",
            "member second-reviewer",
        ),
    ] {
        assert_eq!(guild_origin(kind, key).word(), word, "{label}");
    }
}
