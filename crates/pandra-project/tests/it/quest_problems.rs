//! The problems of a quest file, each reported at its key from the file's top level.

use pandra_protocol::IssueCode;

use super::quest::{parse_quest, step_a};

/// A step `a` that runs `make`, then `rest`.
fn command_a(rest: &str) -> String {
    format!("[[steps]]\nname = \"a\"\nrun = \"make\"\n{rest}")
}

/// A check `name` of member `implementer` of the last step, then `rest`: three lines and those
/// of `rest`.
fn check_of(name: &str, rest: &str) -> String {
    format!("[[steps.checks]]\nname = \"{name}\"\nmember = \"implementer\"\n{rest}")
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn quest_problems() {
    let rows: Vec<(&str, String, &str, u32, IssueCode)> = vec![
        (
            "an unknown key in a quest",
            format!("summary = \"x\"\n\n{}", step_a("")),
            "summary",
            1,
            IssueCode::KeyUnknown,
        ),
        (
            "an unknown key in a step",
            step_a("harness = \"codex\"\n"),
            "steps[0].harness",
            4,
            IssueCode::KeyUnknown,
        ),
        (
            "an unknown key in a check",
            step_a("[[steps.checks]]\nname = \"c\"\nmember = \"implementer\"\nnext = []\n"),
            "steps[0].checks[0].next",
            7,
            IssueCode::KeyUnknown,
        ),
        (
            "a switch, which is not a key of a step",
            step_a("switch = [{ when = { output.x = 1 }, next = \"end\" }]\n"),
            "steps[0].switch",
            4,
            IssueCode::KeyUnknown,
        ),
        (
            "an unknown key in a case",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.ok = true }, to = \"end\", else = \"fail\" }]\n",
            ),
            "steps[0].next[0].else",
            5,
            IssueCode::KeyUnknown,
        ),
        (
            "a step without a name",
            "\n[[steps]]\nmember = \"implementer\"\n".to_owned(),
            "steps[0].name",
            2,
            IssueCode::KeyMissing,
        ),
        (
            "a step without a member or run",
            "[[steps]]\nname = \"a\"\n".to_owned(),
            "steps[0].member",
            1,
            IssueCode::KeyMissing,
        ),
        (
            "a step with member and run",
            step_a("run = \"make\"\n"),
            "steps[0].member",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a check with member and run",
            step_a("[[steps.checks]]\nname = \"c\"\nmember = \"implementer\"\nrun = \"make\"\n"),
            "steps[0].checks[0].member",
            6,
            IssueCode::ValueInvalid,
        ),
        (
            "a command step with a prompt",
            command_a("prompt = \"x\"\n"),
            "steps[0].prompt",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a command step with checks",
            command_a("checks = [{ name = \"c\", member = \"implementer\" }]\n"),
            "steps[0].checks",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a command step with max-retries, reported once",
            command_a("max-retries = 2\n"),
            "steps[0].max-retries",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a command check with a prompt",
            step_a("[[steps.checks]]\nname = \"c\"\nrun = \"make\"\nprompt = \"x\"\n"),
            "steps[0].checks[0].prompt",
            7,
            IssueCode::ValueInvalid,
        ),
        (
            "a command check with output-schema after run",
            step_a("[[steps.checks]]\nname = \"c\"\nrun = \"make\"\noutput-schema = \"c.json\"\n"),
            "steps[0].checks[0].output-schema",
            7,
            IssueCode::ValueInvalid,
        ),
        (
            "a command check with output-schema before run",
            step_a("[[steps.checks]]\nname = \"c\"\noutput-schema = \"c.json\"\nrun = \"make\"\n"),
            "steps[0].checks[0].output-schema",
            6,
            IssueCode::ValueInvalid,
        ),
        (
            "a check's output-schema with an absolute path",
            step_a(&check_of("c", "output-schema = \"/abs.json\"\n")),
            "steps[0].checks[0].output-schema",
            7,
            IssueCode::ValueInvalid,
        ),
        (
            "a run of only whitespace",
            "[[steps]]\nname = \"a\"\nrun = \" \\n\\t\"\n".to_owned(),
            "steps[0].run",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a run that holds an expression",
            "[[steps]]\nname = \"a\"\nrun = \"echo ${{ quest.prompt }}\"\n".to_owned(),
            "steps[0].run",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a when key other than output",
            step_a("output-schema = \"a.json\"\nnext = [{ when = { ok = true }, to = \"end\" }]\n"),
            "steps[0].next[0].when.ok",
            5,
            IssueCode::KeyUnknown,
        ),
        (
            "an output that is not a table on a step with output-schema",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output = \"true\" }, to = \"end\" }]\n",
            ),
            "steps[0].next[0].when.output",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an output that is not a string on a command step without output-schema",
            command_a("next = [{ when = { output.ok = true }, to = \"end\" }]\n"),
            "steps[0].next[0].when.output",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a when whose field paths fit only without the output. prefix",
            step_a(&format!(
                "output-schema = \"a.json\"\nnext = [{{ when = {{ output = {{ {} }} }}, to = \"end\" }}]\n",
                (0..9_000)
                    .map(|n| format!("k{n:04} = 1"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            "steps[0].next[0].when",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a check without a member",
            step_a("[[steps.checks]]\nname = \"c\"\n"),
            "steps[0].checks[0].member",
            4,
            IssueCode::KeyMissing,
        ),
        (
            "a member not in [members]",
            "[[steps]]\nname = \"a\"\nmember = \"nobody\"\n".to_owned(),
            "steps[0].member",
            3,
            IssueCode::ValueInvalid,
        ),
        (
            "a name taken by a step and a check",
            step_a("[[steps.checks]]\nname = \"a\"\nmember = \"implementer\"\n"),
            "steps[0].checks[0].name",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a name taken by two steps",
            step_a("[[steps]]\nname = \"a\"\nmember = \"planner\"\n"),
            "steps[1].name",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "the reserved name previous",
            "[[steps]]\nname = \"previous\"\nmember = \"implementer\"\n".to_owned(),
            "steps[0].name",
            2,
            IssueCode::ValueInvalid,
        ),
        (
            "the reserved name end",
            "[[steps]]\nname = \"end\"\nmember = \"implementer\"\n".to_owned(),
            "steps[0].name",
            2,
            IssueCode::ValueInvalid,
        ),
        (
            "the reserved name fail",
            step_a("[[steps.checks]]\nname = \"fail\"\nmember = \"implementer\"\n"),
            "steps[0].checks[0].name",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "no steps",
            "steps = []\n".to_owned(),
            "steps",
            1,
            IssueCode::ValueInvalid,
        ),
        (
            "no steps key",
            "description = \"x\"\n".to_owned(),
            "steps",
            1,
            IssueCode::KeyMissing,
        ),
        (
            "max-retries without checks",
            step_a("max-retries = 2\n"),
            "steps[0].max-retries",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a negative max-retries",
            step_a("max-retries = -1\n[[steps.checks]]\nname = \"c\"\nmember = \"implementer\"\n"),
            "steps[0].max-retries",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a max-retries that is not an integer",
            step_a(
                "max-retries = \"3\"\n[[steps.checks]]\nname = \"c\"\nmember = \"implementer\"\n",
            ),
            "steps[0].max-retries",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a max-retries one past the largest",
            step_a(
                "max-retries = 4294967296\n[[steps.checks]]\nname = \"c\"\nmember = \"implementer\"\n",
            ),
            "steps[0].max-retries",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "max-retries with checks that are not tables, reported once",
            step_a("max-retries = 2\nchecks = 3\n"),
            "steps[0].checks",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a next on a member's step without output-schema",
            step_a("next = [{ when = { output.ok = true }, to = \"end\" }]\n"),
            "steps[0].next",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "an ask-user on a command step with output-schema",
            command_a(
                "output-schema = \"a.json\"\nask-user = [{ when = { output.status = \"questions\" } }]\n",
            ),
            "steps[0].ask-user",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an ask-user on a member's step without output-schema",
            step_a("ask-user = [{ when = { output.status = \"questions\" } }]\n"),
            "steps[0].ask-user",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "an empty ask-user",
            step_a("output-schema = \"a.json\"\nask-user = []\n"),
            "steps[0].ask-user",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an ask-user case with to",
            step_a(
                "output-schema = \"a.json\"\nask-user = [{ when = { output.status = \"questions\" }, to = \"end\" }]\n",
            ),
            "steps[0].ask-user[0].to",
            5,
            IssueCode::KeyUnknown,
        ),
        (
            "an ask-user case without when",
            step_a("output-schema = \"a.json\"\nask-user = [{}]\n"),
            "steps[0].ask-user[0].when",
            5,
            IssueCode::KeyMissing,
        ),
        (
            "an ask-user output that is not a table",
            step_a("output-schema = \"a.json\"\nask-user = [{ when = { output = \"x\" } }]\n"),
            "steps[0].ask-user[0].when.output",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an empty next",
            step_a("output-schema = \"a.json\"\nnext = []\n"),
            "steps[0].next",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an empty when",
            step_a("output-schema = \"a.json\"\nnext = [{ when = {}, to = \"end\" }]\n"),
            "steps[0].next[0].when",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an empty nested table in when",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.review = {} }, to = \"end\" }]\n",
            ),
            "steps[0].next[0].when.output.review",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a when whose field paths add up to more than 64 KiB",
            step_a(&format!(
                "output-schema = \"a.json\"\nnext = [{{ when = {{ output.{} = {{ a = 1, b = 1 }} }}, to = \"end\" }}]\n",
                "k".repeat(40_000)
            )),
            "steps[0].next[0].when",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "two whens whose field paths fit alone but not together",
            step_a(&format!(
                "output-schema = \"a.json\"\nnext = [{{ when = {{ output.{k}.a = 1 }}, to = \"end\" }}, {{ when = {{ output.{k}.a = 2 }}, to = \"fail\" }}]\n",
                k = "k".repeat(30_000)
            )),
            "steps[0].next[1].when",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an array in when",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.tags = [\"a\"] }, to = \"end\" }]\n",
            ),
            "steps[0].next[0].when.output.tags",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a date in when",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.on = 2026-11-16 }, to = \"end\" }]\n",
            ),
            "steps[0].next[0].when.output.on",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a to that names the step itself",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.ok = true }, to = \"a\" }]\n",
            ),
            "steps[0].next[0].to",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "a to that names an earlier step",
            step_a(
                "\n[[steps]]\nname = \"b\"\nmember = \"planner\"\noutput-schema = \"b.json\"\nnext = [{ when = { output.ok = true }, to = \"a\" }]\n",
            ),
            "steps[1].next[0].to",
            9,
            IssueCode::ValueInvalid,
        ),
        (
            "a to that names no step",
            step_a(
                "output-schema = \"a.json\"\nnext = [{ when = { output.ok = true }, to = \"done\" }]\n",
            ),
            "steps[0].next[0].to",
            5,
            IssueCode::ValueInvalid,
        ),
        (
            "an absolute output-schema",
            step_a("output-schema = \"/etc/schema.json\"\n"),
            "steps[0].output-schema",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "an invalid output-schema with a next, reported once",
            step_a(
                "output-schema = \"/etc/schema.json\"\nnext = [{ when = { output.ok = true }, to = \"end\" }]\n",
            ),
            "steps[0].output-schema",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "an output-schema with a .. segment",
            step_a("output-schema = \"schemas/../../schema.json\"\n"),
            "steps[0].output-schema",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "a prompt that is not a template",
            step_a("prompt = \"${{ env.HOME }}\"\n"),
            "steps[0].prompt",
            4,
            IssueCode::ValueInvalid,
        ),
        (
            "needs naming a later check",
            step_a(&format!(
                "{}{}{}",
                check_of("c", ""),
                check_of("d", "needs = [\"e\"]\n"),
                check_of("e", "")
            )),
            "steps[0].checks[1].needs",
            10,
            IssueCode::ValueInvalid,
        ),
        (
            "needs naming a check of another step",
            format!(
                "{}[[steps]]\nname = \"b\"\nmember = \"implementer\"\n{}{}",
                step_a(&check_of("c", "")),
                check_of("d", ""),
                check_of("e", "needs = [\"c\"]\n")
            ),
            "steps[1].checks[1].needs",
            16,
            IssueCode::ValueInvalid,
        ),
        (
            "needs naming the check itself",
            step_a(&format!(
                "{}{}",
                check_of("c", ""),
                check_of("d", "needs = [\"d\"]\n")
            )),
            "steps[0].checks[1].needs",
            10,
            IssueCode::ValueInvalid,
        ),
        (
            "needs naming a check twice",
            step_a(&format!(
                "{}{}",
                check_of("c", ""),
                check_of("d", "needs = [\"c\", \"c\"]\n")
            )),
            "steps[0].checks[1].needs[1]",
            10,
            IssueCode::ValueInvalid,
        ),
        (
            "needs that is not an array",
            step_a(&format!(
                "{}{}",
                check_of("tests", ""),
                check_of("c", "needs = \"tests\"\n")
            )),
            "steps[0].checks[1].needs",
            10,
            IssueCode::ValueInvalid,
        ),
        (
            "a rerun of another value",
            step_a(&check_of("c", "rerun = \"never\"\n")),
            "steps[0].checks[0].rerun",
            7,
            IssueCode::ValueInvalid,
        ),
    ];
    for (label, text, key, line, code) in rows {
        let errors = parse_quest(&text).expect_err(label);
        let [problem] = errors.problems() else {
            panic!("{label}: one problem: {errors:?}");
        };
        assert_eq!(
            (
                problem.key.as_str(),
                problem.location.line,
                problem.kind.code()
            ),
            (key, line, code),
            "{label}: {problem}"
        );
    }
}

