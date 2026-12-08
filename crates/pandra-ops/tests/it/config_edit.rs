//! `pandra config edit` with a fake editor: a script that copies a prepared text over the copy it
//! is given, run through the shell from a directory whose name has a space.

use crate::config_common;

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use config_common::{EXAMPLE, Setup, block_on};
use pandra_ops::{
    Answer, Context, ContextOptions, EditRequest, EventSink, Interaction, PromptError, Prompter,
    Question, config_edit,
};
use pandra_protocol::{EditAction, ErrorCode, Event};
use pandra_test_support::TempDir;

/// The fake editor: the n-th start copies `$FAKE_RESULT/<n>` over the copy, appends a line to
/// `$FAKE_SIDE_EFFECT` when it is set, and exits with `$FAKE_EXIT`.
const EDITOR: &str = r#"#!/bin/sh
n=$(($(cat "$FAKE_RESULT/count" 2>/dev/null || echo 0) + 1))
echo "$n" > "$FAKE_RESULT/count"
cp "$FAKE_RESULT/$n" "$1"
if [ -n "$FAKE_SIDE_EFFECT" ]; then echo '# changed' >> "$FAKE_SIDE_EFFECT"; fi
exit "${FAKE_EXIT:-0}"
"#;

/// The editor script and the texts it hands back, one per start.
struct Editor {
    dir: TempDir,
}

impl Editor {
    fn new(results: &[&str]) -> Self {
        let editor = Self {
            dir: TempDir::new(),
        };
        let script = editor.script();
        fs::create_dir_all(script.parent().expect("a directory")).expect("mkdir");
        fs::write(&script, EDITOR).expect("write the editor");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::create_dir_all(editor.results()).expect("mkdir");
        for (index, text) in results.iter().enumerate() {
            fs::write(editor.results().join((index + 1).to_string()), text).expect("write");
        }
        editor
    }

    fn script(&self) -> PathBuf {
        self.dir.path().join("my editor/fake")
    }

    fn results(&self) -> PathBuf {
        self.dir.path().join("results")
    }

    /// The editor text as `$VISUAL` would hold it: the quoted path.
    fn request(&self) -> EditRequest {
        EditRequest {
            editor: format!("\"{}\"", self.script().display()).into(),
        }
    }

    fn starts(&self) -> usize {
        fs::read_to_string(self.results().join("count"))
            .map_or(0, |count| count.trim().parse().expect("a count"))
    }
}

/// Answers each question with the next of its answers.
#[derive(Debug)]
struct Scripted(Mutex<Vec<Answer>>);

impl Prompter for Scripted {
    fn ask(&self, _: &Question) -> Result<Answer, PromptError> {
        Ok(self.0.lock().expect("lock").remove(0))
    }
}

/// Keeps the warnings.
#[derive(Debug, Default)]
struct Warnings(Mutex<Vec<String>>);

impl EventSink for Warnings {
    fn emit(&self, event: Event) {
        if let Event::Warning(issue) = event {
            self.0.lock().expect("lock").push(issue.message);
        }
    }
}

fn edit_cx(
    setup: &Setup,
    editor: &Editor,
    extra: &[(&str, &str)],
    answers: Vec<Answer>,
) -> (Context, Arc<Warnings>) {
    let results = editor.results().to_string_lossy().into_owned();
    let mut vars = vec![("PATH", "/usr/bin:/bin"), ("FAKE_RESULT", results.as_str())];
    vars.extend_from_slice(extra);
    let options = ContextOptions {
        interaction: Interaction::Terminal,
        ..ContextOptions::default()
    };
    let warnings = Arc::new(Warnings::default());
    let cx = setup
        .cx_in(setup.temp.path(), &vars, options)
        .with_prompter(Arc::new(Scripted(Mutex::new(answers))))
        .with_events(Arc::<Warnings>::clone(&warnings));
    (cx, warnings)
}

/// No copy is left in the data directory.
fn assert_no_copy(setup: &Setup) {
    let tmp = setup.temp.path().join("home/.local/share/pandra/tmp");
    let left: Vec<_> = fs::read_dir(&tmp).map_or_default(|entries| {
        entries
            .map(|entry| entry.expect("entry").file_name())
            .collect()
    });
    assert!(left.is_empty(), "left in tmp: {left:?}");
}

const EDITED: &str = "[nested]\nmax-depth = 2\n";

#[test]
fn without_a_terminal_the_error_lists_the_alternatives() {
    let setup = Setup::new(EXAMPLE);
    let editor = Editor::new(&[EDITED]);
    let error = block_on(config_edit(&setup.cx(), editor.request()))
        .expect_err("no terminal")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    let commands: Vec<&str> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        commands,
        [
            "pandra config set KEY VALUE",
            "pandra config unset KEY",
            "pandra config secret set NAME ...",
            "pandra config target set NAME ...",
            "pandra config mcp set NAME ...",
            "pandra config path",
            "pandra config validate",
        ]
    );
    // Allowing a server to receive values is the user's decision.
    let needs_user: Vec<bool> = error
        .remediation
        .iter()
        .map(|step| step.needs_user)
        .collect();
    assert_eq!(needs_user, [false, false, false, false, true, false, false]);
    assert_eq!(editor.starts(), 0);
}

