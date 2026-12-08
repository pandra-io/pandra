//! `instruction-sources`, `skill-sources`, and `preload-skills`, in `[defaults]` and in an agent's
//! table.

use pandra_config::{Configuration, Located, Rule};
use pandra_package::SkillRef;
use pandra_protocol::AddedSource;

use super::{configuration, issues};

/// The four lists of a file, as (value, line).
fn lists(config: &Configuration) -> [Option<(Vec<AddedSource>, u32)>; 4] {
    let agent = &config.agent("a").expect("agent a").value;
    let pair = |list: Option<&Located<Vec<AddedSource>>>| {
        list.map(|list| (list.value.clone(), list.at.line))
    };
    [
        pair(config.defaults.instruction_sources.as_ref()),
        pair(config.defaults.skill_sources.as_ref()),
        pair(agent.instruction_sources.as_ref()),
        pair(agent.skill_sources.as_ref()),
    ]
}

#[test]
fn both_keys_read_in_both_tables_under_a_header_and_inline() {
    let pandra = || vec![AddedSource::Pandra];
    let headers = "[defaults]\ninstruction-sources = [\"pandra\"]\nskill-sources = []\n\n\
                   [agents.\"a\"]\ninstruction-sources = []\nskill-sources = [\"pandra\"]\n";
    let (_written, config) = configuration(headers);
    assert_eq!(
        lists(&config),
        [
            Some((pandra(), 2)),
            Some((vec![], 3)),
            Some((vec![], 6)),
            Some((pandra(), 7)),
        ]
    );
    let inline = "defaults = { instruction-sources = [\"pandra\"], skill-sources = [] }\n\
                  agents = { \"a\" = { instruction-sources = [], skill-sources = [\"pandra\"] } }\n";
    let (_written, config) = configuration(inline);
    assert_eq!(
        lists(&config),
        [
            Some((pandra(), 1)),
            Some((vec![], 1)),
            Some((vec![], 2)),
            Some((pandra(), 2)),
        ]
    );
    let all = "[defaults]\ninstruction-sources = [\"home\", \"repo\", \"pandra\"]\n\
               skill-sources = [\"home\"]\n\n\
               [agents.\"a\"]\ninstruction-sources = [\"repo\"]\nskill-sources = [\"home\", \"pandra\"]\n";
    let (_written, config) = configuration(all);
    assert_eq!(
        lists(&config),
        [
            Some((
                vec![AddedSource::Home, AddedSource::Repo, AddedSource::Pandra],
                2
            )),
            Some((vec![AddedSource::Home], 3)),
            Some((vec![AddedSource::Repo], 6)),
            Some((vec![AddedSource::Home, AddedSource::Pandra], 7)),
        ]
    );
    let inline = "defaults = { instruction-sources = [\"repo\"], skill-sources = [\"home\"] }\n\
                  agents = { \"a\" = { instruction-sources = [\"home\"], skill-sources = [] } }\n";
    let (_written, config) = configuration(inline);
    assert_eq!(
        lists(&config),
        [
            Some((vec![AddedSource::Repo], 1)),
            Some((vec![AddedSource::Home], 1)),
            Some((vec![AddedSource::Home], 2)),
            Some((vec![], 2)),
        ]
    );
}

#[test]
fn an_unknown_or_repeated_entry_is_an_invalid_value_at_the_key() {
    let instructions = Rule::InvalidValue {
        expected: "a list of distinct sources: \"pandra\", \"home\", \"repo\", \"skill-guide\"",
    };
    let skills = Rule::InvalidValue {
        expected: "a list of distinct sources: \"pandra\", \"home\"",
    };
    let rows = [
        (
            "[defaults]\ninstruction-sources = [\"pandras\"]\n",
            "defaults.instruction-sources",
            2,
            &instructions,
        ),
        (
            "[agents.\"a\"]\nskill-sources = [\"pandra\", \"pandra\"]\n",
            "agents.\"a\".skill-sources",
            2,
            &skills,
        ),
        (
            "agents = { \"a\" = { instruction-sources = [\"harness\"] } }\n",
            "agents.\"a\".instruction-sources",
            1,
            &instructions,
        ),
        // A repository's skills are not a source.
        (
            "[defaults]\nskill-sources = [\"repo\"]\n",
            "defaults.skill-sources",
            2,
            &skills,
        ),
        (
            "agents = { \"a\" = { skill-sources = [\"home\", \"repo\"] } }\n",
            "agents.\"a\".skill-sources",
            1,
            &skills,
        ),
    ];
    for (text, key, line, invalid) in rows {
        assert_eq!(
            issues(text),
            [(key.to_owned(), line, invalid.clone())],
            "{text}"
        );
    }
}

