//! Choosing a plugin's skills and hooks on a terminal: what is checked, and what the answer
//! writes.

use std::fs;
use std::sync::Arc;

use crate::common::Fixture;
use crate::scripted_prompter::ScriptedPrompter;
use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AddRequest, AddSource, Answer, ConfirmDefault, ContextOptions, Interaction, OpError, Question,
    Selection, add,
};
use pandra_protocol::{AddDocument, ComponentKind, ErrorCode};

use super::{SKILL_A, commit_plugin, define_on_base, definition, plugin_request, tag};

/// Adds on a terminal whose answers are `answers`, and gives what was asked.
async fn add_on_terminal(
    fixture: &Fixture,
    request: AddRequest,
    answers: Vec<Answer>,
) -> (Result<AddDocument, OpError>, Vec<Question>) {
    add_on_terminal_with(fixture, request, answers, ContextOptions::default()).await
}

/// [`add_on_terminal`] with `options`, on a terminal.
async fn add_on_terminal_with(
    fixture: &Fixture,
    request: AddRequest,
    answers: Vec<Answer>,
    options: ContextOptions,
) -> (Result<AddDocument, OpError>, Vec<Question>) {
    let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));
    let cx = ContextBuilder::new(fixture.project())
        .vars(fixture.env())
        .options(ContextOptions {
            interaction: Interaction::Terminal,
            ..options
        })
        .build()
        .expect("a context")
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));
    let result = add(&cx, request).await;
    (result, prompter.asked())
}

/// The rows of the one question asked, and the ones it started with checked.
fn rows(asked: &[Question]) -> (Vec<Vec<String>>, Vec<usize>) {
    let [
        Question::Select {
            choices,
            selection: Selection::Many,
            checked,
            ..
        },
    ] = asked
    else {
        panic!("one question of several rows: {asked:?}")
    };
    let cells = choices.iter().map(|choice| choice.cells.clone()).collect();
    (cells, checked.clone())
}

#[tokio::test]
async fn unchecked_skills_are_written_as_exclusions() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let (result, asked) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![0])],
    )
    .await;
    let document = result.expect("added");

    let (cells, checked) = rows(&asked);
    assert_eq!(cells, [["demo:a"], ["demo:b"]]);
    assert_eq!(checked, [0, 1]);
    let toml = definition(&fixture);
    assert!(
        toml.ends_with("tag = \"plugin-v1\"\nexclude-skills = [\"b\"]\n"),
        "{toml}"
    );
    assert_eq!(document.plugins[0].skills, ["a"]);
}

#[tokio::test]
async fn the_question_starts_from_the_table_and_replaces_its_exclusions() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    plugin_added(&fixture, &["b"]).await;

    let (result, asked) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![0, 1])],
    )
    .await;
    result.expect("added again");

    let (_, checked) = rows(&asked);
    assert_eq!(
        checked,
        [0],
        "b starts unchecked, as the table leaves it out"
    );
    let toml = definition(&fixture);
    assert!(!toml.contains("exclude-skills"), "{toml}");
}

#[tokio::test]
async fn a_skill_whose_name_is_used_starts_unchecked_and_marked() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n");
    let (result, asked) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![1])],
    )
    .await;
    result.expect("added without the clash");

    let (cells, checked) = rows(&asked);
    assert_eq!(
        cells[0],
        ["demo:a (already used by [skills.a], pandra.toml:3)"]
    );
    assert_eq!(checked, [1]);
    assert!(
        definition(&fixture).ends_with("exclude-skills = [\"a\"]\n"),
        "{}",
        definition(&fixture)
    );
}

#[tokio::test]
async fn a_skill_the_base_keeps_is_marked_with_the_base() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    define_on_base(
        &fixture,
        &[("skills/a/SKILL.md", SKILL_A)],
        "\n[skills.a]\npath = \"skills/a\"\n",
    );
    let (result, asked) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![1])],
    )
    .await;
    result.expect("added without the clash");

    let (cells, checked) = rows(&asked);
    assert_eq!(cells[0], ["demo:a (already used by [base], pandra.toml:3)"]);
    assert_eq!(checked, [1]);
}

#[tokio::test]
async fn checking_a_used_name_shows_the_command_with_the_choice() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n");
    let before = definition(&fixture);
    let (result, _) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![0, 1])],
    )
    .await;
    let error = result.expect_err("a clash");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(
        error.to_error_object().remediation[0]
            .command
            .as_deref()
            .unwrap_or_default(),
        format!(
            "pandra add --plugin --git {} --path plugins/demo --tag plugin-v1 --exclude-skill a",
            fixture.git_url()
        )
    );
    assert_eq!(definition(&fixture), before);
}

