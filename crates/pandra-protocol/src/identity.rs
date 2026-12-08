//! Agent identities: what settings, allowed servers, and sessions are keyed by.

use std::fmt;

use pandra_package::RECOGNIZED_GIT_HOSTS;
use serde::{Serialize, Serializer};

use crate::git_url::{OWNER_NAME_HOSTS, SUBDIR_SEPARATOR, is_host_in};
use crate::reference::is_host;
use crate::{GitReference, LocalName, OciReference};

/// The identity of an agent, which depends on how the agent is referenced, never on its version.
///
/// Its text, what `Display` writes, is the identity as Pandra shows it: the key of the agent's
/// `[agents."<identity>"]` table in the configuration, and what JSON holds. Records keep the stored
/// form, which separates a Git subdirectory with `//` on every host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Identity {
    /// A package stored by `pandra build` or `pandra agent load`, by its local name.
    LocalName(LocalName),
    /// A project directory or a package file, by its canonical path.
    LocalPath(String),
    /// An OCI repository without tag or digest, such as `ghcr.io/acme/reviewer`.
    Oci(String),
    /// A Git repository and subdirectory, stored as `github.com/acme/agents//reviewer` and shown
    /// as `github.com/acme/agents/reviewer` where the host's repositories are always `owner/name`.
    Git(String),
}

impl Identity {
    /// The identity of an OCI reference: `registry/repository` as the parser normalized them
    /// (a lowercase host, `docker.io` for Docker Hub), without tag or digest.
    pub fn of_oci(reference: &OciReference) -> Identity {
        Identity::Oci(format!("{}/{}", reference.registry, reference.repository))
    }

    /// The identity of a Git reference: the repository's identity key, then `//<subdir>` when
    /// the agent is in a subdirectory; never its ref.
    pub fn of_git(reference: &GitReference) -> Identity {
        let key = reference.repository.identity_key();
        Identity::Git(match &reference.subdir {
            Some(subdir) => format!("{key}//{subdir}"),
            None => key,
        })
    }

    /// The key records are filed under: the identity text after its kind (`oci:`, `git:`,
    /// `name:`, or `path:`), so an OCI and a Git identity of the same text never meet.
    pub fn kind_key(&self) -> String {
        let kind = match self {
            Self::LocalName(_) => "name",
            Self::LocalPath(_) => "path",
            Self::Oci(_) => "oci",
            Self::Git(_) => "git",
        };
        format!("{kind}:{}", self.as_stored())
    }

    /// The text records hold, so that their names never move with what Pandra shows.
    fn as_stored(&self) -> &str {
        match self {
            Self::LocalName(name) => name.as_str(),
            Self::LocalPath(key) | Self::Oci(key) | Self::Git(key) => key,
        }
    }
}

/// The identity as a reference that commands accept, before a tag, digest, or commit is added,
/// which is the text it is shown as.
pub fn command_reference(identity: &Identity) -> String {
    identity.to_string()
}

impl fmt::Display for Identity {
    /// Writes the identity as Pandra shows it, the way a reference to it is written: a Git key on a
    /// host whose repositories are always `owner/name` loses the `//` before its subdirectory,
    /// which the host does not need, and an OCI key on a recognized Git host, or on a registry
    /// whose name is not a host's without a scheme, gets `oci://`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(key) => {
                // Only these hosts' identities are scheme-less, so the first segment is the host.
                let host = key.split_once('/').map_or(key.as_str(), |(host, _)| host);
                if is_host_in(host, &OWNER_NAME_HOSTS) {
                    return f.write_str(&key.replacen(SUBDIR_SEPARATOR, "/", 1));
                }
            }
            Self::Oci(key) => {
                // The parser routes a scheme-less reference by its host, whatever the port, so an
                // OCI registry on a recognized Git host, or one whose name it would not take for a
                // host, is written with `oci://`, as a reference to it is, and its text never
                // reads as a Git identity's or a local name's.
                let first = key.split_once('/').map_or(key.as_str(), |(first, _)| first);
                let host = first.split_once(':').map_or(first, |(host, _)| host);
                if is_host_in(host, &RECOGNIZED_GIT_HOSTS) || !is_host(first) {
                    return write!(f, "oci://{key}");
                }
            }
            Self::LocalName(_) | Self::LocalPath(_) => {}
        }
        f.write_str(self.as_stored())
    }
}

