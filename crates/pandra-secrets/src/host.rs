//! The sources the host itself holds: the `PANDRA_SECRET_<NAME>` override, environment variables,
//! and files; and the environment a store's child process receives.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_protocol::SecretName;

use crate::error::{SecretError, StripNewline, Unreadable, check_value};
use crate::source::StoreKind;
use crate::value::SecretValue;

/// The variables every store's child process receives from the snapshot, when set.
pub(crate) const BASE_CHILD_VARS: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// The certificate variable `bw`, a Node program, reads.
const NODE_EXTRA_CA_CERTS: &str = "NODE_EXTRA_CA_CERTS";

/// The value of the secret's `PANDRA_SECRET_<NAME>` variable, which overrides any source: `Some`
/// whenever the variable is set, even to the empty string, and `None` when it is unset.
///
/// # Errors
///
/// Returns [`SecretError::Unreadable`] with [`Unreadable::NotUtf8`] when the value is not UTF-8.
pub fn secret_override(
    name: &SecretName,
    env: &EnvVars,
) -> Result<Option<SecretValue>, SecretError> {
    override_var(name, env)
        .and_then(|var| env.get(&var).map(|value| env_value(&var, value)))
        .transpose()
}

/// The name of the variable `PANDRA_SECRET_<NAME>` that overrides the logical secret `name`
/// when it is set in `env`, even to the empty string; its value is never read.
pub fn override_var(name: &SecretName, env: &EnvVars) -> Option<String> {
    let var = name.env_var();
    env.get(&var).is_some().then_some(var)
}

/// The variables that hold a store's own credentials, which no agent receives.
pub fn store_credential_vars(kind: StoreKind) -> &'static [&'static str] {
    match kind {
        StoreKind::OnePassword => &[
            "OP_SERVICE_ACCOUNT_TOKEN",
            "OP_CONNECT_TOKEN",
            "OP_CONNECT_HOST",
            "OP_SESSION",
        ],
        StoreKind::Bitwarden => &["BW_SESSION", "BW_CLIENTID", "BW_CLIENTSECRET"],
        StoreKind::Keychain
        | StoreKind::Env
        | StoreKind::File
        | StoreKind::Command
        | StoreKind::AwsSecretsManager => &[],
    }
}

/// Reads an `env` source: a set variable is the value as it is, even empty.
pub(crate) fn read_env(env: &EnvVars, var: &str) -> Result<SecretValue, SecretError> {
    let Some(value) = env.get(var) else {
        return Err(SecretError::Missing {
            kind: StoreKind::Env,
            reference: var.to_owned(),
        });
    };
    env_value(var, value)
}

/// A set variable's value as it is, which must be UTF-8.
fn env_value(var: &str, value: &OsStr) -> Result<SecretValue, SecretError> {
    check_value(value.as_bytes().to_vec(), StripNewline::None).map_err(|problem| {
        SecretError::Unreadable {
            kind: StoreKind::Env,
            reference: var.to_owned(),
            problem,
        }
    })
}

/// Reads a `file` source: follows links, reads the whole file, and removes one trailing newline.
pub(crate) fn read_file(path: &Path) -> Result<SecretValue, SecretError> {
    let reference = || path.display().to_string();
    let bytes = std::fs::read(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => SecretError::Missing {
            kind: StoreKind::File,
            reference: reference(),
        },
        _ => SecretError::Unreadable {
            kind: StoreKind::File,
            reference: reference(),
            problem: Unreadable::Io(error),
        },
    })?;
    check_value(bytes, StripNewline::One).map_err(|problem| SecretError::Unreadable {
        kind: StoreKind::File,
        reference: reference(),
        problem,
    })
}

/// The prefixes of the variables a store's tool reads, beyond [`BASE_CHILD_VARS`].
pub(crate) fn child_prefixes(kind: StoreKind) -> &'static [&'static str] {
    match kind {
        StoreKind::OnePassword => &["OP_"],
        StoreKind::Bitwarden => &["BW_", "BITWARDENCLI_"],
        StoreKind::AwsSecretsManager => &["AWS_"],
        StoreKind::Keychain | StoreKind::Env | StoreKind::File | StoreKind::Command => &[],
    }
}