#[test]
fn saves_a_valid_edit_and_keeps_the_link() {
    let setup = Setup::new(EXAMPLE);
    let real = setup.temp.path().join("real.toml");
    fs::rename(setup.file(), &real).expect("move");
    symlink(&real, setup.file()).expect("link");
    let editor = Editor::new(&[EDITED]);
    let (cx, _) = edit_cx(&setup, &editor, &[], Vec::new());
    let document = block_on(config_edit(&cx, editor.request())).expect("edit");
    assert_eq!(document.action, EditAction::Saved);
    assert_eq!(fs::read_to_string(&real).expect("read"), EDITED);
    assert!(
        fs::symlink_metadata(setup.file())
            .expect("link")
            .file_type()
            .is_symlink()
    );
    assert_no_copy(&setup);

    // An original that is not TOML is repaired.
    let setup = Setup::new("[a\n");
    let editor = Editor::new(&[EDITED]);
    let (cx, _) = edit_cx(&setup, &editor, &[], Vec::new());
    block_on(config_edit(&cx, editor.request())).expect("repaired");
    assert_eq!(setup.text(), EDITED);

    // A missing original starts with the schema line, and is created 0600.
    let setup = Setup::new("");
    fs::remove_file(setup.file()).expect("remove");
    let edited = format!("{}\n\n{EDITED}", pandra_config::SCHEMA_LINE);
    let editor = Editor::new(&[&edited]);
    let (cx, _) = edit_cx(&setup, &editor, &[], Vec::new());
    let document = block_on(config_edit(&cx, editor.request())).expect("created");
    assert_eq!(document.action, EditAction::Saved);
    assert_eq!(setup.text(), edited);
    let mode = fs::metadata(setup.file())
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn invalid_edit_offers_edit_again() {
    // `permision` is on line 12, as in the specification's example of the message.
    let invalid = format!(
        "{}[agents.\"ghcr.io/acme/reporter\"]\npermision = \"auto\"\n",
        "#\n".repeat(10)
    );
    let valid = invalid.replace("permision", "permission-mode");
    let setup = Setup::new(EXAMPLE);
    let editor = Editor::new(&[&invalid, &valid]);
    let (cx, warnings) = edit_cx(&setup, &editor, &[], vec![Answer::Yes]);
    let document = block_on(config_edit(&cx, editor.request())).expect("edit");
    assert_eq!(document.action, EditAction::Saved);
    assert_eq!(setup.text(), valid);
    assert_eq!(
        *warnings.0.lock().expect("lock"),
        ["config.toml:12: unknown key \"permision\" in [agents.\"ghcr.io/acme/reporter\"]"]
    );

    let setup = Setup::new(EXAMPLE);
    let editor = Editor::new(&[&invalid]);
    let (cx, _) = edit_cx(&setup, &editor, &[], vec![Answer::No]);
    let document = block_on(config_edit(&cx, editor.request())).expect("discarded");
    assert_eq!(document.action, EditAction::Discarded);
    assert_eq!(setup.text(), EXAMPLE);
    assert_no_copy(&setup);
}

#[test]
fn cancelling_edit_again_keeps_the_copy() {
    let invalid = "[agents.\"ghcr.io/acme/reporter\"]\npermision = \"auto\"\n";
    let setup = Setup::new(EXAMPLE);
    let editor = Editor::new(&[invalid]);
    let (cx, _) = edit_cx(&setup, &editor, &[], vec![Answer::Cancelled]);

    let error = block_on(config_edit(&cx, editor.request()))
        .expect_err("cancelled")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::Interrupted);
    let copy = error.details.as_ref().expect("details")["copy"]
        .as_str()
        .expect("the copy")
        .to_owned();
    assert_eq!(
        fs::read_to_string(Path::new(&copy)).expect("the copy"),
        invalid
    );
    assert_eq!(setup.text(), EXAMPLE);
}

#[test]
fn concurrent_change_keeps_the_copy() {
    let setup = Setup::new(EXAMPLE);
    let editor = Editor::new(&[EDITED]);
    let file = setup.file().to_string_lossy().into_owned();
    let (cx, _) = edit_cx(
        &setup,
        &editor,
        &[("FAKE_SIDE_EFFECT", file.as_str())],
        Vec::new(),
    );
    let error = block_on(config_edit(&cx, editor.request()))
        .expect_err("changed meanwhile")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ConfigurationChanged);
    let copy = error.details.as_ref().expect("details")["copy"]
        .as_str()
        .expect("the copy")
        .to_owned();
    assert_eq!(
        fs::read_to_string(Path::new(&copy)).expect("the copy"),
        EDITED
    );
    assert_eq!(setup.text(), format!("{EXAMPLE}# changed\n"));
}
