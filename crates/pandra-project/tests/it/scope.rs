//! What a quest's prompts may name: only the steps in their scope, and a field of
//! `steps.previous.output` only where every step that can run just before has `output-schema`.

use std::fmt::Write as _;

use pandra_protocol::IssueCode;

use super::quest::{FIX, parse_quest, step_a};

/// Steps `a` to `d`, where `a` jumps to `c` and `b` jumps to `d`, so the jumps overlap; `a` and
/// `b` have `output-schema`, `c` does not, and `d` has `prompt`.
fn overlapping(prompt: &str) -> String {
    format!(
        r#"[[steps]]
name = "a"
member = "implementer"
output-schema = "a.json"
next = [{{ when = {{ output.ok = true }}, to = "c" }}]

[[steps]]
name = "b"
member = "implementer"
output-schema = "b.json"
next = [{{ when = {{ output.ok = true }}, to = "d" }}]

[[steps]]
name = "c"
member = "implementer"

[[steps]]
name = "d"
member = "implementer"
prompt = "{prompt}"
"#
    )
}

/// Steps `a` to `d`, where `a`, with `output-schema`, jumps to `to`, and step `on` has `prompt`.
fn jump(to: &str, on: &str, prompt: &str) -> String {
    let mut text = format!(
        "[[steps]]\nname = \"a\"\nmember = \"implementer\"\noutput-schema = \"a.json\"\n\
         next = [{{ when = {{ output.ok = true }}, to = \"{to}\" }}]\n"
    );
    for name in ["b", "c", "d"] {
        write!(
            text,
            "\n[[steps]]\nname = \"{name}\"\nmember = \"implementer\"\n"
        )
        .expect("write to a string");
        if name == on {
            writeln!(text, "prompt = \"{prompt}\"").expect("write to a string");
        }
    }
    text
}

/// Steps `a` to `c`, where `a`, a command without `output-schema`, jumps to `c`, `b` has
/// `output-schema`, and `c` has `prompt`.
fn command_jump(prompt: &str) -> String {
    format!(
        r#"[[steps]]
name = "a"
run = "make"
next = [{{ when = {{ output = "skip" }}, to = "c" }}]

[[steps]]
name = "b"
member = "implementer"
output-schema = "b.json"

[[steps]]
name = "c"
member = "implementer"
prompt = "{prompt}"
"#
    )
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn prompts_name_only_the_steps_in_their_scope() {
    let valid = [
        (
            "a step naming an earlier step that no `next` skips, and its field",
            overlapping("${{ steps.a.output.f }}"),
        ),
        (
            "a step naming the previous output of any step that can run before it",
            overlapping("${{ steps.previous.output }}"),
        ),
        (
            "a step naming the step a jump lands on",
            jump("c", "d", "${{ steps.c.output }}"),
        ),
        (
            "a step naming a step that a jump past it does not skip",
            jump("d", "c", "${{ steps.b.output }}"),
        ),
        (
            "a step naming the previous output of a command step that jumps to it",
            command_jump("${{ steps.previous.output }}"),
        ),
        (
            "a check naming its own step and its field",
            "[[steps]]\nname = \"a\"\nmember = \"implementer\"\noutput-schema = \"a.json\"\n\
             [[steps.checks]]\nname = \"c\"\nmember = \"code-reviewer\"\n\
             prompt = \"${{ steps.a.output.f }} ${{ steps.previous.output.f }}\"\n"
                .to_owned(),
        ),
    ];
    for (label, text) in valid {
        if let Err(errors) = parse_quest(&text) {
            panic!("{label}: {errors:?}");
        }
    }
    let invalid = [
        (
            "the fix example's implement naming plan",
            FIX.replace("steps.triage.output.size", "steps.plan.output"),
            "steps[2].prompt",
            22,
        ),
        (
            "a step naming a step a jump over it skips",
            overlapping("${{ steps.b.output }}"),
            "steps[3].prompt",
            20,
        ),
        (
            "a step naming a step a jump to it skips",
            overlapping("${{ steps.c.output }}"),
            "steps[3].prompt",
            20,
        ),
        (
            "a step naming itself",
            overlapping("${{ steps.d.output }}"),
            "steps[3].prompt",
            20,
        ),
        (
            "a step naming a later step",
            step_a(
                "prompt = \"${{ steps.b.output }}\"\n[[steps]]\nname = \"b\"\nmember = \"planner\"\n",
            ),
            "steps[0].prompt",
            4,
        ),
        (
            "a step naming a check",
            step_a(
                "[[steps.checks]]\nname = \"c\"\nmember = \"code-reviewer\"\n\n[[steps]]\nname = \"b\"\nmember = \"planner\"\nprompt = \"${{ steps.c.output }}\"\n",
            ),
            "steps[1].prompt",
            11,
        ),
        (
            "a field of a step without output-schema",
            step_a(
                "\n[[steps]]\nname = \"b\"\nmember = \"planner\"\nprompt = \"${{ steps.a.output.f }}\"\n",
            ),
            "steps[1].prompt",
            8,
        ),
        (
            "a field of the previous output where a step that can run before has no output-schema",
            overlapping("${{ steps.previous.output.f }}"),
            "steps[3].prompt",
            20,
        ),
        (
            "a field of the previous output where a command step without output-schema jumps here",
            command_jump("${{ steps.previous.output.f }}"),
            "steps[2].prompt",
            14,
        ),
        (
            "a field of the first step's previous output",
            step_a("prompt = \"${{ steps.previous.output.f }}\"\n"),
            "steps[0].prompt",
            4,
        ),
        (
            "a check naming a field of a step without output-schema",
            step_a(
                "[[steps.checks]]\nname = \"c\"\nmember = \"code-reviewer\"\nprompt = \"${{ steps.previous.output.f }}\"\n",
            ),
            "steps[0].checks[0].prompt",
            7,
        ),
    ];
    for (label, text, key, line) in invalid {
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
            (key, line, IssueCode::ValueInvalid),
            "{label}: {problem}"
        );
    }
}