#[test]
fn instruction_sources_take_the_skill_guide() {
    let (_written, config) = configuration(
        "[defaults]\ninstruction-sources = [\"skill-guide\", \"pandra\"]\n\n[agents.\"a\"]\n",
    );
    assert_eq!(
        lists(&config)[0],
        Some((vec![AddedSource::SkillGuide, AddedSource::Pandra], 2))
    );
    let skills = Rule::InvalidValue {
        expected: "a list of distinct sources: \"pandra\", \"home\"",
    };
    assert_eq!(
        issues("[defaults]\nskill-sources = [\"skill-guide\"]\n"),
        [("defaults.skill-sources".to_owned(), 2, skills)]
    );
}

/// `preload-skills` of `[defaults]` and of agent `a`, as written, with their lines.
fn preloads(config: &Configuration) -> [Option<(Vec<String>, u32)>; 2] {
    let agent = &config.agent("a").expect("agent a").value;
    let pair = |list: Option<&Located<Vec<SkillRef>>>| {
        list.map(|list| {
            let names = list.value.iter().map(ToString::to_string).collect();
            (names, list.at.line)
        })
    };
    [
        pair(config.defaults.preload_skills.as_ref()),
        pair(agent.preload_skills.as_ref()),
    ]
}

#[test]
fn both_tables_take_preload_skills() {
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    let headers = "[defaults]\npreload-skills = [\"pandra-code-rules\"]\n\n\
                   [agents.\"a\"]\npreload-skills = [\"superpowers:brainstorming\", \"review\"]\n";
    let (_written, config) = configuration(headers);
    assert_eq!(
        preloads(&config),
        [
            Some((names(&["pandra-code-rules"]), 2)),
            Some((names(&["superpowers:brainstorming", "review"]), 5)),
        ]
    );
    let inline = "defaults = { preload-skills = [] }\n\
                  agents = { \"a\" = { preload-skills = [\"review\", \"acme:simplify\"] } }\n";
    let (_written, config) = configuration(inline);
    assert_eq!(
        preloads(&config),
        [
            Some((vec![], 1)),
            Some((names(&["review", "acme:simplify"]), 2)),
        ]
    );
}

#[test]
fn a_preload_entry_must_be_a_skill_name() {
    let invalid = Rule::InvalidValue {
        expected: "a list of distinct skills, each a skill's name or namespace:name",
    };
    let rows = [
        (
            "a space",
            "[defaults]\npreload-skills = [\"a b\"]\n",
            "defaults.preload-skills",
            2,
        ),
        (
            "no name",
            "[agents.\"a\"]\npreload-skills = [\"ns:\"]\n",
            "agents.\"a\".preload-skills",
            2,
        ),
        (
            "no namespace",
            "agents = { \"a\" = { preload-skills = [\":name\"] } }\n",
            "agents.\"a\".preload-skills",
            1,
        ),
        (
            "named twice",
            "[defaults]\n\npreload-skills = [\"review\", \"simplify\", \"review\"]\n",
            "defaults.preload-skills",
            3,
        ),
        (
            "bare and qualified",
            "[agents.\"a\"]\npreload-skills = [\"review\", \"acme:review\"]\n",
            "agents.\"a\".preload-skills",
            2,
        ),
    ];
    for (row, text, key, line) in rows {
        assert_eq!(
            issues(text),
            [(key.to_owned(), line, invalid.clone())],
            "{row}"
        );
    }
}
