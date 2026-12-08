//! Quest files: their steps, checks, prompts, and `next`, read from a repository anyone may
//! write.

use std::collections::BTreeSet;
use std::path::PathBuf;

use pandra_project::{
    AskCase, Case, DefinitionErrors, Doer, Location, Next, Quest, QuestBudget, QuestEntry, Scalar,
    Template,
};
use pandra_protocol::Rerun;

/// The members of the guild the quests below belong to.
pub(super) const MEMBERS: [&str; 6] = [
    "implementer",
    "code-reviewer",
    "security-reviewer",
    "release-notes",
    "triager",
    "planner",
];

/// The `change` example of the quest specification.
const CHANGE: &str = r#"description = "Implement a change, reviewed for code and security, and write its release note."

[[steps]]
name = "implement"
member = "implementer"
prompt = """
Implement the request below.
Commit once `cargo xtask check` passes, and report what you changed.

${{ steps.previous.output }}
"""

[[steps.checks]]
name = "code"
member = "code-reviewer"
prompt = """
Review the change below against its request. Approve unless a finding must be fixed before merge.

Request:
${{ quest.prompt }}

Change:
${{ steps.previous.output }}
"""

[[steps.checks]]
name = "security"
member = "security-reviewer"
prompt = """
Audit the change below for security. Approve unless a finding must be fixed before merge.

${{ steps.previous.output }}
"""

[[steps]]
name = "release-note"
member = "release-notes"
"#;

/// The `fix` example of the quest specification, with a prompt on `implement` that names
/// `triage`, which no `next` can skip on the way to it.
pub(super) const FIX: &str = r#"[[steps]]
name = "triage"
member = "triager"
output-schema = "schemas/triage.json"
prompt = """
Try to reproduce the issue below. Say whether you could, and whether the fix is small.

${{ quest.prompt }}
"""
next = [
  { when = { output.reproduced = false }, to = "end" },
  { when = { output.size = "small" }, to = "implement" },
]

[[steps]]
name = "plan"
member = "planner"

[[steps]]
name = "implement"
member = "implementer"
prompt = "Fix it: ${{ steps.triage.output.size }}\n\n${{ steps.previous.output }}"
"#;

/// The command examples of the quest specification: a command check of `implement`, a step that
/// skips the release note on its whole output, and a step that opens the pull request.
pub(super) const COMMANDS: &str = r#"[[steps]]
name = "implement"
member = "implementer"

[[steps.checks]]
name = "tests"
run = """
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
"""

[[steps]]
name = "labels"
run = """
gh pr view --json labels --jq 'any(.labels[]; .name == "no-release-note")'
"""
next = [{ when = { output = "true" }, to = "pull-request" }]

[[steps]]
name = "release-note"
member = "release-notes"

[[steps]]
name = "pull-request"
run = """
git push -u origin HEAD
gh pr create --fill
"""
"#;

pub(super) fn at(line: u32, column: u32) -> Location {
    Location { line, column }
}

/// Parses `text` as the quest file of the quest `q` at `quests/q`, in a guild of [`MEMBERS`].
pub(super) fn parse_quest(text: &str) -> Result<Quest, DefinitionErrors> {
    let entry = QuestEntry {
        name: "q".parse().expect("a quest name"),
        path: "quests/q".to_owned(),
        location: at(1, 1),
    };
    let members: BTreeSet<String> = MEMBERS.iter().map(|&name| name.to_owned()).collect();
    Quest::parse(&entry, text, &members, &mut QuestBudget::default())
}

/// Parses the valid quest file `text` as [`parse_quest`] does.
pub(super) fn parse(text: &str) -> Quest {
    parse_quest(text).expect("a valid quest file")
}

pub(super) fn field(path: &[&str]) -> Vec<String> {
    path.iter().map(|&name| name.to_owned()).collect()
}

/// The member of `doer`, which is a member's, and its prompt.
fn member(doer: &Doer) -> (&str, Option<&Template>) {
    match doer {
        Doer::Member { member, prompt } => (member.as_str(), prompt.as_ref()),
        Doer::Command { run } => panic!("a member, not the command {run:?}"),
    }
}

