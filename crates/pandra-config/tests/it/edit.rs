//! Format-preserving writes to the configuration file: every byte outside the edited part is kept,
//! new parts join their section, and the file is replaced atomically through links.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_config::{
    AllowedDestination, AllowedServer, ConfigEditor, ConfigError, ConfigPath, ConfigProblem,
    ConfigSource, EditError, KeyPath, KeyRule, ProblemKind, Rule, Saved, parse_text, parse_value,
    read, rule_for, secret_ref, string_list,
};
use pandra_fs::{ConfigLock, Dirs, EnvVars, LockDir};
use pandra_package::MethodId;
use pandra_test_support::TempDir;
use proptest::prelude::{Strategy, any, prop, prop_assert_eq, proptest};
use toml_edit::Value;

mod list;

const HOME: &str = "/home/user";

fn key(text: &str) -> KeyPath {
    KeyPath::parse(text).expect("a key path")
}

fn env(vars: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        std::iter::once(("HOME", HOME))
            .chain(vars.iter().copied())
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    )
}

/// The path `--config-file` names.
fn named(file: &Path) -> ConfigPath {
    let env = env(&[]);
    let dirs = Dirs::from_env(&env).expect("HOME is set");
    ConfigPath::select(Some(file), &env, &dirs, Path::new("/"))
}

fn lock(temp: &TempDir, file: &Path) -> ConfigLock {
    let mut locks = LockDir::open(&temp.path().join("locks")).expect("lock dir");
    block_on(locks.configuration(file, || {})).expect("the configuration lock")
}

/// Runs a future that never waits here: no other holder has the lock.
fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// A file with `text`, opened for editing.
fn open_with(temp: &TempDir, text: &str) -> (PathBuf, ConfigLock, ConfigEditor) {
    let file = temp.path().join("config.toml");
    fs::write(&file, text).expect("write the file");
    let lock = lock(temp, &file);
    let editor = ConfigEditor::open(&named(&file), Path::new(HOME), &lock).expect("open");
    (file, lock, editor)
}

#[test]
fn replaces_a_value_inside_an_inline_table() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "defaults = { instruction-sources = [\"home\"], permission-mode = \"auto\" }\n",
    );
    editor
        .set(
            &key("defaults.instruction-sources"),
            string_list(&["repo".to_owned()]),
        )
        .expect("set");
    assert_eq!(
        editor.text(),
        "defaults = { instruction-sources = [\"repo\"], permission-mode = \"auto\" }\n"
    );
}

#[test]
fn sets_a_key_in_an_existing_table_keeping_decor() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "# my targets\n[targets.work]\nharness = \"claude-code\" # cc\n\n[secrets.x]\nenv = \"X\"\n",
    );
    editor
        .set(&key("targets.work.model"), Value::from("m"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "# my targets\n[targets.work]\nharness = \"claude-code\" # cc\nmodel = \"m\"\n\n[secrets.x]\nenv = \"X\"\n"
    );

    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "[targets.work]\nharness = \"claude-code\"\nmodel =  \"old\"   # why\n\n[secrets.x]\nenv = \"X\"\n",
    );
    editor
        .set(&key("targets.work.model"), Value::from("new"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "[targets.work]\nharness = \"claude-code\"\nmodel =  \"new\"   # why\n\n[secrets.x]\nenv = \"X\"\n"
    );
}

