//! A guild profile's harness, model, and effort, between the flags and the target.

use std::path::Path;
use std::sync::Arc;

use pandra_config::{Located, Location, MemberProfile, Recorded, RunInputs, SetBy};
use pandra_protocol::{Effort, HarnessKind, InstructionsMode};

use super::{config, inputs, resolve, target_by};

const CONFIG: &str = r#"[targets.claude]
harness = "claude-code"
model = "sonnet"
effort = "low"

[targets.codex]
harness = "codex"

[targets.key]
harness = "claude-code"
env.ANTHROPIC_API_KEY = { secret = "k" }

[agents."a"]
target = "claude"

[agents."k"]
target = "key"

[secrets.k]
env = "K"
"#;

const GUILD: &str = "/w/pandra-guild.toml";

/// Where the profile writes each of its keys in the guild file.
const HARNESS_LINE: u32 = 12;
const MODEL_LINE: u32 = 13;
const EFFORT_LINE: u32 = 14;

fn located<T>(value: T, line: u32) -> Located<T> {
    Located {
        value,
        at: Location {
            file: Arc::from(Path::new(GUILD)),
            line,
        },
    }
}

fn profile(
    harness: Option<HarnessKind>,
    model: Option<&str>,
    effort: Option<Effort>,
) -> MemberProfile {
    MemberProfile {
        name: "p".to_owned(),
        member: "m".to_owned(),
        harness: harness.map(|value| located(value, HARNESS_LINE)),
        model: model.map(|value| located(value.to_owned(), MODEL_LINE)),
        effort: effort.map(|value| located(value, EFFORT_LINE)),
    }
}

fn by_profile(key: &str, line: u32) -> SetBy {
    SetBy::Profile {
        key: format!("profiles.p.members.m.{key}"),
        at: Location {
            file: Arc::from(Path::new(GUILD)),
            line,
        },
    }
}

/// What a row checks of the resolved settings.
#[derive(Debug, PartialEq)]
struct Outcome {
    target: Option<String>,
    dropped: Option<(String, SetBy)>,
    harness: Option<(HarnessKind, SetBy)>,
    model: Option<(String, SetBy)>,
    effort: Option<(Effort, SetBy)>,
    credential: bool,
}

fn outcome(request: &RunInputs<'_>) -> Outcome {
    let settings = resolve(&config(CONFIG), request);
    let harness = settings.harness().zip(settings.harness_origin().cloned());
    Outcome {
        target: settings.target.map(|target| target.value),
        dropped: settings
            .dropped_target
            .map(|dropped| (dropped.name, dropped.by)),
        harness,
        model: settings.model.map(|model| (model.value, model.origin)),
        effort: settings.effort.map(|effort| (effort.value, effort.origin)),
        credential: settings.credential.is_some(),
    }
}