/// The parts of a step that do not depend on how its table is written.
fn shape(quest: &Quest) -> Vec<(String, String, usize, u32, usize)> {
    quest
        .steps
        .iter()
        .map(|step| {
            (
                step.name.to_string(),
                member(&step.doer).0.to_owned(),
                step.checks.len(),
                step.max_retries,
                step.next.len(),
            )
        })
        .collect()
}

/// Clears every location, which differs between the table forms, and the digest, which differs
/// where the forms write a default value in one and leave it out in the other.
fn without_locations(mut quest: Quest) -> Quest {
    quest.digest = pandra_package::Digest::sha256(b"");
    for step in &mut quest.steps {
        step.location = at(0, 0);
        for check in &mut step.checks {
            check.location = at(0, 0);
        }
    }
    quest
}

#[test]
fn the_change_example_is_read() {
    let quest = &parse(CHANGE);
    assert_eq!(
        quest.description.as_deref(),
        Some("Implement a change, reviewed for code and security, and write its release note.")
    );
    assert_eq!(
        shape(quest),
        [
            ("implement".to_owned(), "implementer".to_owned(), 2, 3, 0),
            (
                "release-note".to_owned(),
                "release-notes".to_owned(),
                0,
                3,
                0
            ),
        ]
    );
    let implement = &quest.steps[0];
    let checks: Vec<_> = implement
        .checks
        .iter()
        .map(|check| (check.name.as_str(), member(&check.doer).0, check.location))
        .collect();
    assert_eq!(
        checks,
        [
            ("code", "code-reviewer", at(13, 1)),
            ("security", "security-reviewer", at(26, 1)),
        ]
    );
    let exprs: Vec<_> = member(&implement.checks[0].doer)
        .1
        .expect("a prompt")
        .exprs()
        .map(ToString::to_string)
        .collect();
    assert_eq!(exprs, ["quest.prompt", "steps.previous.output"]);
    assert!(member(&quest.steps[1].doer).1.is_none());
    assert_eq!(
        (implement.location, quest.steps[1].location),
        (at(3, 1), at(35, 1))
    );
    assert_eq!(quest.step("release-note"), Some(1));
    assert_eq!(quest.step("code"), None);
}

#[test]
fn the_fix_example_is_read() {
    let quest = parse(FIX);
    let triage = &quest.steps[0];
    assert_eq!(
        triage.output_schema,
        Some(PathBuf::from("schemas/triage.json"))
    );
    assert_eq!(
        triage.next,
        [
            Case {
                when: vec![(field(&["reproduced"]), Scalar::Boolean(false))],
                to: Next::End,
            },
            Case {
                when: vec![(field(&["size"]), Scalar::String("small".to_owned()))],
                to: Next::Step(2),
            },
        ]
    );
}

#[test]
fn the_command_examples_are_read() {
    let quest = parse(COMMANDS);
    let command = |run: &str| Doer::Command {
        run: run.to_owned(),
    };
    let doers: Vec<(&str, &Doer)> = quest
        .steps
        .iter()
        .flat_map(|step| {
            std::iter::once((step.name.as_str(), &step.doer)).chain(
                step.checks
                    .iter()
                    .map(|check| (check.name.as_str(), &check.doer)),
            )
        })
        .collect();
    assert_eq!(
        doers,
        [
            (
                "implement",
                &Doer::Member {
                    member: "implementer".parse().expect("a name"),
                    prompt: None,
                }
            ),
            (
                "tests",
                &command(
                    "cargo fmt --check\ncargo clippy --all-targets -- -D warnings\ncargo test\n"
                )
            ),
            (
                "labels",
                &command(
                    "gh pr view --json labels --jq 'any(.labels[]; .name == \"no-release-note\")'\n"
                )
            ),
            (
                "release-note",
                &Doer::Member {
                    member: "release-notes".parse().expect("a name"),
                    prompt: None,
                }
            ),
            (
                "pull-request",
                &command("git push -u origin HEAD\ngh pr create --fill\n")
            ),
        ]
    );
}