#[test]
fn new_parts_join_their_section() {
    // Written one command at a time, the file still reads section by section.
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(&temp, "");
    for (path, value) in [
        ("targets.claude-code.harness", "claude-code"),
        ("defaults.target", "claude-code"),
        ("agents.a.target", "codex"),
        ("targets.codex.harness", "codex"),
        ("agents.b.target", "codex"),
    ] {
        editor.set(&key(path), Value::from(value)).expect("set");
    }
    assert_eq!(
        editor.text(),
        "[defaults]\ntarget = \"claude-code\"\n\n[targets.claude-code]\nharness = \"claude-code\"\n\n[targets.codex]\nharness = \"codex\"\n\n[agents.\"a\"]\ntarget = \"codex\"\n\n[agents.\"b\"]\ntarget = \"codex\"\n"
    );

    // A new part follows the last of its section, before the comments of the next part; the parts
    // already in the file stay where they are.
    let temp = TempDir::new();
    let original = "[targets.a]\nharness = \"claude-code\"\n\n# my secrets\n[secrets.x]\nenv = \"X\"\n\n[defaults]\ntarget = \"a\"\n";
    let (_file, _lock, mut editor) = open_with(&temp, original);
    editor
        .set(&key("targets.b.harness"), Value::from("codex"))
        .expect("set");
    editor
        .set(&key("harnesses.pi.settings.x"), Value::from(1))
        .expect("set");
    editor
        .set(&key("defaults.env.X"), Value::from("1"))
        .expect("set");
    editor
        .set(&key("harnesses.codex.env.Y"), Value::from("2"))
        .expect("set");
    editor
        .set(&key("harnesses.pi.env.Z"), Value::from("3"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "[targets.a]\nharness = \"claude-code\"\n\n[targets.b]\nharness = \"codex\"\n\n[harnesses.pi.settings]\nx = 1\n\n[harnesses.pi.env]\nZ = \"3\"\n\n[harnesses.codex.env]\nY = \"2\"\n\n# my secrets\n[secrets.x]\nenv = \"X\"\n\n[defaults]\ntarget = \"a\"\n\n[defaults.env]\nX = \"1\"\n"
    );

    // A section goes above the headers already inside it, and a blank line keeps it apart from
    // the first header of the file, with that header's comments.
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(&temp, "# mine\n[defaults.env]\nX = \"1\"\n");
    editor
        .set(&key("defaults.target"), Value::from("t"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "[defaults]\ntarget = \"t\"\n\n# mine\n[defaults.env]\nX = \"1\"\n"
    );

    // A note a blank line keeps apart from the header below stays where it is, above the new
    // table, as a removal leaves it.
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "# My settings\n\n[targets.a]\nharness = \"claude-code\"\n\n# notes\n\n# tokens\n[secrets.s]\nenv = \"S\"\n",
    );
    editor
        .set(&key("defaults.target"), Value::from("a"))
        .expect("set");
    editor
        .set(&key("agents.x.env.Y"), Value::from("1"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "# My settings\n\n[defaults]\ntarget = \"a\"\n\n[targets.a]\nharness = \"claude-code\"\n\n# notes\n\n# tokens\n[secrets.s]\nenv = \"S\"\n\n[agents.\"x\"]\nenv.Y = \"1\"\n"
    );
    editor
        .set(&key("harnesses.downloads"), Value::from("manual"))
        .expect("set");
    assert_eq!(
        editor.text(),
        "# My settings\n\n[defaults]\ntarget = \"a\"\n\n[targets.a]\nharness = \"claude-code\"\n\n# notes\n\n[harnesses]\ndownloads = \"manual\"\n\n# tokens\n[secrets.s]\nenv = \"S\"\n\n[agents.\"x\"]\nenv.Y = \"1\"\n"
    );
}

#[test]
fn dotted_keys_and_headers() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(&temp, "");
    editor
        .set(&key("targets.t.harness"), Value::from("claude-code"))
        .expect("set");
    editor
        .set(
            &key("targets.t.env.CLAUDE_CODE_OAUTH_TOKEN"),
            secret_ref("s", None),
        )
        .expect("set");
    editor
        .set(
            &key("targets.t.args"),
            Value::Array(["--a", "b"].into_iter().collect()),
        )
        .expect("set");
    editor
        .set(&key("defaults.env.HTTPS_PROXY"), Value::from("p"))
        .expect("set");
    editor
        .set(&key("harnesses.claude-code.env.X"), Value::from("1"))
        .expect("set");
    editor
        .set(
            &key("harnesses.claude-code.settings.cleanupPeriodDays"),
            Value::from(7),
        )
        .expect("set");
    assert_eq!(
        editor.text(),
        "[defaults.env]\nHTTPS_PROXY = \"p\"\n\n[targets.t]\nharness = \"claude-code\"\nenv.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"s\" }\nargs = [\"--a\", \"b\"]\n\n[harnesses.claude-code.env]\nX = \"1\"\n\n[harnesses.claude-code.settings]\ncleanupPeriodDays = 7\n"
    );
}

#[test]
fn identity_keys_are_quoted() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(&temp, "");
    editor
        .set(
            &KeyPath::new(["agents", "github.com/acme/agents//reviewer", "target"]),
            Value::from("t"),
        )
        .expect("set");
    editor
        .set(
            &KeyPath::new(["agents", "a\"b", "target"]),
            Value::from("t"),
        )
        .expect("set");
    assert_eq!(
        editor.text(),
        "[agents.\"github.com/acme/agents//reviewer\"]\ntarget = \"t\"\n\n[agents.\"a\\\"b\"]\ntarget = \"t\"\n"
    );
}