fn resume_on(harness: HarnessKind) -> Recorded<'static> {
    Recorded {
        target: None,
        harness,
        instructions_mode: InstructionsMode::Append,
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn profile_layer_rows() {
    use Effort::{High, Low, Medium};
    use HarnessKind::{ClaudeCode, Codex};

    let to_codex = profile(Some(Codex), None, None);
    let to_claude = profile(Some(ClaudeCode), None, None);
    let full_claude = profile(Some(ClaudeCode), Some("opus"), Some(High));
    let effort_only = profile(None, None, Some(High));
    let model_claude = profile(Some(ClaudeCode), Some("opus"), None);
    let other_claude = profile(Some(ClaudeCode), Some("m"), Some(High));
    let full_codex = profile(Some(Codex), Some("m"), Some(High));
    let claude = |line| target_by("claude", line);
    let rows: [(&str, RunInputs<'_>, Outcome); 10] = [
        (
            "a differing harness drops the target",
            RunInputs {
                profile: Some(&to_codex),
                ..inputs("a")
            },
            Outcome {
                target: None,
                dropped: Some(("claude".to_owned(), by_profile("harness", HARNESS_LINE))),
                harness: Some((Codex, by_profile("harness", HARNESS_LINE))),
                model: None,
                effort: None,
                credential: false,
            },
        ),
        (
            "a matching harness keeps the target under the profile's model and effort",
            RunInputs {
                profile: Some(&full_claude),
                ..inputs("a")
            },
            Outcome {
                target: Some("claude".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, by_profile("harness", HARNESS_LINE))),
                model: Some(("opus".to_owned(), by_profile("model", MODEL_LINE))),
                effort: Some((High, by_profile("effort", EFFORT_LINE))),
                credential: false,
            },
        ),
        (
            "an effort alone keeps the target's model and harness",
            RunInputs {
                profile: Some(&effort_only),
                ..inputs("a")
            },
            Outcome {
                target: Some("claude".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, claude(2))),
                model: Some(("sonnet".to_owned(), claude(3))),
                effort: Some((High, by_profile("effort", EFFORT_LINE))),
                credential: false,
            },
        ),
        (
            "--model over the profile's model",
            RunInputs {
                profile: Some(&model_claude),
                model: Some("x"),
                ..inputs("a")
            },
            Outcome {
                target: Some("claude".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, by_profile("harness", HARNESS_LINE))),
                model: Some(("x".to_owned(), SetBy::Flag("--model"))),
                effort: Some((Low, claude(4))),
                credential: false,
            },
        ),
        (
            "--harness on the target's harness over the profile's harness",
            RunInputs {
                profile: Some(&to_codex),
                harness: Some(ClaudeCode),
                ..inputs("a")
            },
            Outcome {
                target: Some("claude".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, claude(2))),
                model: Some(("sonnet".to_owned(), claude(3))),
                effort: Some((Low, claude(4))),
                credential: false,
            },
        ),
        (
            "--effort over the profile's effort",
            RunInputs {
                profile: Some(&effort_only),
                effort: Some(Medium),
                ..inputs("a")
            },
            Outcome {
                target: Some("claude".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, claude(2))),
                model: Some(("sonnet".to_owned(), claude(3))),
                effort: Some((Medium, SetBy::Flag("--effort"))),
                credential: false,
            },
        ),
        (
            "a matching harness keeps the target's credential",
            RunInputs {
                profile: Some(&to_claude),
                ..inputs("k")
            },
            Outcome {
                target: Some("key".to_owned()),
                dropped: None,
                harness: Some((ClaudeCode, by_profile("harness", HARNESS_LINE))),
                model: None,
                effort: None,
                credential: true,
            },
        ),
        (
            "a differing harness drops the target's credential",
            RunInputs {
                profile: Some(&to_codex),
                ..inputs("k")
            },
            Outcome {
                target: None,
                dropped: Some(("key".to_owned(), by_profile("harness", HARNESS_LINE))),
                harness: Some((Codex, by_profile("harness", HARNESS_LINE))),
                model: None,
                effort: None,
                credential: false,
            },
        ),
        (
            "a resume on another harness takes the effort alone",
            RunInputs {
                profile: Some(&other_claude),
                resume: Some(resume_on(Codex)),
                ..inputs("a")
            },
            Outcome {
                target: None,
                dropped: None,
                harness: Some((Codex, SetBy::Session)),
                model: None,
                effort: Some((High, by_profile("effort", EFFORT_LINE))),
                credential: false,
            },
        ),
        (
            "a resume on the profile's harness takes its model",
            RunInputs {
                profile: Some(&full_codex),
                resume: Some(resume_on(Codex)),
                ..inputs("a")
            },
            Outcome {
                target: None,
                dropped: None,
                harness: Some((Codex, SetBy::Session)),
                model: Some(("m".to_owned(), by_profile("model", MODEL_LINE))),
                effort: Some((High, by_profile("effort", EFFORT_LINE))),
                credential: false,
            },
        ),
    ];
    for (label, request, expected) in rows {
        assert_eq!(outcome(&request), expected, "{label}");
    }
}
