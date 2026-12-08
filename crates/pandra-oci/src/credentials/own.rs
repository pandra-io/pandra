//! Pandra's own registry logins, in `<data>/registry-credentials.json`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, NamedLock, OpenMode, Opened, error_chain, open_regular, write_atomic};
use pandra_secrets::SecretValue;
use serde::{Deserialize, Serialize};

use crate::{Credential, CredentialError, CredentialKind, CredentialSource, RegistryHost};

/// The file's name in the data directory.
const FILE_NAME: &str = "registry-credentials.json";

/// The only version of the file.
const VERSION: u32 = 1;

/// The named lock that callers of [`OwnCredentials::set`] and [`OwnCredentials::remove`] hold.
pub const CREDENTIAL_LOCK: &str = "registry-credentials";

/// The file's mode: only the user can read it.
const FILE_MODE: u32 = 0o600;

/// Pandra's own logins in `<data>/registry-credentials.json`, read and written synchronously. The
/// record is `{"version":1,"hosts":{"<host>":{"username":"..","password":".."}}}`, keyed by
/// [`RegistryHost::as_str`].
#[derive(Debug)]
pub struct OwnCredentials {
    path: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    hosts: BTreeMap<String, Entry>,
}

// No `Debug`: the password is a plain `String` here.
#[derive(Serialize, Deserialize)]
struct Entry {
    username: String,
    password: String,
}

impl OwnCredentials {
    /// The file in `dirs`' data directory; nothing is read yet.
    pub fn open(dirs: &Dirs) -> OwnCredentials {
        OwnCredentials {
            path: dirs.data_dir().join(FILE_NAME),
        }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Pandra's own login for `host`; a missing file has none.
    ///
    /// # Errors
    ///
    /// [`CredentialError::Own`] when the file cannot be read or is not a version 1 credential
    /// file: a damaged file is never skipped, so no other account's login is used instead.
    pub fn lookup(&self, host: &RegistryHost) -> Result<Option<Credential>, CredentialError> {
        let mut record = self.read()?;
        Ok(record.hosts.remove(host.as_str()).map(|entry| Credential {
            username: entry.username,
            secret: SecretValue::new(entry.password),
            kind: CredentialKind::Password,
            source: CredentialSource::PandraFile,
        }))
    }

    /// The host and user name of every login, sorted by host.
    ///
    /// # Errors
    ///
    /// As [`OwnCredentials::lookup`].
    pub fn hosts(&self) -> Result<Vec<(String, String)>, CredentialError> {
        Ok(self
            .read()?
            .hosts
            .into_iter()
            .map(|(host, entry)| {
                // The password is dropped here; it is only a plain `String` inside the record.
                (host, entry.username)
            })
            .collect())
    }

    /// Stores `username` and `password` as the login for `host`, replacing any login it had.
    ///
    /// # Errors
    ///
    /// As [`OwnCredentials::lookup`], and [`CredentialError::Own`] when the file cannot be
    /// written.
    pub fn set(
        &self,
        _lock: &NamedLock,
        host: &RegistryHost,
        username: &str,
        password: &SecretValue,
    ) -> Result<(), CredentialError> {
        let mut record = self.read()?;
        record.hosts.insert(
            host.as_str().to_owned(),
            Entry {
                username: username.to_owned(),
                password: password.expose().to_owned(),
            },
        );
        self.write(&record)
    }

    /// Removes the login for `host`, deleting the file with its last login; whether there was
    /// one.
    ///
    /// # Errors
    ///
    /// As [`OwnCredentials::set`].
    pub fn remove(&self, _lock: &NamedLock, host: &RegistryHost) -> Result<bool, CredentialError> {
        let mut record = self.read()?;
        if record.hosts.remove(host.as_str()).is_none() {
            return Ok(false);
        }
        if record.hosts.is_empty() {
            fs::remove_file(&self.path).map_err(|error| self.error("write", &error))?;
        } else {
            self.write(&record)?;
        }
        Ok(true)
    }

    fn write(&self, record: &Record) -> Result<(), CredentialError> {
        if let Some(dir) = self.path.parent() {
            pandra_fs::create_private_dirs(dir).map_err(|error| self.error("write", &error))?;
        }
        let mut bytes =
            serde_json::to_vec_pretty(record).map_err(|error| self.error("write", &error))?;
        bytes.push(b'\n');
        write_atomic(&self.path, &bytes, FILE_MODE).map_err(|error| self.error("write", &error))
    }

    /// The error of `action` on the file with its causes, such as the operating system's reason
    /// under an `FsError`.
    fn error(&self, action: &str, error: &(dyn std::error::Error + 'static)) -> CredentialError {
        CredentialError::Own {
            reason: format!("{action} {}: {}", self.path.display(), error_chain(error)),
        }
    }

    fn read(&self) -> Result<Record, CredentialError> {
        // Never a link followed or a FIFO waited on.
        let mut file = match open_regular(&self.path, OpenMode::Read) {
            Ok(Opened::File(file)) => file,
            Ok(Opened::Missing) => {
                return Ok(Record {
                    version: VERSION,
                    hosts: BTreeMap::new(),
                });
            }
            Ok(Opened::NotRegular) => {
                return Err(CredentialError::Own {
                    reason: format!("read {}: it is not a regular file", self.path.display()),
                });
            }
            Err(error) => return Err(self.error("read", &error)),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| self.error("read", &error))?;
        let invalid = |detail: String| CredentialError::Own {
            reason: format!(
                "{} is not a version 1 credential file: {detail}",
                self.path.display()
            ),
        };
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|error| invalid(json_position(&error)))?;
        if record.version != VERSION {
            return Err(invalid(format!("version {}", record.version)));
        }
        Ok(record)
    }
}

/// Where a JSON error is, without serde's message, which can quote a value from the file.
pub(crate) fn json_position(error: &serde_json::Error) -> String {
    format!("invalid at line {} column {}", error.line(), error.column())
}