#[test]
fn remove_takes_the_decor_and_empties() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "[defaults]\ntarget = \"t\"\n\n# work account\n# used by CI\n[targets.t]\nharness = \"claude-code\"\nmodel = \"m\"\n",
    );
    assert!(editor.remove(&key("targets.t.model")).expect("remove"));
    assert_eq!(
        editor.text(),
        "[defaults]\ntarget = \"t\"\n\n# work account\n# used by CI\n[targets.t]\nharness = \"claude-code\"\n"
    );
    assert!(editor.remove(&key("targets.t")).expect("remove"));
    assert_eq!(editor.text(), "[defaults]\ntarget = \"t\"\n");
    assert!(editor.remove(&key("defaults.target")).expect("remove"));
    assert_eq!(editor.text(), "");
    assert!(!editor.remove(&key("defaults.target")).expect("remove"));
}

#[test]
fn remove_in_part_keeps_the_part() {
    // Each row: the file, and the file once `mcp.a.inputs.token` goes inside the part `mcp.a`.
    let rows = [
        (
            "a header with a comment",
            "# work slack\n[mcp.a]\ninputs.token = { secret = \"k\" }\n\n[mcp.b]\ninputs.x = \"y\"\n",
            "# work slack\n[mcp.a]\n\n[mcp.b]\ninputs.x = \"y\"\n",
        ),
        (
            "an inline table",
            "mcp.a = { inputs = { token = { secret = \"k\" } } }\n",
            "mcp.a = {}\n",
        ),
        (
            "another key stays",
            "[mcp.a]\ninputs.token = { secret = \"k\" }\ninputs.team = \"t\"\n",
            "[mcp.a]\ninputs.team = \"t\"\n",
        ),
        (
            "an implicit part",
            "[mcp.a.inputs]\ntoken = { secret = \"k\" }\n\n[agents.x]\nmcp.s = \"a\"\n",
            "[mcp.a]\n\n[agents.x]\nmcp.s = \"a\"\n",
        ),
        (
            "a dotted part",
            "[mcp]\na.inputs.token = { secret = \"k\" }\n",
            "[mcp]\na = {}\n",
        ),
        (
            "a dotted part in an inline table",
            "mcp = { a.inputs.token = { secret = \"k\" } }\n",
            "mcp = { a = {} }\n",
        ),
    ];
    for (label, text, expected) in rows {
        let temp = TempDir::new();
        let (_file, _lock, mut editor) = open_with(&temp, text);
        assert!(
            editor
                .remove_in_part(&key("mcp.a.inputs.token"), &key("mcp.a"))
                .expect("remove"),
            "{label}"
        );
        assert_eq!(editor.text(), expected, "{label}");
        let config = editor.validate().expect(label);
        assert!(config.mcp.contains_key("a"), "{label}: no mcp.a");
    }
}