/// `--exclude-skill` adds to the table's list, so a choice that takes back a skill the table
/// leaves out has no command that gives it, and none is shown.
#[tokio::test]
async fn a_choice_no_flag_gives_shows_no_command() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define(&format!(
        "\n[skills.a]\npath = \"skills/a\"\n\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\nexclude-skills = [\"a\", \"b\"]\n",
        fixture.git_url()
    ));
    let before = definition(&fixture);
    let (result, _) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &[]),
        vec![Answer::Selected(vec![0, 1])],
    )
    .await;
    let error = result.expect_err("a clash");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(error.to_error_object().remediation, []);
    assert_eq!(definition(&fixture), before);
}

#[tokio::test]
async fn choosing_no_skill_writes_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let before = definition(&fixture);
    for answer in [Answer::Selected(Vec::new()), Answer::Cancelled] {
        let (result, _) = add_on_terminal(
            &fixture,
            plugin_request(&fixture, tag("plugin-v1"), &[]),
            vec![answer],
        )
        .await;
        assert_eq!(
            result.expect_err("nothing chosen").code(),
            ErrorCode::Interrupted
        );
        assert_eq!(definition(&fixture), before);
        assert!(!fixture.project().join("pandra.lock").exists());
        assert_eq!(fixture.kept_sources(), 0);
    }
}

#[tokio::test]
async fn exclude_skill_on_a_terminal_asks_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    // The prompter has no answer, so a question would fail the test.
    let (result, asked) = add_on_terminal(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &["b"]),
        Vec::new(),
    )
    .await;
    result.expect("added");
    assert_eq!(asked, []);
    assert!(definition(&fixture).ends_with("exclude-skills = [\"b\"]\n"));
}

#[tokio::test]
async fn the_answer_keeps_a_table_with_skills_in_its_form() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let taking = |skills: &[&str]| AddRequest {
        skills: skills.iter().map(|name| (*name).to_owned()).collect(),
        ..plugin_request(&fixture, tag("plugin-v1"), &[])
    };
    // `--skill` on a terminal asks nothing either: the prompter has no answer.
    let (result, asked) = add_on_terminal(&fixture, taking(&["a"]), Vec::new()).await;
    result.expect("added");
    assert_eq!(asked, []);

    let (result, asked) =
        add_on_terminal(&fixture, taking(&[]), vec![Answer::Selected(vec![1])]).await;
    result.expect("added again");

    let (_, checked) = rows(&asked);
    assert_eq!(
        checked,
        [0],
        "only a starts checked, as the table takes only it"
    );
    let toml = definition(&fixture);
    assert!(toml.ends_with("skills = [\"b\"]\n"), "{toml}");
}

/// Adds the plugin off a terminal, leaving out `exclude`.
async fn plugin_added(fixture: &Fixture, exclude: &[&str]) {
    super::add_plugin(fixture, plugin_request(fixture, tag("plugin-v1"), exclude))
        .await
        .expect("added");
}

#[tokio::test]
async fn accepting_the_table_as_it_is_changes_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let taking = |skills: &[&str]| AddRequest {
        skills: skills.iter().map(|name| (*name).to_owned()).collect(),
        ..plugin_request(&fixture, tag("plugin-v1"), &[])
    };
    for skills in [["b"], ["a"]] {
        super::add_plugin(&fixture, taking(&skills))
            .await
            .expect("added");
    }
    let before = definition(&fixture);
    assert!(before.ends_with("skills = [\"b\", \"a\"]\n"), "{before}");

    // The picker gives the skills in the plugin's order, a then b, and the table keeps its own.
    let (result, _) =
        add_on_terminal(&fixture, taking(&[]), vec![Answer::Selected(vec![0, 1])]).await;
    let document = result.expect("added again");

    assert_eq!(definition(&fixture), before);
    assert_eq!(document.updated, []);
    assert_eq!(document.unchanged.len(), 1);
    assert_eq!(document.plugins, []);
}

/// A hooks file with a `PreToolUse` hook on `Bash`, which an agent takes, and a `Notification`
/// hook, which it does not.
const HOOKS: &str = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"${CLAUDE_PLUGIN_ROOT}/check.sh"}]}],"Notification":[{"hooks":[{"type":"command","command":"notify"}]}]}}"#;

/// A hooks file whose only hook an agent does not take.
const NOT_TAKEN_ONLY: &str =
    r#"{"hooks":{"Notification":[{"hooks":[{"type":"command","command":"notify"}]}]}}"#;

