//! The names Pandra proposes for the parts it creates for an agent: `<agent>-<server>` for an MCP
//! configuration and `<agent>-<server>-<input>` for a logical secret (configuration.md, Missing
//! inputs at run time), with a number added when the name is taken.

use std::collections::{BTreeMap, BTreeSet};

use pandra_config::Configuration;
use pandra_protocol::{Identity, MAX_PART_NAME, SecretName};

use super::load::load_lenient;
use crate::{Context, OpError};

/// The first free name made of `parts`: each lower-cased with every other character than
/// `a-z`, `0-9`, and `-` as `-`, joined by `-`, repeated dashes collapsed and outer ones
/// trimmed, `part` when nothing is left, and cut to fit a part name with its suffix; a name
/// `taken` says is used gets `-2`, `-3`, and so on.
pub fn proposed_part_name(parts: &[&str], taken: impl Fn(&str) -> bool) -> String {
    numbered(&base(parts), 1, taken).0
}

/// The name `config setup` proposes for a new logical secret of the agent whose identity reads
/// `identity`, such as `<agent>-<server>-<input>` or `<agent>-<variable>` from `parts`, numbered
/// while `taken` says the name is used.
pub fn proposed_secret_name(
    identity: &str,
    parts: &[&str],
    taken: impl Fn(&str) -> bool,
) -> String {
    numbered(&agent_base(identity, parts), 1, taken).0
}

/// The names `config setup` gives a new MCP configuration for each of `servers` of the agent
/// whose identity reads `identity`: `<agent>-<server>`, numbered when the file holds it, from one
/// read of the file; the names a frontend's form saves the servers' values under.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that cannot be parsed.
pub fn proposed_mcp_names(
    cx: &Context,
    identity: &str,
    servers: &[&str],
) -> Result<Vec<String>, OpError> {
    let config = load_lenient(cx)?;
    let config = config.configuration();
    Ok(servers
        .iter()
        .map(|server| {
            numbered(&agent_base(identity, &[server]), 1, |candidate| {
                config.is_some_and(|config| config.mcp.contains_key(candidate))
            })
            .0
        })
        .collect())
}

/// What a proposal for `agent` numbers: the last path segment of the agent's identity, which
/// `identity` reads, and `parts`.
fn agent_base(identity: &str, parts: &[&str]) -> String {
    let segment = identity.rsplit('/').next().unwrap_or(identity);
    let parts: Vec<&str> = std::iter::once(segment)
        .chain(parts.iter().copied())
        .collect();
    base(&parts)
}

/// What [`proposed_part_name`] numbers: `parts` lower-cased and joined, before any cut.
fn base(parts: &[&str]) -> String {
    let lowered = parts.join("-").to_ascii_lowercase();
    let joined = lowered
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if joined.is_empty() {
        "part".to_owned()
    } else {
        joined
    }
}

/// The first name of `base` that `taken` says is free, trying the numbers from `first` on, 1
/// being the name without a number, with its number.
fn numbered(base: &str, first: u32, taken: impl Fn(&str) -> bool) -> (String, u32) {
    let mut number = first;
    loop {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!("-{number}")
        };
        let room = MAX_PART_NAME - suffix.len();
        // The base is ASCII, so any byte is a character boundary.
        let name = format!(
            "{}{suffix}",
            base[..base.len().min(room)].trim_end_matches('-')
        );
        if !taken(&name) {
            return (name, number);
        }
        number += 1;
    }
}

/// The names proposed for new parts in one invocation: a name is free when neither the
/// configuration nor an earlier proposal holds it.
pub(crate) struct Proposed<'a> {
    config: Option<&'a Configuration>,
    names: BTreeSet<String>,
    /// The number to try first for each kind of part, width of suffix, and numbered prefix (the
    /// base cut for that width): the names of that prefix and width numbered below it are taken.
    next: BTreeMap<(Part, usize, String), u32>,
}

/// The kinds of part, whose names the configuration holds apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Mcp,
    Secret,
}

impl<'a> Proposed<'a> {
    pub(crate) fn new(config: Option<&'a Configuration>) -> Self {
        Self {
            config,
            names: BTreeSet::new(),
            next: BTreeMap::new(),
        }
    }