#[test]
fn removing_the_last_key_keeps_the_comments_above() {
    const SCHEMA: &str = "#:schema https://pandra.io/schemas/config/v0.schema.json\n";
    type Remove = fn(&mut ConfigEditor, &KeyPath) -> Result<bool, EditError>;
    // Each row: the file, the removal and what it removes, and the file after.
    let rows: [(&str, String, Remove, &str, String); 8] = [
        (
            "a removal that empties two tables",
            format!("{SCHEMA}# Team notes\n\n[harnesses.claude-code]\nversion = \"2.1.300\"\n"),
            ConfigEditor::remove,
            "harnesses.claude-code.version",
            format!("{SCHEMA}# Team notes\n\n"),
        ),
        (
            "a removal that empties two tables with notes above each",
            format!("{SCHEMA}\n# A\n\n[mcp]\n\n# B\n\n[mcp.x]\nenv = \"1\"\n"),
            ConfigEditor::remove,
            "mcp.x.env",
            format!("{SCHEMA}\n# A\n\n# B\n\n"),
        ),
        (
            "a removal before another table",
            format!(
                "{SCHEMA}# Team notes\n\n[defaults]\npermission-mode = \"auto\"\n\n# Shared with CI.\n[secrets.tok]\nenv = \"TOK\"\n"
            ),
            ConfigEditor::remove,
            "defaults.permission-mode",
            format!("{SCHEMA}# Team notes\n\n# Shared with CI.\n[secrets.tok]\nenv = \"TOK\"\n"),
        ),
        (
            "a whole first table",
            format!(
                "{SCHEMA}# Team notes\n\n# The work account.\n[targets.work]\nharness = \"claude-code\"\n\n[secrets.tok]\nenv = \"TOK\"\n"
            ),
            ConfigEditor::remove,
            "targets.work",
            format!("{SCHEMA}# Team notes\n\n[secrets.tok]\nenv = \"TOK\"\n"),
        ),
        (
            "an inline table at the top level",
            format!("{SCHEMA}\n# Team notes\n\ndefaults = {{ permission-mode = \"auto\" }}\n"),
            ConfigEditor::remove,
            "defaults.permission-mode",
            format!("{SCHEMA}\n# Team notes\n\n"),
        ),
        (
            "the first of dotted keys at the top level",
            format!(
                "{SCHEMA}\n# Team notes\n\ndefaults.permission-mode = \"auto\"\ndefaults.model = \"m\"\n"
            ),
            ConfigEditor::remove,
            "defaults.permission-mode",
            format!("{SCHEMA}\n# Team notes\n\ndefaults.model = \"m\"\n"),
        ),
        (
            "the last table, whose comments would read as the one before's",
            format!(
                "{SCHEMA}\n[targets.work]\nharness = \"claude-code\"\n\n# Team defaults.\n[defaults]\npermission-mode = \"auto\"\n"
            ),
            ConfigEditor::remove,
            "defaults.permission-mode",
            format!(
                "{SCHEMA}\n[targets.work]\nharness = \"claude-code\"\n\n# Team defaults.\n[defaults]\n"
            ),
        ),
        (
            "a whole table of dotted keys at the top level",
            format!("{SCHEMA}\n# Team notes\n\ndefaults.permission-mode = \"auto\"\n"),
            ConfigEditor::remove,
            "defaults",
            format!("{SCHEMA}\n# Team notes\n\n"),
        ),
    ];
    for (row, text, remove, removed, expected) in rows {
        let temp = TempDir::new();
        let (_file, _lock, mut editor) = open_with(&temp, &text);

        let done = remove(&mut editor, &key(removed)).expect("remove");

        assert!(done, "{row}");
        assert_eq!(editor.text(), expected, "{row}");
    }
}

