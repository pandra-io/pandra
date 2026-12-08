//! The destinations of the `balanced` preset: package registries, Debian's mirrors, and code
//! hosts, kept in `data/balanced.txt`.

use crate::Destination;

/// The list's text: one destination per line, blank lines and `#` comments ignored.
const BALANCED: &str = include_str!("../data/balanced.txt");

/// The destinations `balanced` adds, in the list's order.
///
/// # Panics
///
/// Never: the unit test parses every line of the list.
#[must_use]
pub fn balanced() -> Vec<Destination> {
    entries()
        .map(|line| line.parse().expect("the test parses every line"))
        .collect()
}

/// The lines that are destinations.
fn entries() -> impl Iterator<Item = &'static str> {
    BALANCED
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::HostPattern;

    #[test]
    fn the_list_parses_and_holds_each_registry() {
        for line in entries() {
            assert!(
                line.parse::<Destination>().is_ok(),
                "{line:?} does not parse"
            );
        }
        let list = balanced();
        let unique: BTreeSet<&Destination> = list.iter().collect();
        assert_eq!(unique.len(), list.len(), "a destination repeats");
        assert!(
            list.iter()
                .all(|destination| !matches!(destination.host(), HostPattern::Wildcard(_))),
            "a wildcard"
        );
        let shown: BTreeSet<String> = list.iter().map(ToString::to_string).collect();
        let required = [
            "registry.npmjs.org:443",
            "pypi.org:443",
            "files.pythonhosted.org:443",
            "crates.io:443",
            "index.crates.io:443",
            "static.crates.io:443",
            "proxy.golang.org:443",
            "sum.golang.org:443",
            "rubygems.org:443",
            "index.rubygems.org:443",
            "repo.maven.apache.org:443",
            "repo1.maven.org:443",
            "api.nuget.org:443",
            "deb.debian.org:443",
            "deb.debian.org:80",
            "security.debian.org:443",
            "github.com:443",
            "api.github.com:443",
            "codeload.github.com:443",
            "raw.githubusercontent.com:443",
            "objects.githubusercontent.com:443",
            "gitlab.com:443",
            "bitbucket.org:443",
        ];
        for host in required {
            assert!(shown.contains(host), "{host} is missing");
        }
    }
}