#[test]
fn both_table_forms_read_the_same_quest() {
    let standard = r#"[[steps]]
name = "write"
member = "implementer"
max-retries = 4294967295
prompt = "${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "code-reviewer"

[[steps]]
name = "note"
member = "release-notes"
"#;
    let inline = r#"steps = [
  { name = "write", member = "implementer", max-retries = 4294967295, prompt = "${{ quest.prompt }}", checks = [{ name = "review", member = "code-reviewer" }] },
  { name = "note", member = "release-notes" },
]
"#;
    let standard = parse(standard);
    assert_eq!(
        shape(&standard),
        [
            ("write".to_owned(), "implementer".to_owned(), 1, u32::MAX, 0),
            ("note".to_owned(), "release-notes".to_owned(), 0, 3, 0),
        ]
    );
    assert_eq!(
        without_locations(parse(inline)),
        without_locations(standard)
    );
}

/// `needs` reads as the positions of the checks it names, in the order written, and `rerun` as
/// its value, `changes-requested` without it, on member and command checks, from tables under a
/// header and inline, with `needs` before `name`.
#[test]
fn checks_read_needs_and_rerun() {
    let standard = r#"[[steps]]
name = "a"
member = "implementer"

[[steps.checks]]
name = "tests"
run = "cargo test"
rerun = "always"

[[steps.checks]]
name = "docs"
member = "code-reviewer"

[[steps.checks]]
name = "simplify"
member = "code-reviewer"
needs = ["tests"]
rerun = "always"

[[steps.checks]]
name = "code"
run = "cargo clippy"
needs = ["simplify"]

[[steps.checks]]
name = "security"
member = "security-reviewer"
needs = ["simplify", "docs"]
rerun = "changes-requested"
"#;
    let inline = r#"steps = [{ name = "a", member = "implementer", checks = [
  { name = "tests", run = "cargo test", rerun = "always" },
  { needs = [], name = "docs", member = "code-reviewer" },
  { needs = ["tests"], name = "simplify", member = "code-reviewer", rerun = "always" },
  { needs = ["simplify"], name = "code", run = "cargo clippy" },
  { needs = ["simplify", "docs"], name = "security", member = "security-reviewer", rerun = "changes-requested" },
] }]
"#;
    let standard = parse(standard);
    let read: Vec<_> = standard.steps[0]
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.needs.clone(), check.rerun))
        .collect();
    assert_eq!(
        read,
        [
            ("tests", vec![], Rerun::Always),
            ("docs", vec![], Rerun::ChangesRequested),
            ("simplify", vec![0], Rerun::Always),
            ("code", vec![2], Rerun::ChangesRequested),
            ("security", vec![2, 1], Rerun::ChangesRequested),
        ]
    );
    assert_eq!(
        without_locations(parse(inline)),
        without_locations(standard)
    );
}

/// A member check's `output-schema` reads the same under a header and inline, and as `None`
/// without the key.
#[test]
fn a_check_reads_its_output_schema() {
    let standard = r#"[[steps]]
name = "a"
member = "implementer"

[[steps.checks]]
name = "review"
member = "code-reviewer"
output-schema = "schemas/review.json"

[[steps.checks]]
name = "docs"
member = "code-reviewer"
"#;
    let inline = r#"steps = [{ name = "a", member = "implementer", checks = [
  { name = "review", member = "code-reviewer", output-schema = "schemas/review.json" },
  { name = "docs", member = "code-reviewer" },
] }]
"#;
    let standard = parse(standard);
    let read: Vec<_> = standard.steps[0]
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.output_schema.clone()))
        .collect();
    assert_eq!(
        read,
        [
            ("review", Some(PathBuf::from("schemas/review.json"))),
            ("docs", None),
        ]
    );
    assert_eq!(
        without_locations(parse(inline)),
        without_locations(standard)
    );
}

#[test]
fn when_reads_dotted_and_nested_fields_of_each_type() {
    let quest = parse(
        r#"[[steps]]
name = "a"
member = "implementer"
output-schema = "a.json"
next = [
  { when = { output.review.verdict = "ok", output.count = 2 }, to = "end" },
  { when = { output = { review = { verdict = "ok" }, ratio = 0.5, done = true } }, to = "fail" },
]
"#,
    );
    assert_eq!(
        quest.steps[0].next,
        [
            Case {
                when: vec![
                    (
                        field(&["review", "verdict"]),
                        Scalar::String("ok".to_owned())
                    ),
                    (field(&["count"]), Scalar::Integer(2)),
                ],
                to: Next::End,
            },
            Case {
                when: vec![
                    (
                        field(&["review", "verdict"]),
                        Scalar::String("ok".to_owned())
                    ),
                    (field(&["ratio"]), Scalar::Float(0.5)),
                    (field(&["done"]), Scalar::Boolean(true)),
                ],
                to: Next::Fail,
            },
        ]
    );
}