#[test]
fn a_file_of_comments_keeps_them_above_what_is_set() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n# Team notes\n\n",
    );

    editor
        .set(&key("defaults.permission-mode"), Value::from("bypass"))
        .expect("set");

    assert_eq!(
        editor.text(),
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n# Team notes\n\n[defaults]\npermission-mode = \"bypass\"\n"
    );
}

#[test]
fn a_console_table_goes_before_nested() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(&temp, "[nested]\nmax-depth = 2\n");
    editor
        .set(&key("console.mouse"), Value::from(false))
        .expect("set");
    assert_eq!(
        editor.text(),
        "[console]\nmouse = false\n\n[nested]\nmax-depth = 2\n"
    );
}

#[test]
fn creates_the_file_with_the_schema_line() {
    const CREATED: &str =
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[nested]\nmax-depth = 2\n";

    // A missing file in an existing directory.
    let temp = TempDir::new();
    let file = temp.path().join("config.toml");
    let lock = lock(&temp, &file);
    let mut editor = ConfigEditor::open(&named(&file), Path::new(HOME), &lock).expect("open");
    editor
        .set(&key("nested.max-depth"), Value::from(2))
        .expect("set");
    let saved = editor.save(&lock).expect("save");
    assert_eq!(
        saved,
        Saved {
            path: file.clone(),
            created: true,
            changed: true
        }
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), CREATED);
    assert_eq!(mode(&file), 0o600);

    // The default location, whose directory does not exist yet.
    let temp = TempDir::new();
    let config_home = temp.path().join("xdg");
    let env = env(&[("XDG_CONFIG_HOME", config_home.to_str().expect("UTF-8"))]);
    let dirs = Dirs::from_env(&env).expect("dirs");
    let default = ConfigPath::select(None, &env, &dirs, temp.path());
    let lock = self::lock(&temp, default.path());
    let mut editor = ConfigEditor::open(&default, Path::new(HOME), &lock).expect("open");
    editor
        .set(&key("nested.max-depth"), Value::from(2))
        .expect("set");
    editor.save(&lock).expect("save");
    assert_eq!(mode(&config_home.join("pandra")), 0o700);
    assert_eq!(fs::read_to_string(default.path()).expect("read"), CREATED);
    assert_eq!(mode(default.path()), 0o600);

    // A named file whose directory does not exist.
    let temp = TempDir::new();
    let file = temp.path().join("missing/config.toml");
    let lock = self::lock(&temp, &file);
    match ConfigEditor::open(&named(&file), Path::new(HOME), &lock) {
        Err(ConfigError::DirectoryMissing { path }) => assert_eq!(path, file),
        other => panic!("not refused: {other:?}"),
    }
    assert!(!temp.path().join("missing").exists());
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn writes_through_a_link_atomically() {
    let temp = TempDir::new();
    let dir = temp.path().join("dir");
    fs::create_dir(&dir).expect("mkdir");
    let real = dir.join("real.toml");
    let link = dir.join("config.toml");
    fs::write(&real, "[nested]\nmax-depth = 1\n").expect("write");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o664)).expect("chmod");
    symlink("real.toml", &link).expect("link");

    let lock = lock(&temp, &link);
    let mut editor = ConfigEditor::open(&named(&link), Path::new(HOME), &lock).expect("open");
    editor
        .set(&key("nested.max-depth"), Value::from(3))
        .expect("set");
    let saved = editor.save(&lock).expect("save");
    assert_eq!(saved.path, fs::canonicalize(&real).expect("canonical"));
    assert_eq!(
        fs::read_to_string(&real).expect("read"),
        "[nested]\nmax-depth = 3\n"
    );
    assert!(
        fs::symlink_metadata(&link)
            .expect("link metadata")
            .file_type()
            .is_symlink()
    );
    let mut names: Vec<_> = fs::read_dir(&dir)
        .expect("read dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["config.toml", "real.toml"]);
    assert_eq!(mode(&real), 0o664);
}

