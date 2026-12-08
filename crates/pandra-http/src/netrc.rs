//! Credentials from a `.netrc` file, read as Go reads them: `machine`, `login`, and `password`;
//! `macdef` bodies skipped to the next blank line; the `default` entry never used.

use std::fmt;
use std::io;
use std::path::PathBuf;

use pandra_fs::EnvVars;

use crate::HttpError;

/// The entries of a `.netrc` file that name a machine.
///
/// `Debug` shows only the machines; it implements neither `Display` nor `Clone`, so the passwords
/// stay where they are read.
pub struct Netrc {
    entries: Vec<Entry>,
}

struct Entry {
    machine: String,
    login: String,
    password: String,
}

impl fmt::Debug for Netrc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Netrc")
            .field(
                "machines",
                &self
                    .entries
                    .iter()
                    .map(|entry| entry.machine.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Netrc {
    /// Reads the file `NETRC` names when it is set and not empty, else `$HOME/.netrc`.
    ///
    /// `None` when there is no such file, or neither variable is set.
    ///
    /// # Errors
    ///
    /// [`HttpError::Netrc`] when the file exists but cannot be read.
    pub fn load(env: &EnvVars) -> Result<Option<Self>, HttpError> {
        let var = |name: &str| {
            env.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let Some(path) = var("NETRC").or_else(|| var("HOME").map(|home| home.join(".netrc")))
        else {
            return Ok(None);
        };
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(Self::parse(&String::from_utf8_lossy(&bytes)))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(HttpError::Netrc {
                path,
                reason: error.to_string(),
            }),
        }
    }

    /// Parses the text of a `.netrc` file; tokens that are not understood are skipped.
    pub(crate) fn parse(text: &str) -> Self {
        let mut tokens = Vec::new();
        let mut lines = text.lines();
        let mut expects_value = false;
        while let Some(line) = lines.next() {
            for word in line.split_whitespace() {
                if !expects_value && word == "macdef" {
                    // The macro's name ends the line, and its body runs to the next blank line.
                    for body in lines.by_ref() {
                        if body.trim().is_empty() {
                            break;
                        }
                    }
                    break;
                }
                expects_value =
                    !expects_value && matches!(word, "machine" | "login" | "password" | "account");
                tokens.push(word);
            }
        }

        let mut entries = Vec::new();
        let mut current: Option<Entry> = None;
        let mut tokens = tokens.into_iter();
        while let Some(token) = tokens.next() {
            match token {
                "machine" => {
                    entries.extend(current.take());
                    current = tokens.next().map(|machine| Entry {
                        machine: machine.to_owned(),
                        login: String::new(),
                        password: String::new(),
                    });
                }
                // Go stops at `default`, which must come last.
                "default" => break,
                "login" | "password" | "account" => {
                    let value = tokens.next().unwrap_or_default();
                    match (token, current.as_mut()) {
                        ("login", Some(entry)) => value.clone_into(&mut entry.login),
                        ("password", Some(entry)) => value.clone_into(&mut entry.password),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        entries.extend(current);
        // An entry without a login or a password would send credentials nobody wrote.
        entries.retain(|entry| !entry.login.is_empty() && !entry.password.is_empty());
        Self { entries }
    }

    /// The login and password of the first entry for `host`, compared in ASCII lower case.
    pub(crate) fn credentials_for(&self, host: &str) -> Option<(&str, &str)> {
        self.entries
            .iter()
            .find(|entry| entry.machine.eq_ignore_ascii_case(host))
            .map(|entry| (entry.login.as_str(), entry.password.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use pandra_test_support::TempDir;

    use super::*;

    #[test]
    fn netrc_rows() {
        type Row = (
            &'static str,
            &'static str,
            Option<(&'static str, &'static str)>,
        );
        let rows: [Row; 8] = [
            ("machine a login u password p", "a", Some(("u", "p"))),
            (
                "machine a login u password macdef",
                "a",
                Some(("u", "macdef")),
            ),
            (
                "machine a login u password p\nmachine b login v password q",
                "b",
                Some(("v", "q")),
            ),
            ("machine A login u password p", "a", Some(("u", "p"))),
            (
                "macdef init\nmachine a login evil password evil\n\nmachine a login u password p",
                "a",
                Some(("u", "p")),
            ),
            (
                "default login u password p\nmachine a login v password q",
                "a",
                None,
            ),
            ("machine a password p", "a", None),
            ("machine\na\nlogin\nu\npassword\np", "a", Some(("u", "p"))),
        ];
        for (text, host, expected) in rows {
            assert_eq!(
                Netrc::parse(text).credentials_for(host),
                expected,
                "{text:?}"
            );
        }
    }

    #[test]
    fn load_prefers_netrc_over_home() {
        let temp = TempDir::new();
        std::fs::write(
            temp.path().join(".netrc"),
            "machine a login home password h\n",
        )
        .expect("write");
        let named = temp.path().join("named");
        std::fs::write(&named, "machine a login named password n\n").expect("write");
        let env = |vars: &[(&str, &std::path::Path)]| {
            EnvVars::from_vars(
                vars.iter()
                    .map(|(name, value)| (OsString::from(name), value.as_os_str().to_owned())),
            )
        };
        let both = env(&[("HOME", temp.path()), ("NETRC", &named)]);
        let netrc = Netrc::load(&both).expect("read").expect("a file");
        assert_eq!(netrc.credentials_for("a"), Some(("named", "n")));
        let home = env(&[("HOME", temp.path())]);
        let netrc = Netrc::load(&home).expect("read").expect("a file");
        assert_eq!(netrc.credentials_for("a"), Some(("home", "h")));
        let missing = env(&[("NETRC", &temp.path().join("missing"))]);
        assert!(Netrc::load(&missing).expect("read").is_none());
    }
}