#[test]
fn ask_user_reads_its_cases_in_order() {
    let quest = parse(
        r#"[[steps]]
name = "a"
member = "implementer"
output-schema = "a.json"
ask-user = [{ when = { output.status = "questions" } }, { when = { output.status = "blocked" } }]
"#,
    );
    assert_eq!(
        quest.steps[0].ask_user,
        [
            AskCase {
                when: vec![(field(&["status"]), Scalar::String("questions".to_owned()))],
            },
            AskCase {
                when: vec![(field(&["status"]), Scalar::String("blocked".to_owned()))],
            },
        ]
    );
}

/// A step `a` of member `implementer`, then `rest`.
pub(super) fn step_a(rest: &str) -> String {
    format!("[[steps]]\nname = \"a\"\nmember = \"implementer\"\n{rest}")
}

/// The quest the digest rows below change: two steps, the first with a check and a `next`.
const DIGESTED: &str = r#"description = "Digested."

[[steps]]
name = "a"
member = "implementer"
output-schema = "a.json"
max-retries = 10
prompt = "go"
next = [{ when = { output.n = "1" }, to = "b" }]

[[steps.checks]]
name = "review"
member = "code-reviewer"

[[steps]]
name = "b"
run = "echo b"
"#;

fn digest_of(text: &str) -> pandra_package::Digest {
    parse(text).digest
}

#[test]
fn a_quest_s_digest_ignores_layout() {
    let base = digest_of(DIGESTED);
    let rows = [
        (
            "a comment added",
            DIGESTED.replace("prompt = \"go\"", "# Why.\nprompt = \"go\" # Short."),
        ),
        (
            "keys reordered",
            DIGESTED.replace(
                "member = \"implementer\"\noutput-schema = \"a.json\"",
                "output-schema = \"a.json\"\nmember = \"implementer\"",
            ),
        ),
        (
            "the check written inline",
            DIGESTED
                .replace(
                    "\n[[steps.checks]]\nname = \"review\"\nmember = \"code-reviewer\"\n",
                    "",
                )
                .replace(
                    "prompt = \"go\"\n",
                    "prompt = \"go\"\nchecks = [{ name = \"review\", member = \"code-reviewer\" }]\n",
                ),
        ),
        (
            "an integer spelled with an underscore",
            DIGESTED.replace("max-retries = 10", "max-retries = 1_0"),
        ),
        (
            "a literal string",
            DIGESTED.replace("run = \"echo b\"", "run = 'echo b'"),
        ),
    ];
    for (name, text) in rows {
        assert_ne!(text, DIGESTED, "{name}: the row changes the text");
        assert_eq!(digest_of(&text), base, "{name}");
    }
}

#[test]
fn a_quest_s_digest_tells_where_each_value_ends() {
    // Without the length of each part, `n` with `"1os2"` would encode as `n` with `"1"` followed
    // by `o` with `"2"`.
    let joined = DIGESTED.replace("output.n = \"1\"", "output.n = \"1os2\"");
    let split = DIGESTED.replace("output.n = \"1\"", "output.n = \"1\", output.o = \"2\"");

    assert_ne!(digest_of(&joined), digest_of(&split));
}

#[test]
fn a_quest_s_digest_follows_its_values() {
    let base = digest_of(DIGESTED);
    let rows = [
        ("a script changed", DIGESTED.replace("echo b", "echo c")),
        (
            "a step added",
            format!("{DIGESTED}\n[[steps]]\nname = \"c\"\nrun = \"echo c\"\n"),
        ),
        (
            "max-retries changed",
            DIGESTED.replace("max-retries = 10", "max-retries = 11"),
        ),
        (
            "a when value of another type",
            DIGESTED.replace("output.n = \"1\"", "output.n = 1"),
        ),
    ];
    for (name, text) in rows {
        assert_ne!(digest_of(&text), base, "{name}");
    }
}