#[test]
fn relative_paths_resolve_as_a_read_does_through_a_link() {
    let temp = TempDir::new();
    let dir = temp.path().join("dir");
    fs::create_dir_all(dir.join("dotfiles")).expect("mkdir");
    let real = dir.join("dotfiles/real.toml");
    let link = dir.join("config.toml");
    fs::write(&real, "[secrets.k]\nfile = \"keys/k\"\n").expect("write");
    symlink("dotfiles/real.toml", &link).expect("link");
    let lock = lock(&temp, &link);
    let editor = ConfigEditor::open(&named(&link), Path::new(HOME), &lock).expect("open");
    let name = pandra_protocol::SecretName::try_new("k").expect("a name");
    let edited = editor.validate().expect("valid");
    let from_disk = read(&ConfigSource::File(named(&link)), Path::new(HOME)).expect("read");
    let shown = |config: &pandra_config::Configuration| {
        format!("{:?}", config.secret(&name).expect("the secret").value)
    };
    assert_eq!(
        shown(&edited),
        shown(from_disk.configuration().expect("read"))
    );
    assert!(shown(&edited).contains(&dir.join("keys/k").display().to_string()));
}

#[test]
fn rejects_invalid_results() {
    let temp = TempDir::new();
    let (file, lock, mut editor) = open_with(&temp, "[defaults]\npermission-mode = \"auto\"\n");
    editor
        .set(&key("defaults.permission-mode"), Value::from("root"))
        .expect("set");
    match editor.save(&lock) {
        Err(ConfigError::Invalid(ConfigProblem {
            kind: ProblemKind::Invalid(issues),
            ..
        })) => {
            assert!(
                issues
                    .iter()
                    .any(|issue| matches!(issue.rule, Rule::InvalidValue { .. })),
                "{issues:?}"
            );
        }
        other => panic!("saved: {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "[defaults]\npermission-mode = \"auto\"\n"
    );
}

#[test]
fn set_backend() {
    let kind = match rule_for(&key("defaults.backend")) {
        KeyRule::Settable(kind) => kind,
        other => panic!("not settable: {other:?}"),
    };
    assert_eq!(
        parse_value(kind, "docker").err(),
        Some("one of host, vm".to_owned())
    );
    let temp = TempDir::new();
    let (file, lock, mut editor) = open_with(
        &temp,
        "[defaults]
permission-mode = \"auto\"\n",
    );
    editor
        .set(
            &key("defaults.backend"),
            parse_value(kind, "vm").expect("a backend"),
        )
        .expect("set");
    editor.save(&lock).expect("saved");
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "[defaults]\npermission-mode = \"auto\"\nbackend = \"vm\"\n"
    );
}

#[test]
fn set_in_inline_tables() {
    let temp = TempDir::new();
    let (file, lock, mut editor) = open_with(
        &temp,
        "vm = { cpus = 2 }\nagents.\"a\" = { vm = { cpus = 1 } }\n",
    );
    editor
        .set(&key("vm.memory"), Value::from("4GiB"))
        .expect("set");
    editor
        .set(&key("agents.\"a\".vm.memory"), Value::from("1GiB"))
        .expect("set");
    editor.save(&lock).expect("saved");
    let text = fs::read_to_string(&file).expect("read");
    assert_eq!(text.lines().count(), 2, "both tables stay inline: {text}");
    let config = parse_text(&file, &text, Path::new(HOME)).expect("the reader takes it");
    let memory = |vm: &pandra_config::VmTable| {
        vm.memory
            .as_ref()
            .map(|memory| (memory.value.to_string(), memory.at.line))
    };
    assert_eq!(memory(&config.vm), Some(("4GiB".to_owned(), 1)));
    let agent = &config.agent("a").expect("the agent").value.vm;
    assert_eq!(memory(agent), Some(("1GiB".to_owned(), 2)));
}