    /// The MCP configuration `<agent>-<server>`, numbered when taken.
    pub(crate) fn mcp(&mut self, agent: &Identity, server: &str) -> String {
        let config = self.config;
        self.propose(
            Part::Mcp,
            &agent_base(&agent.to_string(), &[server]),
            |candidate| config.is_some_and(|config| config.mcp.contains_key(candidate)),
        )
    }

    /// Counts `name` as taken, as a name the keychain was found to hold.
    pub(crate) fn hold(&mut self, name: &SecretName) {
        self.names.insert(name.as_str().to_owned());
    }

    /// The logical secret `<agent>-<server>-<input>`, numbered when taken.
    pub(crate) fn secret(&mut self, agent: &Identity, server: &str, input: &str) -> SecretName {
        self.secret_of(agent, &[server, input])
    }

    /// The logical secret `<agent>-<parts...>`, numbered when taken: `<agent>-<var>` for a
    /// variable.
    pub(crate) fn secret_of(&mut self, agent: &Identity, parts: &[&str]) -> SecretName {
        let config = self.config;
        let name = self.propose(
            Part::Secret,
            &agent_base(&agent.to_string(), parts),
            |candidate| {
                config.is_some_and(|config| {
                    SecretName::try_new(candidate)
                        .is_ok_and(|name| config.secrets.contains_key(&name))
                })
            },
        );
        SecretName::try_new(&name).expect("a proposed name is a part name")
    }

    /// The first free name of `base`: the unnumbered one when neither `defined` nor an earlier
    /// proposal holds it, else the first free numbered one, from where the last proposal of the
    /// same numbered prefix stopped, so that many inputs of one stem cost about two look-ups
    /// each.
    fn propose(&mut self, part: Part, base: &str, defined: impl Fn(&str) -> bool) -> String {
        let names = &self.names;
        let taken = |candidate: &str| defined(candidate) || names.contains(candidate);
        let (unnumbered, _) = numbered(base, 1, |_| false);
        if !taken(&unnumbered) {
            self.names.insert(unnumbered.clone());
            return unnumbered;
        }
        // Each width of suffix cuts the base to its own prefix; the numbers of one prefix and
        // width coincide for every base that cuts to it, so its counter is theirs.
        let mut low: u32 = 2;
        loop {
            let digits = low.ilog10() + 1;
            let high = 10_u32.saturating_pow(digits) - 1;
            let width = 1 + low.to_string().len();
            let prefix = base[..base.len().min(MAX_PART_NAME - width)].trim_end_matches('-');
            let key = (part, width, prefix.to_owned());
            let mut number = self.next.get(&key).copied().unwrap_or(low).max(low);
            while number <= high {
                let name = format!("{prefix}-{number}");
                if !taken(&name) {
                    self.next.insert(key, number + 1);
                    self.names.insert(name.clone());
                    return name;
                }
                number += 1;
            }
            self.next.insert(key, number);
            low = high.checked_add(1).expect("fewer names than numbers");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(text: &str) -> Identity {
        Identity::Oci(text.to_owned())
    }

    #[test]
    fn proposed_names() {
        let notifier = identity("ghcr.io/acme/notifier");
        let rows: [(&str, &[&str], &[&str], &str); 4] = [
            (
                "the spec's example",
                &["slack", "token"],
                &[],
                "notifier-slack-token",
            ),
            (
                "a taken name",
                &["slack"],
                &["notifier-slack"],
                "notifier-slack-2",
            ),
            (
                "case, other characters, and repeated dashes",
                &["--Slack__MCP--", "tenant\"id"],
                &[],
                "notifier-slack-mcp-tenant-id",
            ),
            (
                "two taken names",
                &["slack"],
                &["notifier-slack", "notifier-slack-2"],
                "notifier-slack-3",
            ),
        ];
        for (label, parts, taken, expected) in rows {
            assert_eq!(
                numbered(&agent_base(&notifier.to_string(), parts), 1, |name| taken
                    .contains(&name))
                .0,
                expected,
                "{label}"
            );
        }
    }

    #[test]
    fn long_names_leave_room_for_the_suffix() {
        let notifier = identity("ghcr.io/acme/notifier");
        // 9 bytes of `notifier-`, then 54 of `a` and a dash at byte 64.
        let long = format!("{}-tail", "a".repeat(54));
        let first = numbered(&agent_base(&notifier.to_string(), &[&long]), 1, |_| false).0;
        assert_eq!(first, format!("notifier-{}", "a".repeat(54)));
        let second = numbered(&agent_base(&notifier.to_string(), &[&long]), 1, |name| {
            name == first
        })
        .0;
        assert_eq!(second, format!("notifier-{}-2", "a".repeat(53)));
        assert_eq!(second.len(), MAX_PART_NAME);
    }

    #[test]
    fn many_names_of_one_base_cost_two_look_ups_each() {
        // Package inputs that all map to one base, as `a-b`, `a_b`, and `a.b` do.
        let mut proposed = Proposed::new(None);
        let looked = std::cell::Cell::new(0_usize);
        let names: Vec<String> = (0..100)
            .map(|_| {
                proposed.propose(Part::Secret, "n-a-b", |_| {
                    looked.set(looked.get() + 1);
                    false
                })
            })
            .collect();
        assert_eq!(names[..3], ["n-a-b", "n-a-b-2", "n-a-b-3"]);
        assert_eq!(names[99], "n-a-b-100");
        // The unnumbered name, then the next number.
        assert_eq!(looked.get(), 199);
    }

    #[test]
    fn long_names_alike_in_the_kept_part_cost_two_look_ups_each() {
        // Inputs whose names agree in the first 70 bytes, past the cut, as a package may give.
        let mut proposed = Proposed::new(None);
        let looked = std::cell::Cell::new(0_usize);
        let prefix = "a".repeat(70);
        let names: Vec<String> = (0..100)
            .map(|index| {
                proposed.propose(Part::Secret, &format!("{prefix}{index}"), |_| {
                    looked.set(looked.get() + 1);
                    false
                })
            })
            .collect();
        assert_eq!(names[0], "a".repeat(MAX_PART_NAME));
        assert_eq!(names[1], format!("{}-2", "a".repeat(MAX_PART_NAME - 2)));
        let distinct: BTreeSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), 100);
        assert!(looked.get() <= 200, "{} look-ups", looked.get());
    }