/// Writes the plugin `p` of two skills at `p` in the project, with `hooks` as its
/// `hooks/hooks.json`.
fn local_plugin(fixture: &Fixture, hooks: &str) {
    let dir = fixture.project().join("p");
    for (path, text) in [
        (".claude-plugin/plugin.json", r#"{"name":"p"}"#),
        ("skills/a/SKILL.md", SKILL_A),
        (
            "skills/b/SKILL.md",
            "---\nname: b\ndescription: B.\n---\nB\n",
        ),
        ("hooks/hooks.json", hooks),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("directory");
        fs::write(path, text).expect("write");
    }
}

/// `pandra add --plugin ./p`.
fn local_request() -> AddRequest {
    AddRequest {
        source: AddSource::Input {
            text: "./p".to_owned(),
            path: None,
            git_ref: None,
        },
        kind: ComponentKind::Plugin,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    }
}

/// The message and the default of each yes-or-no question in `asked`.
fn confirms(asked: &[Question]) -> Vec<(String, ConfirmDefault)> {
    asked
        .iter()
        .filter_map(|question| match question {
            Question::Confirm { message, default } => Some((message.clone(), *default)),
            _ => None,
        })
        .collect()
}

/// The question about `HOOKS`.
const QUESTION: &str = "The hooks of the plugin `p` run these commands on this machine as the agent works:\n  PreToolUse Bash runs ${CLAUDE_PLUGIN_ROOT}/check.sh\nNot taken:\n  Notification (an event Pandra does not deliver)\nTake the hooks of `p`?";

/// A plugin's command and an event it names reach the question escaped, so they cannot act on the
/// terminal.
#[tokio::test]
async fn the_hooks_question_escapes_the_plugin_s_text() {
    let fixture = Fixture::new();
    local_plugin(
        &fixture,
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x\u001b[2J"}]}],"E\u001b[2J":[]}}"#,
    );
    fixture.define("");

    let (result, asked) = add_on_terminal(
        &fixture,
        local_request(),
        vec![Answer::Selected(vec![0, 1]), Answer::Yes],
    )
    .await;
    result.expect("added");

    assert_eq!(
        confirms(&asked),
        [(
            "The hooks of the plugin `p` run these commands on this machine as the agent works:\n  Stop runs x\\u{1b}[2J\nNot taken:\n  E\\u{1b}[2J (an event Pandra does not deliver)\nTake the hooks of `p`?".to_owned(),
            ConfirmDefault::Yes
        )]
    );
}

#[tokio::test]
async fn hooks_on_terminal() {
    let table = "\n[plugins.p]\npath = \"p\"\n";
    let table_off = "\n[plugins.p]\npath = \"p\"\nhooks = false\n";
    let rows = [
        (
            "a new table, the default",
            "",
            Answer::Yes,
            ConfirmDefault::Yes,
            format!("name = \"agent\"\n{table}"),
            (1, 0, 0),
        ),
        (
            "a new table, no",
            "",
            Answer::No,
            ConfirmDefault::Yes,
            format!("name = \"agent\"\n{table_off}"),
            (1, 0, 0),
        ),
        (
            "hooks = false, the default",
            table_off,
            Answer::No,
            ConfirmDefault::No,
            format!("name = \"agent\"\n{table_off}"),
            (0, 0, 1),
        ),
        (
            "hooks = false, yes",
            table_off,
            Answer::Yes,
            ConfirmDefault::No,
            format!("name = \"agent\"\n{table}"),
            (0, 1, 0),
        ),
        (
            "an inline table, no",
            "plugins = { p = { path = \"p\" } }\n",
            Answer::No,
            ConfirmDefault::Yes,
            "name = \"agent\"\nplugins = { p = { path = \"p\", hooks = false } }\n".to_owned(),
            (0, 1, 0),
        ),
    ];
    for (name, tables, answer, default, expected, counts) in rows {
        let fixture = Fixture::new();
        local_plugin(&fixture, HOOKS);
        fixture.define(tables);

        let (result, asked) = add_on_terminal(
            &fixture,
            local_request(),
            vec![Answer::Selected(vec![0, 1]), answer],
        )
        .await;
        let document = result.expect(name);

        assert_eq!(confirms(&asked), [(QUESTION.to_owned(), default)], "{name}");
        assert_eq!(definition(&fixture), expected, "{name}");
        let written = (
            document.added.len(),
            document.updated.len(),
            document.unchanged.len(),
        );
        assert_eq!(written, counts, "{name}");
        // A table that changed shows the plugin's report.
        assert_eq!(document.plugins.len(), counts.0 + counts.1, "{name}");
    }
}

#[tokio::test]
async fn cancelling_the_hooks_question_writes_nothing() {
    let fixture = Fixture::new();
    local_plugin(&fixture, HOOKS);
    fixture.define("");

    let (result, asked) = add_on_terminal(
        &fixture,
        local_request(),
        vec![Answer::Selected(vec![0]), Answer::Cancelled],
    )
    .await;

    assert_eq!(
        result.expect_err("cancelled").code(),
        ErrorCode::Interrupted
    );
    assert_eq!(confirms(&asked).len(), 1);
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}

#[tokio::test]
async fn no_hooks_writes_hooks_false_without_reading_them() {
    for (name, hooks) in [("hooks", HOOKS), ("hooks that are not JSON", "{")] {
        let fixture = Fixture::new();
        local_plugin(&fixture, hooks);
        fixture.define("");

        let (result, asked) = add_on_terminal(
            &fixture,
            AddRequest {
                no_hooks: true,
                ..local_request()
            },
            vec![Answer::Selected(vec![0, 1])],
        )
        .await;
        result.expect(name);

        assert_eq!(confirms(&asked), [], "{name}");
        assert_eq!(
            definition(&fixture),
            "name = \"agent\"\n\n[plugins.p]\npath = \"p\"\nhooks = false\n",
            "{name}"
        );
    }
}

#[tokio::test]
async fn hooks_that_are_not_json_stop_the_question() {
    let fixture = Fixture::new();
    local_plugin(&fixture, "{");
    fixture.define("");

    let (result, _) = add_on_terminal(
        &fixture,
        local_request(),
        vec![Answer::Selected(vec![0, 1])],
    )
    .await;

    assert_eq!(
        result.expect_err("refused").code(),
        ErrorCode::PluginInvalid
    );
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}

/// Hooks that a package cannot hold refuse the plugin before the hooks question, whose list would
/// not be whole, and the step adds it without them, with the command's `--no-config`.
#[tokio::test]
async fn hooks_past_the_bounds_refuse_before_the_question() {
    let fixture = Fixture::new();
    let handlers = vec![r#"{"type":"command","command":"x"}"#; 1001].join(",");
    local_plugin(
        &fixture,
        &format!(r#"{{"hooks":{{"Stop":[{{"hooks":[{handlers}]}}]}}}}"#),
    );
    fixture.define("");

    let (result, asked) = add_on_terminal_with(
        &fixture,
        local_request(),
        vec![Answer::Selected(vec![0, 1]), Answer::Yes],
        ContextOptions {
            no_config: true,
            ..ContextOptions::default()
        },
    )
    .await;
    let error = result.expect_err("refused").to_error_object();

    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert_eq!(confirms(&asked), []);
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
    let step = error.remediation[0].command.clone().expect("a step");
    assert_eq!(step, "pandra --no-config add --plugin ./p --no-hooks");
    let mut words = shlex::split(&step).expect("a shell command line");
    words[0] = pandra_test_support::workspace_bin("pandra")
        .to_string_lossy()
        .into_owned();
    let env = pandra_fs::EnvVars::from_vars(
        fixture
            .env()
            .into_iter()
            .map(|(name, value)| (name.into(), value)),
    );
    let out = crate::common::command_with_env(&words[0], &env)
        .args(&words[1..])
        .current_dir(fixture.project())
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[plugins.p]\npath = \"p\"\nhooks = false\n"
    );
}

#[tokio::test]
async fn a_plugin_without_a_hook_to_take_asks_nothing_about_hooks() {
    let fixture = Fixture::new();
    local_plugin(&fixture, NOT_TAKEN_ONLY);
    fixture.define("");

    let (result, asked) = add_on_terminal(
        &fixture,
        local_request(),
        vec![Answer::Selected(vec![0, 1])],
    )
    .await;
    result.expect("added");

    assert_eq!(confirms(&asked), []);
    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[plugins.p]\npath = \"p\"\n"
    );
}

#[tokio::test]
async fn hooks_off_a_terminal() {
    let table_off = "\n[plugins.p]\npath = \"p\"\nhooks = false\n";
    let rows = [
        (
            "a new table takes them",
            HOOKS,
            "",
            "name = \"agent\"\n\n[plugins.p]\npath = \"p\"\n".to_owned(),
        ),
        (
            "hooks = false stays",
            HOOKS,
            table_off,
            format!("name = \"agent\"\n{table_off}"),
        ),
        (
            "hooks = false stays without reading hooks that are not JSON",
            "{",
            table_off,
            format!("name = \"agent\"\n{table_off}"),
        ),
    ];
    for (name, hooks, tables, expected) in rows {
        let fixture = Fixture::new();
        local_plugin(&fixture, hooks);
        fixture.define(tables);

        add(&fixture.context(NetworkMode::Offline), local_request())
            .await
            .expect(name);

        assert_eq!(definition(&fixture), expected, "{name}");
    }
}
