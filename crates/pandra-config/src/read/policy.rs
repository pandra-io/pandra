//! The `policy` tables, `[policy]` and an agent's `policy` key, and the lists of values each
//! parsed on its own, such as their destinations and the `vm` tables' ports.

use std::fmt::Display;
use std::str::FromStr;

use pandra_protocol::NetworkPreset;
use toml_edit::{Item, TableLike};

use super::{Rule, Walk, segment};
use crate::{Located, Policy};

impl Walk<'_> {
    /// The `policy` table at `key`, written under a header or inline.
    pub(crate) fn policy(&mut self, key: &str, table: &dyn TableLike) -> Policy {
        let mut policy = Policy::default();
        for (name, item, line) in self.entries(table) {
            let field_key = format!("{key}.{}", segment(name));
            match name {
                "network-preset" => {
                    let choices = NetworkPreset::ALL.map(|preset| (preset.as_str(), preset));
                    let expected = "strict, minimal, balanced, or open";
                    policy.network = self
                        .choice(&field_key, line, item, &choices, expected)
                        .map(|preset| self.located(preset, line));
                }
                "allow-hosts" => {
                    policy.allow_hosts = self.parsed_list(&field_key, line, item, "destination");
                }
                _ => self.issue(field_key, line, Rule::UnknownKey),
            }
        }
        policy
    }

    /// The strings of the list at `key`, each parsed as `T`; the first entry that does not parse
    /// is the one issue that `key` holds an invalid `what`, with the parse error's reason, so a
    /// long list of bad entries costs one issue, not a copy of the key each.
    pub(crate) fn parsed_list<T>(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        what: &'static str,
    ) -> Vec<Located<T>>
    where
        T: FromStr,
        T::Err: Display,
    {
        let Some(texts) = self.strings(key, line, item) else {
            return Vec::new();
        };
        let mut values = Vec::with_capacity(texts.len());
        for text in texts {
            match text.parse::<T>() {
                Ok(value) => values.push(self.located(value, line)),
                Err(error) => {
                    self.issue(
                        key,
                        line,
                        Rule::Unparsed {
                            what,
                            reason: error.to_string(),
                        },
                    );
                    return Vec::new();
                }
            }
        }
        values
    }
}