    #[test]
    fn bases_alike_only_in_their_first_53_bytes_keep_their_own_numbers() {
        // Two bases whose `-2` names differ: the second's `-2` is free when the first takes its own.
        let mut proposed = Proposed::new(None);
        let first = format!("{}b{}", "a".repeat(55), "x".repeat(10));
        let second = format!("{}c{}", "a".repeat(55), "x".repeat(10));
        let held = [
            numbered(&first, 1, |_| false).0,
            numbered(&second, 1, |_| false).0,
        ];
        let names: Vec<String> = [&first, &second]
            .into_iter()
            .map(|base| {
                proposed.propose(Part::Secret, base, |name| {
                    held.iter().any(|held| held == name)
                })
            })
            .collect();
        assert_eq!(
            names,
            [
                format!("{}b{}-2", "a".repeat(55), "x".repeat(6)),
                format!("{}c{}-2", "a".repeat(55), "x".repeat(6)),
            ]
        );
    }

    #[test]
    fn numbered_names_fit_a_part_name_past_nine() {
        // One long base asked for again and again, as a package's inputs can make it: `-10` takes
        // a byte more of the name than `-9`.
        let notifier = identity("ghcr.io/acme/notifier");
        let long = "s".repeat(60);
        let mut proposed = Proposed::new(None);
        let names: Vec<SecretName> = (0..12)
            .map(|_| proposed.secret(&notifier, &long, "token"))
            .collect();
        let cut = |len: usize| format!("notifier-{}", "s".repeat(len - 9));
        assert_eq!(names[8].as_str(), format!("{}-9", cut(62)));
        assert_eq!(names[9].as_str(), format!("{}-10", cut(61)));
        assert!(
            names
                .iter()
                .all(|name| name.as_str().len() <= MAX_PART_NAME)
        );

        // A base equal to that cut keeps its own one-digit numbers.
        let held = [numbered(&cut(61), 1, |_| false).0];
        let name = proposed.propose(Part::Secret, &cut(61), |name| {
            held.iter().any(|held| held == name)
        });
        assert_eq!(name, format!("{}-2", cut(61)));
    }
}