#[test]
fn refuses_a_result_the_reader_would_refuse_as_too_large() {
    let temp = TempDir::new();
    let (file, lock, mut editor) = open_with(&temp, "[defaults]\npermission-mode = \"auto\"\n");
    // One argument whose control characters TOML writes six bytes each: 700 KiB that would
    // save as more than the reader's 4 MiB.
    let argument = format!("https://a.example/{}", "\u{1}".repeat(700 * 1024));
    let record = AllowedServer {
        inputs: BTreeMap::new(),
        destination: AllowedDestination::Method {
            id: MethodId::from("npm:mcp-remote"),
            arguments: vec![argument],
        },
    };
    editor
        .set_allowed_server("a", "bridge", &record)
        .expect("set the record");
    assert!(
        matches!(
            editor.save(&lock),
            Err(ConfigError::Invalid(ConfigProblem {
                kind: ProblemKind::TooLarge,
                ..
            }))
        ),
        "a file past the reader's limit is not saved"
    );
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "[defaults]\npermission-mode = \"auto\"\n"
    );
}

#[test]
fn key_path_rows() {
    let path = key("agents.\"a/b\".env.X");
    assert_eq!(path.segments(), ["agents", "a/b", "env", "X"]);
    assert_eq!(path.to_string(), "agents.\"a/b\".env.X");
    let error = KeyPath::parse("a..b").expect_err("an empty segment");
    assert_ne!(error.message, "");
}

#[test]
fn a_key_with_control_characters_is_printed_escaped() {
    // NUL and DEL are the counterexamples `a_printed_key_reads_back` found: TOML takes them in no
    // string. A tab and NEL, a C1 control, are valid TOML but escaped too, since keys are shown.
    let path = KeyPath::new(["a\u{0}b", "\t\u{7f}\u{85}"]);
    assert_eq!(path.to_string(), r#""a\u0000b"."\u0009\u007F\u0085""#);
}

/// Text of any characters, control characters included, which `any::<String>()` leaves out.
fn any_text() -> impl Strategy<Value = String> {
    prop::collection::vec(any::<char>(), 0..8).prop_map(String::from_iter)
}

proptest! {
    #[test]
    fn a_printed_key_reads_back(segments in prop::collection::vec(any_text(), 1..4)) {
        let path = KeyPath::new(segments);
        prop_assert_eq!(KeyPath::parse(&path.to_string()), Ok(path));
    }
}

#[test]
fn the_schema_line_stays_when_the_first_table_goes() {
    const SCHEMA: &str = "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n";
    let temp = TempDir::new();
    let file = temp.path().join("config.toml");
    fs::write(
        &file,
        format!("{SCHEMA}# my secrets\n[secrets.a]\nfile = \"/a\"\n\n[nested]\nmax-depth = 2\n"),
    )
    .expect("write");
    let lock = lock(&temp, &file);
    let mut editor = ConfigEditor::open(&named(&file), Path::new(HOME), &lock).expect("open");
    // Unchanged, the text is the file's.
    assert_eq!(editor.text(), fs::read_to_string(&file).expect("read"));
    assert!(editor.remove(&key("secrets.a")).expect("remove"));
    editor
        .set(&key("secrets.a.env"), Value::from("A"))
        .expect("set");
    let text = editor.text();
    assert!(text.starts_with(SCHEMA), "{text}");
    assert_eq!(text.matches("#:schema").count(), 1, "{text}");
    assert!(!text.contains("\n\n\n"), "{text}");
    // The table's own comment goes with it.
    assert!(!text.contains("# my secrets"), "{text}");
    // Lines count from the top of the file, the schema line included.
    let line = text
        .lines()
        .position(|line| line == "[secrets.a]")
        .expect("the new table")
        + 1;
    let config = editor.validate().expect("valid");
    assert_eq!(
        config
            .secret(&pandra_protocol::SecretName::try_new("a").expect("a name"))
            .map(|secret| usize::try_from(secret.at.line).expect("a line fits")),
        Some(line),
        "{text}"
    );
}
