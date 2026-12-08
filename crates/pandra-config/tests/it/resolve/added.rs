//! The sources of the Pandra-level instructions and skills, and the skills to preload: the flag,
//! then the agent's key, then `[defaults]`, then none.

use std::path::Path;
use std::sync::Arc;

use pandra_config::{Located, Location, MemberPreload, Resolved, RunInputs, SetBy, resolve_run};
use pandra_protocol::AddedSource;

use super::{at, config, inputs, resolve};

const FILE: &str = "[defaults]\ninstruction-sources = []\nskill-sources = []\n\n\
                    [agents.\"a\"]\ninstruction-sources = [\"pandra\"]\n";

fn resolved(value: &[AddedSource], origin: SetBy) -> Resolved<Vec<AddedSource>> {
    Resolved {
        value: value.to_vec(),
        origin,
    }
}

#[test]
fn flag_then_agent_then_defaults_then_none() {
    let pandra = [AddedSource::Pandra];
    let config = config(FILE);
    let agent = |line| SetBy::Agent {
        identity: "a".to_owned(),
        at: at(line),
    };

    // The agent's key replaces `[defaults]`, which applies where the agent has none.
    let settings = resolve(&config, &inputs("a"));
    assert_eq!(settings.instruction_sources, resolved(&pandra, agent(6)));
    assert_eq!(
        settings.skill_sources,
        resolved(&[], SetBy::Defaults(at(3)))
    );
    // Another agent takes `[defaults]`.
    assert_eq!(
        resolve(&config, &inputs("b")).instruction_sources,
        resolved(&[], SetBy::Defaults(at(2)))
    );

    // A flag replaces the configured list, an empty one included.
    let flagged = resolve(
        &config,
        &RunInputs {
            instruction_sources: Some(&[]),
            skill_sources: Some(&pandra),
            ..inputs("a")
        },
    );
    assert_eq!(
        flagged.instruction_sources,
        resolved(&[], SetBy::Flag("--instruction-sources"))
    );
    assert_eq!(
        flagged.skill_sources,
        resolved(&pandra, SetBy::Flag("--skill-sources"))
    );

    // Nothing configured: no source.
    let none = resolve_run(None, &inputs("a")).expect("resolves");
    assert_eq!(none.instruction_sources, resolved(&[], SetBy::Default));
    assert_eq!(none.skill_sources, resolved(&[], SetBy::Default));
}

/// Where the guild file of [`member_preload`] writes its list.
fn guild_line() -> Location {
    Location {
        file: Arc::from(Path::new("/repo/pandra-guild.toml")),
        line: 7,
    }
}

/// The member `notes`'s `preload-skills`, naming `names`.
fn member_preload(names: &[&str]) -> MemberPreload {
    MemberPreload {
        member: "notes".parse().expect("a member name"),
        skills: Located {
            value: names
                .iter()
                .map(|name| name.parse().expect("a skill name"))
                .collect(),
            at: guild_line(),
        },
    }
}

/// The agent's list, else the guild member's, else `[defaults]`, else none; each list replaces
/// the ones below it, an empty one included.
#[test]
fn the_agents_preload_skills_replace_the_members_and_the_defaults() {
    let (typo, empty) = (member_preload(&["typo"]), member_preload(&[]));
    let from_member = SetBy::Member {
        key: "members.notes.preload-skills".to_owned(),
        at: guild_line(),
    };
    let agent = |line| SetBy::Agent {
        identity: "a".to_owned(),
        at: at(line),
    };
    let rows = [
        (
            "defaults only",
            "[defaults]\npreload-skills = [\"review\", \"acme:simplify\"]\n",
            None,
            (vec!["review", "acme:simplify"], SetBy::Defaults(at(2))),
        ),
        (
            "agent only",
            "[agents.\"a\"]\npreload-skills = [\"review\"]\n",
            None,
            (vec!["review"], agent(2)),
        ),
        (
            "agent and defaults, the agent's wins",
            "[defaults]\npreload-skills = [\"review\"]\n\n[agents.\"a\"]\n\
             preload-skills = [\"simplify\"]\n",
            None,
            (vec!["simplify"], agent(5)),
        ),
        (
            "the agent's empty list over the defaults",
            "[defaults]\npreload-skills = [\"review\"]\n\n[agents.\"a\"]\npreload-skills = []\n",
            None,
            (vec![], agent(5)),
        ),
        ("none", "[defaults]\n", None, (vec![], SetBy::Default)),
        (
            "member only",
            "[defaults]\n",
            Some(&typo),
            (vec!["typo"], from_member.clone()),
        ),
        (
            "member and defaults, the member's wins",
            "[defaults]\npreload-skills = [\"review\"]\n",
            Some(&typo),
            (vec!["typo"], from_member.clone()),
        ),
        (
            "the member's empty list over the defaults",
            "[defaults]\npreload-skills = [\"review\"]\n",
            Some(&empty),
            (vec![], from_member),
        ),
        (
            "agent and member, the agent's wins",
            "[agents.\"a\"]\npreload-skills = [\"simplify\"]\n",
            Some(&typo),
            (vec!["simplify"], agent(2)),
        ),
        (
            "the agent's empty list over the member's",
            "[agents.\"a\"]\npreload-skills = []\n",
            Some(&typo),
            (vec![], agent(2)),
        ),
    ];
    for (row, file, member_preload, (names, origin)) in rows {
        let settings = resolve(
            &config(file),
            &RunInputs {
                member_preload,
                ..inputs("a")
            },
        );
        let got: Vec<String> = settings
            .preload_skills
            .value
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            (got, settings.preload_skills.origin),
            (names.into_iter().map(str::to_owned).collect(), origin),
            "{row}"
        );
    }
}
