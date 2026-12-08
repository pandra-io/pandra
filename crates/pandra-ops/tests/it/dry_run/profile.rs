//! What a guild profile sets in a plan, with the profile's keys as origins.

use std::path::Path;
use std::sync::Arc;

use pandra_config::{Located, Location, MemberProfile};
use pandra_ops::dry_run;
use pandra_protocol::testing::run_guild_label;
use pandra_protocol::{Effort, HarnessKind, ValueOrigin, ValueOriginKind};

use super::{Fixture, request};

const GUILD: &str = "/w/pandra-guild.toml";

/// The agent runs on Claude Code through the default target `claude`.
const CONFIG: &str =
    "[defaults]\ntarget = \"claude\"\n\n[targets.claude]\nharness = \"claude-code\"\n";

fn located<T>(value: T, line: u32) -> Located<T> {
    Located {
        value,
        at: Location {
            file: Arc::from(Path::new(GUILD)),
            line,
        },
    }
}

fn origin(key: &str, line: u32) -> ValueOrigin {
    ValueOrigin {
        kind: ValueOriginKind::Profile,
        key: Some(format!(
            "profiles.cross-review.members.second-reviewer.{key}"
        )),
        file: Some(GUILD.to_owned()),
        line: Some(line),
    }
}

/// A `guild run second-reviewer` under `cross-review`, which moves the member to Codex.
fn profiled() -> pandra_ops::RunRequest {
    let mut request = request();
    let mut label = run_guild_label(GUILD, "second-reviewer");
    label.guild.profile = Some("cross-review".parse().expect("a profile name"));
    request.options.guild = Some(label);
    request.options.profile = Some(MemberProfile {
        name: "cross-review".to_owned(),
        member: "second-reviewer".to_owned(),
        harness: Some(located(HarnessKind::Codex, 12)),
        model: None,
        effort: Some(located(Effort::High, 13)),
    });
    request
}

#[tokio::test]
async fn a_profile_shows_as_the_origin_of_what_it_sets() {
    let f = Fixture::new(CONFIG).await;

    let document = dry_run(&f.cx, profiled()).await.expect("a plan");

    let plan = &document.plan;
    assert_eq!(
        (plan.harness.kind, &plan.harness.origin),
        (HarnessKind::Codex, &origin("harness", 12))
    );
    assert_eq!(
        plan.effort
            .as_ref()
            .map(|effort| (effort.value, &effort.origin)),
        Some((Effort::High, &origin("effort", 13)))
    );
    assert_eq!(
        plan.dropped_target
            .as_ref()
            .map(|dropped| (dropped.name.as_str(), &dropped.by)),
        Some(("claude", &origin("harness", 12)))
    );
}

/// A step that repeats the run names the member and its profile, which the variable may have
/// chosen.
#[tokio::test]
async fn a_profiled_member_s_step_repeats_the_profile() {
    let f = Fixture::new(CONFIG).await;
    let mut request = profiled();
    // Its fix is the same command without the argument the harness takes from Pandra.
    request.options.harness_args = vec!["--effort".into()];
    request.options.profile = request.options.profile.map(|profile| MemberProfile {
        harness: None,
        ..profile
    });

    let document = dry_run(&f.cx, request).await.expect("a plan");

    let commands: Vec<&str> = document
        .problems
        .iter()
        .flat_map(|problem| &problem.remediation)
        .filter_map(|step| step.command.as_deref())
        .collect();
    let config = f.temp.path().join("config.toml");
    let member = format!(
        "pandra --config-file {} guild run second-reviewer --profile cross-review ",
        config.display()
    );
    assert!(
        commands.iter().any(|command| command.starts_with(&member)),
        "{commands:#?}"
    );
}
