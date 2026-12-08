//! The skill guide in runs: where it goes among the instructions, and when it alone meets
//! `instructions-mode = "replace"`.

use pandra_protocol::{IssueCode, Outcome};
use pandra_test_support::Scenario;

use super::{
    assert_completes, claude_dir, claude_home, define, in_workspace, pandra_dir, passed, repository,
};
use crate::common::runs::{RunFixture, request};
use crate::common::write;

/// The guide's first words and its last, as the spec gives the text.
const GUIDE_START: &str = "## Skills\n\nYour skill list names skills";
const GUIDE_END: &str = "say why in one short line as you work.";

/// The guide comes before every other source, whatever order the configuration writes them in.
#[tokio::test]
async fn the_guide_comes_first() {
    let f = RunFixture::new().await;
    f.configure(
        "[defaults]\ninstruction-sources = [\"repo\", \"home\", \"skill-guide\", \"pandra\"]\n",
    );
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home.\n")]);
    write(&pandra_dir(&f), &[("AGENTS.md", b"Pandra.\n")]);
    let repo = repository(&f);
    write(&repo, &[("CLAUDE.md", b"Repo.\n")]);
    write(&f.project(), &[("instructions.md", b"Package.\n")]);

    assert_completes(&f, &f.context(&claude_home(&f)), in_workspace(&repo)).await;

    let text = passed(&f, "--append-system-prompt-file");
    assert!(text.starts_with(GUIDE_START), "{text}");
    assert!(
        text.ends_with(&format!(
            "{GUIDE_END}\n\nHome.\n\nPandra.\n\nRepo.\n\nPackage.\n"
        )),
        "{text}"
    );
}

/// An agent with no instructions of its own runs in `replace` mode with the guide alone on
/// Claude Code, and not on Codex, which gets no guide.
#[tokio::test]
async fn the_guide_alone_meets_replace() {
    let rows = [
        (
            "claude",
            Scenario::answer("Done."),
            Outcome::Completed,
            vec![],
        ),
        (
            "codex",
            Scenario::codex_headless("ok"),
            Outcome::Failed,
            vec![IssueCode::InstructionsMissing],
        ),
    ];
    for (program, scenario, want, issues) in rows {
        let f = RunFixture::builder()
            .program(program)
            .scenario(&scenario)
            .build()
            .await;
        define(&f, "name = \"reviewer\"\n");
        f.configure(&format!(
            "[defaults]\ninstruction-sources = [\"skill-guide\"]\n\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
            f.identity()
        ));

        let outcome = f.run_in(&f.context(&[]), request()).await;

        assert_eq!(outcome.result.outcome, want, "{program}: {}", f.events());
        let found: Vec<IssueCode> = f
            .errors()
            .iter()
            .flat_map(|error| error.issues.iter().map(|issue| issue.code))
            .collect();
        assert_eq!(found, issues, "{program}");
    }
}
