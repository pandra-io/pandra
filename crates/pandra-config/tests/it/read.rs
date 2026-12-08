//! Selecting the configuration file and reading a missing one, with the fixtures and helpers
//! the parts share: the whole model, invalid values, harness rules, and MCP configurations.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_config::{
    ConfigError, ConfigIssue, ConfigOrigin, ConfigPath, ConfigProblem, ConfigRead, ConfigSource,
    Configuration, ProblemKind, Rule, read,
};
use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::SecretName;
use pandra_test_support::TempDir;

mod added;
mod invalid;
mod mcp;
mod model;
mod policy;
pub(crate) mod rules;
mod vm;

/// The Example block of the configuration specification, verbatim: the file's line N is the
/// specification's line N + 61.
const EXAMPLE: &str = include_str!("../example.toml");

const NOTIFIER: &str = "ghcr.io/acme/notifier";
const HOME: &str = "/home/user";

fn env(vars: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        std::iter::once(("HOME", HOME))
            .chain(vars.iter().copied())
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    )
}

const DEFAULT_PATH: &str = "/home/user/.config/pandra/config.toml";

/// A row of the selection table: its name, the flag, the variables, the path and origin wanted.
type Row<'a> = (
    &'a str,
    Option<&'a Path>,
    &'a [(&'a str, &'a str)],
    &'a str,
    ConfigOrigin,
);

#[test]
fn selection_follows_flag_then_variable_then_default() {
    let cwd = Path::new("/work");
    let flag = Some(Path::new("/abs/flag.toml"));
    let rows: [Row<'_>; 6] = [
        (
            "flag wins",
            flag,
            &[("PANDRA_CONFIG_FILE", "/env.toml")],
            "/abs/flag.toml",
            ConfigOrigin::Flag,
        ),
        (
            "variable",
            None,
            &[("PANDRA_CONFIG_FILE", "/env.toml")],
            "/env.toml",
            ConfigOrigin::Environment,
        ),
        (
            "empty variable is unset",
            None,
            &[("PANDRA_CONFIG_FILE", "")],
            DEFAULT_PATH,
            ConfigOrigin::Default,
        ),
        ("neither", None, &[], DEFAULT_PATH, ConfigOrigin::Default),
        (
            "relative flag",
            Some(Path::new("sub/c.toml")),
            &[],
            "/work/sub/c.toml",
            ConfigOrigin::Flag,
        ),
        (
            "relative variable",
            None,
            &[("PANDRA_CONFIG_FILE", "c.toml")],
            "/work/c.toml",
            ConfigOrigin::Environment,
        ),
    ];
    for (row, flag, vars, want_path, want_origin) in rows {
        let env = env(vars);
        let dirs = Dirs::from_env(&env).unwrap();
        let selected = ConfigPath::select(flag, &env, &dirs, cwd);
        assert_eq!(selected.path(), Path::new(want_path), "{row}");
        assert_eq!(selected.origin(), want_origin, "{row}");
    }
}

/// A configuration file written by a test, kept alive with its directory.
struct Written {
    dir: TempDir,
    file: PathBuf,
}

fn write(contents: &[u8]) -> Written {
    let dir = TempDir::new();
    let file = dir.path().join("config.toml");
    fs::write(&file, contents).expect("the test directory is writable");
    Written { dir, file }
}

fn read_at(file: &Path) -> ConfigRead {
    let env = env(&[]);
    let dirs = Dirs::from_env(&env).expect("HOME is set");
    let selected = ConfigPath::select(Some(file), &env, &dirs, Path::new("/"));
    read(&ConfigSource::File(selected), Path::new(HOME)).expect("the file can be read")
}

fn configuration(text: &str) -> (Written, Configuration) {
    let written = write(text.as_bytes());
    match read_at(&written.file) {
        ConfigRead::Read(config) => (written, config),
        other => panic!("not read: {other:?}"),
    }
}

/// The issues of an invalid file, as (key, line, rule).
fn issues(text: &str) -> Vec<(String, u32, Rule)> {
    let written = write(text.as_bytes());
    match read_at(&written.file) {
        ConfigRead::Unreadable(ConfigProblem {
            kind: ProblemKind::Invalid(issues),
            ..
        }) => issues
            .into_iter()
            .map(|ConfigIssue { key, line, rule }| (key, line, rule))
            .collect(),
        other => panic!("{text:?} is not invalid: {other:?}"),
    }
}

fn secret(name: &str) -> SecretName {
    SecretName::try_new(name).expect("a valid secret name")
}

#[test]
fn missing_default_file_uses_no_name() {
    let dir = TempDir::new();
    let env = env(&[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]);
    let dirs = Dirs::from_env(&env).unwrap();
    let selected = ConfigPath::select(None, &env, &dirs, dir.path());
    let read = read(&ConfigSource::File(selected), Path::new(HOME)).unwrap();
    assert_eq!(read, ConfigRead::Missing);
    assert!(!read.uses_name(NOTIFIER));
}

#[test]
fn missing_named_file_is_an_error() {
    let dir = TempDir::new();
    let absent = dir.path().join("absent.toml");
    let env_with = env(&[("PANDRA_CONFIG_FILE", absent.to_str().unwrap())]);
    let dirs = Dirs::from_env(&env_with).unwrap();
    for (row, flag, env, want) in [
        ("flag", Some(absent.as_path()), env(&[]), ConfigOrigin::Flag),
        ("variable", None, env_with, ConfigOrigin::Environment),
    ] {
        let selected = ConfigPath::select(flag, &env, &dirs, dir.path());
        match read(&ConfigSource::File(selected), Path::new(HOME)) {
            Err(ConfigError::NamedFileMissing { path, origin }) => {
                assert_eq!((path, origin), (absent.clone(), want), "{row}");
            }
            other => panic!("{row}: {other:?}"),
        }
    }
}

#[test]
fn console_mouse_takes_a_boolean() {
    for (row, text, want) in [
        ("false", "[console]\nmouse = false\n", Ok(Some(false))),
        (
            "a string",
            "[console]\nmouse = \"no\"\n",
            Err(vec![(
                "console.mouse".to_owned(),
                2,
                Rule::Shape {
                    expected: "a boolean",
                },
            )]),
        ),
        (
            "an unknown key",
            "[console]\ncolour = 1\n",
            Err(vec![("console.colour".to_owned(), 2, Rule::UnknownKey)]),
        ),
    ] {
        let written = write(text.as_bytes());
        let got = match read_at(&written.file) {
            ConfigRead::Read(config) => Ok(config.console.mouse.map(|mouse| mouse.value)),
            ConfigRead::Unreadable(ConfigProblem {
                kind: ProblemKind::Invalid(issues),
                ..
            }) => Err(issues
                .into_iter()
                .map(|ConfigIssue { key, line, rule }| (key, line, rule))
                .collect()),
            other => panic!("{row}: {other:?}"),
        };
        assert_eq!(got, want, "{row}");
    }
}