/// The problems of a quest file stop at the walker's budget: a prompt naming a missing step
/// 100,000 times keeps far fewer problems, the last saying the budget is spent.
#[test]
fn many_problems_stop_at_the_budget() {
    let prompt = "${{ steps.nope.output }}".repeat(100_000);
    let text = step_a(&format!("prompt = \"{prompt}\"\n"));
    let errors = parse_quest(&text).expect_err("invalid prompts");
    let problems = errors.problems();
    assert!(problems.len() < 100_000, "{} problems", problems.len());
    let last = problems.last().expect("problems");
    assert_eq!(last.key, "steps[0].prompt");
    assert!(last.to_string().contains("past 16777216 bytes"), "{last}");
}

/// A case that names its destination with `next`, as a `switch` case did: `next` is not a key of
/// a case, and its `to` is missing.
#[test]
fn a_case_with_next_names_no_destination() {
    let text = step_a(
        "output-schema = \"a.json\"\nnext = [{ when = { output.x = 1 }, next = \"end\" }]\n",
    );
    let errors = parse_quest(&text).expect_err("a case with next");
    let found: Vec<(&str, u32, IssueCode)> = errors
        .problems()
        .iter()
        .map(|problem| {
            (
                problem.key.as_str(),
                problem.location.line,
                problem.kind.code(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("steps[0].next[0].to", 5, IssueCode::KeyMissing),
            ("steps[0].next[0].next", 5, IssueCode::KeyUnknown),
        ]
    );
}