impl Serialize for Identity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Reference;

    #[test]
    fn remote_identities_follow_the_spec() {
        // Normalization and letter case are the parser's and `identity_key`'s, tested there.
        for (input, expected, key) in [
            ("ghcr.io/acme/x:1", "ghcr.io/acme/x", "oci:ghcr.io/acme/x"),
            (
                "https://git.example.com/t/a.git//r",
                "https://git.example.com/t/a.git//r",
                "git:https://git.example.com/t/a.git//r",
            ),
            (
                "https://git.example.com/t/a.git@v1",
                "https://git.example.com/t/a.git",
                "git:https://git.example.com/t/a.git",
            ),
            // Shown without the `//` the host does not need; records keep the stored form.
            (
                "github.com/acme/agents/reviewer",
                "github.com/acme/agents/reviewer",
                "git:github.com/acme/agents//reviewer",
            ),
        ] {
            let identity = match Reference::parse(input).expect("a valid reference") {
                Reference::Oci(reference) => Identity::of_oci(&reference),
                Reference::Git(reference) => Identity::of_git(&reference),
                other => panic!("{input} is not remote: {other:?}"),
            };
            assert_eq!(identity.to_string(), expected, "{input}");
            assert_eq!(identity.kind_key(), key, "{input}");
        }
    }

    #[test]
    fn command_references_parse_back_to_their_identity() {
        for input in [
            "ghcr.io/acme/x:1",
            "oci://codeberg.org/acme/x:1",
            "oci://codeberg.org:5000/acme/x:1",
            // A registry whose name the parser would not take for a host without the scheme.
            "oci://registry/acme/x:1",
        ] {
            let Ok(Reference::Oci(reference)) = Reference::parse(input) else {
                panic!("{input} is an OCI reference");
            };
            let identity = Identity::of_oci(&reference);
            let again = format!("{}:1", command_reference(&identity));
            let Ok(Reference::Oci(parsed)) = Reference::parse(&again) else {
                panic!("{again} parses as an OCI reference again");
            };
            assert_eq!(Identity::of_oci(&parsed), identity, "{input}");
        }
    }

    #[test]
    fn git_command_references_parse_back_to_their_identity() {
        for input in [
            "github.com/acme/agents/reviewer",
            "github.com/acme/agents//reviewer",
            "gitlab.com/acme/tools/agents//reviewer",
        ] {
            let Ok(Reference::Git(reference)) = Reference::parse(input) else {
                panic!("{input} is a Git reference");
            };
            let identity = Identity::of_git(&reference);
            let again = command_reference(&identity);
            let Ok(Reference::Git(parsed)) = Reference::parse(&again) else {
                panic!("{again} parses as a Git reference again");
            };
            assert_eq!(Identity::of_git(&parsed), identity, "{input}");
        }
    }

    #[test]
    fn text_and_json_are_the_configuration_key() {
        for (identity, key) in [
            (
                Identity::LocalName(LocalName::try_new("reviewer").expect("a valid name")),
                "reviewer",
            ),
            (
                Identity::LocalPath("/home/me/agents/reviewer".to_owned()),
                "/home/me/agents/reviewer",
            ),
            (
                Identity::Oci("ghcr.io/acme/reviewer".to_owned()),
                "ghcr.io/acme/reviewer",
            ),
            // An OCI registry on a recognized Git host is shown as its reference is written, so
            // its text never reads as a Git identity's.
            (
                Identity::Oci("codeberg.org/acme/agents/reviewer".to_owned()),
                "oci://codeberg.org/acme/agents/reviewer",
            ),
            (
                Identity::Oci("codeberg.org:5000/acme/x".to_owned()),
                "oci://codeberg.org:5000/acme/x",
            ),
            (
                Identity::Git("github.com/acme/agents//reviewer".to_owned()),
                "github.com/acme/agents/reviewer",
            ),
            (
                Identity::Git("bitbucket.org/acme/agents//reviewer".to_owned()),
                "bitbucket.org/acme/agents/reviewer",
            ),
            (
                Identity::Git("codeberg.org/acme/agents//reviewer".to_owned()),
                "codeberg.org/acme/agents/reviewer",
            ),
            // Groups nest on GitLab, so `//` is what separates the subdirectory there.
            (
                Identity::Git("gitlab.com/acme/tools/agents//reviewer".to_owned()),
                "gitlab.com/acme/tools/agents//reviewer",
            ),
            (
                Identity::Git("https://git.example.com/t/a.git//r".to_owned()),
                "https://git.example.com/t/a.git//r",
            ),
            (
                Identity::Git("github.com/acme/agents".to_owned()),
                "github.com/acme/agents",
            ),
        ] {
            assert_eq!(identity.to_string(), key);
            assert_eq!(
                serde_json::to_value(&identity).expect("an identity serializes"),
                serde_json::json!(key)
            );
        }
    }
}