/// The environment a store's child process receives: [`BASE_CHILD_VARS`] and the kind's prefixes
/// from the snapshot, plus `NODE_EXTRA_CA_CERTS` for Bitwarden. Nothing else of the snapshot, so
/// no other secret, store credential, or tool setting reaches the child.
pub(crate) fn child_env(env: &EnvVars, kind: StoreKind) -> Vec<(OsString, OsString)> {
    let prefixes = child_prefixes(kind);
    env.iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                BASE_CHILD_VARS.contains(&name)
                    || prefixes.iter().any(|prefix| name.starts_with(prefix))
                    || (kind == StoreKind::Bitwarden && name == NODE_EXTRA_CA_CERTS)
            })
        })
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use pandra_test_support::TempDir;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
    }

    #[test]
    fn override_takes_the_variable_even_when_empty() {
        let name = SecretName::try_new("github-token").unwrap();
        let env = env(&[("PANDRA_SECRET_GITHUB_TOKEN", "")]);
        assert_eq!(secret_override(&name, &env).unwrap().unwrap().expose(), "");
        assert!(
            secret_override(&name, &EnvVars::from_vars([]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn override_rejects_non_utf8() {
        let name = SecretName::try_new("github-token").unwrap();
        let env = EnvVars::from_vars([(
            OsString::from("PANDRA_SECRET_GITHUB_TOKEN"),
            OsString::from_vec(vec![0xff]),
        )]);
        let error = secret_override(&name, &env).unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable { kind: StoreKind::Env, reference, problem: Unreadable::NotUtf8 }
                    if reference == "PANDRA_SECRET_GITHUB_TOKEN"
            ),
            "{error:?}"
        );
    }

    #[test]
    fn env_source_rows() {
        for (set, expected) in [("x", "x"), ("", ""), ("x\n", "x\n")] {
            let value = read_env(&env(&[("CI_TOKEN", set)]), "CI_TOKEN").unwrap();
            assert_eq!(value.expose(), expected, "set to {set:?}");
        }
        let error = read_env(&env(&[]), "CI_TOKEN").unwrap_err();
        assert!(
            matches!(&error, SecretError::Missing { kind: StoreKind::Env, reference } if reference == "CI_TOKEN"),
            "{error:?}"
        );
    }

    #[test]
    fn file_source_rows() {
        let dir = TempDir::new();
        for (contents, expected) in [
            ("tok\n", "tok"),
            ("tok\r\n", "tok"),
            ("tok\n\n", "tok\n"),
            ("tok", "tok"),
            ("", ""),
        ] {
            let path = dir.path().join("secret");
            std::fs::write(&path, contents).unwrap();
            assert_eq!(read_file(&path).unwrap().expose(), expected, "{contents:?}");
        }

        std::fs::write(dir.path().join("target"), "tok\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("target"), dir.path().join("link")).unwrap();
        assert_eq!(read_file(&dir.path().join("link")).unwrap().expose(), "tok");

        let error = read_file(&dir.path().join("missing")).unwrap_err();
        assert!(
            matches!(
                error,
                SecretError::Missing {
                    kind: StoreKind::File,
                    ..
                }
            ),
            "{error:?}"
        );

        std::fs::write(dir.path().join("binary"), [0xff]).unwrap();
        let error = read_file(&dir.path().join("binary")).unwrap_err();
        assert!(
            matches!(
                error,
                SecretError::Unreadable {
                    kind: StoreKind::File,
                    problem: Unreadable::NotUtf8,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn child_env_is_an_allowlist() {
        let snapshot = env(&[
            ("HOME", "/home/u"),
            ("PATH", "/bin"),
            ("PANDRA_SECRET_X", "s"),
            ("FNOX_PROFILE", "p"),
            ("OP_ACCOUNT", "a"),
            ("AWS_PROFILE", "w"),
            ("BW_SESSION", "b"),
            ("RANDOM_VAR", "r"),
            ("NODE_EXTRA_CA_CERTS", "/c.pem"),
            ("BITWARDENCLI_APPDATA_DIR", "d"),
        ]);
        let names = |kind| {
            child_env(&snapshot, kind)
                .into_iter()
                .map(|(name, _)| name.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(StoreKind::OnePassword),
            ["HOME", "OP_ACCOUNT", "PATH"]
        );
        assert_eq!(
            names(StoreKind::AwsSecretsManager),
            ["AWS_PROFILE", "HOME", "PATH"]
        );
        assert_eq!(names(StoreKind::Keychain), ["HOME", "PATH"]);
        assert_eq!(
            names(StoreKind::Bitwarden),
            [
                "BITWARDENCLI_APPDATA_DIR",
                "BW_SESSION",
                "HOME",
                "NODE_EXTRA_CA_CERTS",
                "PATH"
            ]
        );
    }
}
