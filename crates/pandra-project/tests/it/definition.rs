//! `pandra.toml` is parsed into the definition, or rejected with every problem located.

mod mcp;

use std::collections::BTreeMap;

use pandra_mcp::{NativeForm, NativeServer};
use pandra_package::SkillName;
use pandra_project::{
    Content, Definition, DefinitionProblem, EnvEntry, GitRef, InstructionsEntry, Location,
    McpServerEntry, ProblemKind, PromptEntry, SkillChoice, SkillEntry, Source,
};
use pandra_protocol::{GitUrl, GitUrlInput, IssueCode, ReservedEnv};

use crate::common::at;

mod hooks;

/// The example of the agent definition specification.
const SPEC_EXAMPLE: &str = r#"name = "reviewer"
version = "1.2.0"
description = "Reviews pull requests for correctness and style"

[[instructions]]
path = "instructions.md"

[skills.test-driven-development]
git = "https://github.com/obra/superpowers"
path = "skills/test-driven-development"
tag = "v4.0.0"

[mcp-servers.github]
registry = "io.github.github/github-mcp-server"
version = "1.4.0"
method = "remote"
"#;

fn problems(text: &str) -> Vec<DefinitionProblem> {
    Definition::parse(text, &ReservedEnv::pandra())
        .expect_err("the definition is invalid")
        .problems()
        .to_vec()
}

#[test]
fn parses_the_spec_example() {
    let definition =
        Definition::parse(SPEC_EXAMPLE, &ReservedEnv::pandra()).expect("the example is valid");
    assert_eq!(definition.name().as_str(), "reviewer");
    assert_eq!(definition.version(), Some("1.2.0"));
    assert_eq!(
        definition.description(),
        Some("Reviews pull requests for correctness and style")
    );
    assert_eq!(
        definition.instructions(),
        [InstructionsEntry {
            content: Content::Source(Source::Local {
                path: "instructions.md".to_owned()
            }),
            location: at(5, 1),
        }]
    );
    assert_eq!(
        definition.skills(),
        [SkillEntry {
            name: "test-driven-development".parse().expect("a skill name"),
            source: Source::Git {
                url: GitUrl::parse(
                    "https://github.com/obra/superpowers",
                    GitUrlInput::Definition
                )
                .expect("a Git URL"),
                path: Some("skills/test-driven-development".to_owned()),
                git_ref: Some(GitRef::Tag("v4.0.0".to_owned())),
            },
            location: at(8, 1),
        }]
    );
    assert_eq!(
        definition.mcp_servers(),
        [McpServerEntry {
            server: NativeServer {
                name: "github".parse().expect("a server name"),
                required: false,
                form: NativeForm::Registry {
                    name: "io.github.github/github-mcp-server".to_owned(),
                    version: Some("1.4.0".to_owned()),
                    registry_url: "https://registry.modelcontextprotocol.io".to_owned(),
                    method: Some("remote".to_owned()),
                    adjustments: BTreeMap::new(),
                },
            },
            location: at(13, 1),
        }]
    );
    assert_eq!(definition.license(), None);
    assert_eq!(definition.authors(), Vec::<String>::new());
    assert_eq!(definition.prompt(), None);
    assert!(definition.env().is_empty());

    // The tables the example leaves out, appended to it from line 17.
    let more = format!(
        "{SPEC_EXAMPLE}[prompt]\npath = 'prompts/initial.md'\n[[instructions]]\ntext = 'Point to exact lines.'\n[env.GITHUB_TOKEN]\nrequired = true\nsecret = true\ndescription = 'Reads pull requests'\n"
    );
    let definition = Definition::parse(&more, &ReservedEnv::pandra())
        .expect("the example with more tables is valid");
    assert_eq!(
        definition.prompt(),
        Some(&PromptEntry {
            content: Content::Source(Source::Local {
                path: "prompts/initial.md".to_owned()
            }),
            location: at(17, 1),
        })
    );
    assert_eq!(
        definition.instructions()[1],
        InstructionsEntry {
            content: Content::Text("Point to exact lines.".to_owned()),
            location: at(19, 1),
        }
    );
    let env: Vec<_> = definition
        .env()
        .iter()
        .map(|(name, entry)| (name.as_str(), entry))
        .collect();
    assert_eq!(
        env,
        [(
            "GITHUB_TOKEN",
            &EnvEntry {
                required: true,
                secret: true,
                description: Some("Reads pull requests".to_owned()),
                location: at(21, 6),
            }
        )]
    );
}

#[test]
fn reports_every_problem_together() {
    // `[initial-prompt]`, the prompt's name before the rename, is unknown with no suggestion.
    let found =
        problems("nmae = \"x\"\nversion = \"v1\"\n[[skils]]\n[initial-prompt]\ntext = \"Go.\"\n");
    let summary: Vec<_> = found
        .iter()
        .map(|p| {
            (
                p.location,
                p.key.as_str(),
                p.kind.code(),
                p.suggestion.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (at(1, 1), "nmae", IssueCode::KeyUnknown, Some("name")),
            (at(1, 1), "name", IssueCode::KeyMissing, None),
            (at(2, 11), "version", IssueCode::ValueInvalid, None),
            (at(3, 3), "skils", IssueCode::KeyUnknown, Some("skills")),
            (at(4, 2), "initial-prompt", IssueCode::KeyUnknown, None),
        ]
    );
    assert_eq!(
        found[0].to_string(),
        "1:1: unknown key `nmae`; did you mean `name`?"
    );
}

/// Definitions with one invalid value, the key reported, and its line and column.
const INVALID_VALUES: &[(&str, &str, (u32, u32))] = &[
    ("name = 'Bad'", "name", (1, 8)),
    ("name = 'a'\nlicense = 'MIT OR'", "license", (2, 11)),
    ("name = 'a'\nhomepage = 'ftp://x'", "homepage", (2, 12)),
    (
        "name = 'a'\nrepository = 'https://@'",
        "repository",
        (2, 14),
    ),
    (
        "name = 'a'\ndescription = \"a\\nb\"",
        "description",
        (2, 15),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\nurl = 'https://h/a.tgz'",
        "skills.s.url",
        (4, 1),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\ntag = 'v1'\nbranch = 'main'",
        "skills.s.branch",
        (5, 1),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'git@github.com:acme/skills.git'",
        "skills.s.git",
        (3, 7),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\nrev = 'abc'",
        "skills.s.rev",
        (4, 7),
    ),
    (
        "name = 'a'\n[skills.s]\nurl = 'https://h/a.tgz'\nsha256 = 'sha256:0000000000000000000000000000000000000000000000000000000000000000'",
        "skills.s.sha256",
        (4, 10),
    ),
    (
        "name = 'a'\n[skills.s]\nurl = 'https://user@h/a.tgz'",
        "skills.s.url",
        (3, 7),
    ),
    (
        "name = 'a'\n[skills.s]\nurl = 'http://h/a.tgz'",
        "skills.s.url",
        (3, 7),
    ),
    (
        "name = 'a'\n[skills.s]\nurl = 'https://h/a/../b.tgz'",
        "skills.s.url",
        (3, 7),
    ),
    (
        "name = 'a'\n[skills.s]\nurl = 'https://h/%2E%2e/b.tgz'",
        "skills.s.url",
        (3, 7),
    ),
    (
        "name = 'a'\n[skills.s]\npath = '/abs'",
        "skills.s.path",
        (3, 8),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\npath = 'a/../b'",
        "skills.s.path",
        (4, 8),
    ),
    (
        "name = 'a'\n[skills.s]\npath = 'a'\ntag = 'v1'",
        "skills.s.tag",
        (4, 1),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\nsha256 = '0000000000000000000000000000000000000000000000000000000000000000'",
        "skills.s.sha256",
        (4, 1),
    ),
    (
        "name = 'a'\n[skills.s]\ngit = 'https://h/r'\npath = 'C:x'",
        "skills.s.path",
        (4, 8),
    ),
    ("name = 'a'\n[skills.s]", "skills.s", (2, 1)),
    (
        "name = 'a'\n[skills.Review]\npath = 'x'",
        "skills.Review",
        (2, 9),
    ),
    ("name = 'a'\n[[skills]]\npath = 'x'", "skills", (2, 1)),
    ("name = 'a'\nskills = 'x'", "skills", (2, 10)),
    (
        "name = 'a'\n[skills]\nreview = 'x'",
        "skills.review",
        (3, 10),
    ),
    (
        "name = 'a'\n[[instructions]]\ntext = 'x'\npath = 'i.md'",
        "instructions[0].path",
        (4, 1),
    ),
    // A file that is not TOML is that one problem, whatever else is wrong in it.
    ("nmae = 'a'\nversion = \n", "", (2, 11)),
    ("name = 'a'\n[env.1X]", "env.1X", (2, 6)),
    (
        "name = 'a'\n[env.X]\nsecret = 'yes'",
        "env.X.secret",
        (3, 10),
    ),
    // TOML puts a key written after a table header into that table.
    (
        "name = 'a'\n[[instructions]]\npath = 'i.md'\nversion = '1.0.0'",
        "instructions[0].version",
        (4, 1),
    ),
];

#[test]
fn rejects_each_invalid_value() {
    for &(text, key, (line, column)) in INVALID_VALUES {
        let found = problems(text);
        assert!(
            matches!(
                found.as_slice(),
                [problem] if problem.key == key
                    && problem.location == at(line, column)
                    && matches!(problem.kind, ProblemKind::Invalid(_))
            ),
            "{text:?}: {found:?}"
        );
    }
    let scp = problems("name = 'a'\n[skills.s]\ngit = 'git@github.com:acme/skills.git'");
    assert!(
        scp[0]
            .to_string()
            .contains("`ssh://git@github.com/acme/skills.git`"),
        "{}",
        scp[0]
    );
    // A top-level key in a table may be meant for either, so it keeps the table's suggestion.
    let misplaced = problems("name = 'a'\n[skills.s]\npath = 'a'\nname = 'x'\nenv = 'y'");
    let messages: Vec<String> = misplaced.iter().map(ToString::to_string).collect();
    assert_eq!(
        messages,
        [
            "4:1: `skills.s.name`: is not a key of this table; top-level keys must come before the first table",
            "5:1: `skills.s.env`: is not a key of this table; top-level keys must come before the first table; did you mean `rev`?",
        ]
    );
}

#[test]
fn skill_tables_report_their_keys() {
    let summary = |text: &str| -> Vec<(Location, String, IssueCode, Option<String>)> {
        problems(text)
            .into_iter()
            .map(|p| (p.location, p.key, p.kind.code(), p.suggestion))
            .collect()
    };
    assert_eq!(
        summary("name = 'a'\n[skills.review]\npth = 'x'"),
        [
            (
                at(2, 1),
                "skills.review".to_owned(),
                IssueCode::ValueInvalid,
                None
            ),
            (
                at(3, 1),
                "skills.review.pth".to_owned(),
                IssueCode::KeyUnknown,
                Some("path".to_owned())
            ),
        ],
        "the unknown key, and the table that then has no source"
    );
    assert_eq!(
        summary("name = 'a'\ninstructions-mode = 'replace'\n[[instructions]]\npath = 'i.md'"),
        [(
            at(2, 1),
            "instructions-mode".to_owned(),
            IssueCode::KeyUnknown,
            None
        )],
        "the definition has no key for the mode"
    );
}

#[test]
fn messages_show_keys_escaped() {
    let found = problems("name = \"a\"\n\"\\u001B]0;x\\u0007\" = 1");
    assert_eq!(
        found[0].key, "\u{1b}]0;x\u{7}",
        "the key keeps the exact value"
    );
    assert_eq!(found[0].to_string(), r"2:1: unknown key `\u{1b}]0;x\u{7}`");
}

#[test]
fn has_external_sources_is_true_for_git_and_https() {
    for (tables, external) in [
        (
            "[skills.a]\npath = \"skills/a\"\n[[instructions]]\ntext = \"Be brief.\"",
            false,
        ),
        ("[skills.a]\ngit = \"https://h/r\"", true),
        ("skills = { a = { path = \"skills/a\" } }", false),
        ("[[instructions]]\nurl = \"https://h/i.md\"", true),
        ("[prompt]\nurl = \"https://h/p.md\"", true),
        ("[plugins.demo]\npath = \"p\"", false),
        ("plugins = { demo = { git = \"https://h/r\" } }", true),
    ] {
        let definition =
            Definition::parse(&format!("name = \"a\"\n{tables}"), &ReservedEnv::pandra())
                .expect("a valid definition");
        assert_eq!(definition.has_external_sources(), external, "{tables:?}");
    }
}

#[test]
fn a_plugin_table_is_read() {
    let definition = Definition::parse(
        "name = \"a\"\n\n[plugins.superpowers]\ngit = \"https://github.com/obra/superpowers\"\ntag = \"v7.0.2\"\nexclude-skills = [\"writing-skills\"]\n",
        &ReservedEnv::pandra(),
    )
    .expect("a valid definition");
    let [plugin] = definition.plugins() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.name.as_str(), "superpowers");
    assert!(
        matches!(&plugin.source, Source::Git { git_ref: Some(GitRef::Tag(tag)), .. } if tag == "v7.0.2")
    );
    let excluded: SkillName = "writing-skills".parse().expect("a skill name");
    assert_eq!(plugin.choice(), SkillChoice::Except(vec![excluded]));
    assert_eq!(plugin.location.line, 3);
    assert_eq!(
        plugin.exclude_skills.as_ref().map(|e| e.location.line),
        Some(6)
    );
    assert!(definition.has_external_sources());
}

#[test]
fn a_plugin_table_may_name_the_skills_it_takes() {
    let parse = |table: &str| {
        let definition = Definition::parse(
            &format!("name = \"a\"\n\n[plugins.demo]\npath = \"p\"\n{table}"),
            &ReservedEnv::pandra(),
        )
        .expect("a valid definition");
        definition.plugins()[0].choice()
    };
    let name = |text: &str| -> SkillName { text.parse().expect("a skill name") };
    assert_eq!(
        parse("skills = [\"a\", \"b\"]\n"),
        SkillChoice::Only(vec![name("a"), name("b")])
    );
    assert_eq!(parse("skills = []\n"), SkillChoice::Only(Vec::new()));
    assert_eq!(parse(""), SkillChoice::Except(Vec::new()));
}

/// A plugin's key must be a namespace, and `skills` or `exclude-skills` an array of skill names,
/// each once.
#[test]
fn plugin_table_problems() {
    let rows: [(&str, &str, IssueCode, &str, &str); 7] = [
        (
            "a key that is no namespace",
            "[plugins.\"a b\"]\npath = \"p\"\n",
            IssueCode::ValueInvalid,
            "plugins.a b",
            "",
        ),
        (
            "exclude-skills that is not an array",
            "[plugins.demo]\npath = \"p\"\nexclude-skills = \"a\"\n",
            IssueCode::ValueInvalid,
            "plugins.demo.exclude-skills",
            "must be an array of names",
        ),
        (
            "a name that is no skill name",
            "[plugins.demo]\npath = \"p\"\nexclude-skills = [\"Bad Name\"]\n",
            IssueCode::ValueInvalid,
            "plugins.demo.exclude-skills[0]",
            "",
        ),
        (
            "a name listed twice",
            "[plugins.demo]\npath = \"p\"\nexclude-skills = [\"a\", \"a\"]\n",
            IssueCode::ValueInvalid,
            "plugins.demo.exclude-skills[1]",
            "is listed twice",
        ),
        (
            "a qualified name",
            "[plugins.demo]\npath = \"p\"\nexclude-skills = [\"demo:a\"]\n",
            IssueCode::ValueInvalid,
            "plugins.demo.exclude-skills[0]",
            "",
        ),
        (
            "a skill to take listed twice",
            "[plugins.demo]\npath = \"p\"\nskills = [\"a\", \"a\"]\n",
            IssueCode::ValueInvalid,
            "plugins.demo.skills[1]",
            "is listed twice",
        ),
        (
            "both keys",
            "[plugins.demo]\npath = \"p\"\nexclude-skills = [\"a\"]\nskills = [\"b\"]\n",
            IssueCode::ValueInvalid,
            "plugins.demo.skills",
            "cannot be given with `exclude-skills`",
        ),
    ];
    for (label, table, code, key, text) in rows {
        let found = problems(&format!("name = \"a\"\n{table}"));
        let [problem] = found.as_slice() else {
            panic!("{label}: one problem: {found:?}");
        };
        assert_eq!(problem.kind.code(), code, "{label}: {problem}");
        assert_eq!(problem.key, key, "{label}: {problem}");
        assert!(problem.to_string().contains(text), "{label}: {problem}");
    }
}

#[test]
fn a_plugin_table_may_be_inline() {
    let definition = Definition::parse(
        "name = \"a\"\nplugins = { demo = { path = \"p\", exclude-skills = [\"a\"] } }\n",
        &ReservedEnv::pandra(),
    )
    .expect("a valid definition");
    let [plugin] = definition.plugins() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.name.as_str(), "demo");
    assert_eq!(
        plugin.source,
        Source::Local {
            path: "p".to_owned()
        }
    );
    let excluded: SkillName = "a".parse().expect("a skill name");
    assert_eq!(plugin.choice(), SkillChoice::Except(vec![excluded]));
}

/// A reserved name is refused where it is written: one Pandra sets, one under a removed prefix;
/// an ordinary name passes.
#[test]
fn refuses_reserved_env_names() {
    let rows = [
        (
            "PANDRA_BIN",
            Some("Pandra or the harness sets or removes this variable"),
        ),
        (
            "CLAUDE_FOO",
            Some("Pandra filters the `CLAUDE_*` variables"),
        ),
        ("GITHUB_TOKEN", None),
    ];
    for (name, reason) in rows {
        let text = format!("name = 'a'\n[env.{name}]\nrequired = true\n");
        let got = Definition::parse(&text, &ReservedEnv::pandra());
        let Some(reason) = reason else {
            assert!(got.is_ok(), "{name}: {got:?}");
            continue;
        };
        let errors = got.expect_err("the name is reserved");
        let [problem] = errors.problems() else {
            panic!("{name}: one problem: {errors:?}");
        };
        assert_eq!(problem.key, format!("env.{name}"));
        assert_eq!(problem.location, at(2, 6));
        assert_eq!(problem.kind.code(), IssueCode::EnvReserved);
        let shown = problem.to_string();
        assert!(shown.contains(reason), "{name}: {shown}");
    }
}

/// A pulled project's `pandra.toml` may list hundreds of thousands of names to leave out; the
/// check that each is listed once takes time that grows with the list, not with its square
/// (which took minutes at this size).
#[test]
fn a_long_exclusion_list_is_read_in_time() {
    let names: Vec<String> = (0..200_000).map(|i| format!("\"s{i}\"")).collect();
    let text = format!(
        "name = \"a\"\n[plugins.demo]\npath = \"p\"\nexclude-skills = [{}]\n",
        names.join(",")
    );
    let definition = Definition::parse(&text, &ReservedEnv::pandra()).expect("a valid definition");
    assert!(
        matches!(definition.plugins()[0].choice(), SkillChoice::Except(names) if names.len() == 200_000)
    );
}

/// Every key repeats the key of its table, so a long key above many entries would cost their
/// product (a 3.2 MB file used up 16 GB); reading stops once the keys and problems take 16 MiB.
#[test]
fn a_long_key_above_many_entries_stops_at_the_budget() {
    let server = "s".repeat(64 * 1024);
    let mut text = format!(
        "name = \"a\"\n[mcp-servers.{server}]\nregistry = \"io.github.acme/x\"\nversion = \"1.0.0\"\n[mcp-servers.{server}.inputs]\n"
    );
    text.extend((0..1000).map(|i| format!("a{i} = {{}}\n")));
    let problems = problems(&text);
    let spent: Vec<&DefinitionProblem> = problems
        .iter()
        .filter(|problem| matches!(&problem.kind, ProblemKind::Invalid(reason) if reason.contains("past 16777216 bytes")))
        .collect();
    let [spent] = spent.as_slice() else {
        panic!("one problem for the spent budget: {problems:?}");
    };
    assert_eq!(spent.key, format!("mcp-servers.{server}.inputs"));
    assert!(problems.len() < 10, "{} problems", problems.len());
}

#[test]
fn a_base_table_is_read() {
    let definition = Definition::parse(
        "name = \"a\"\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\nexclude-skills = [\"legacy-style\"]\nexclude-mcp-servers = [\"jira\"]\nexclude-instructions = true\n",
        &ReservedEnv::pandra(),
    )
    .expect("a valid definition");
    let base = definition.base().expect("a base");
    let Source::Oci { written, reference } = &base.source else {
        panic!("an oci source")
    };
    assert_eq!(written, "ghcr.io/acme/reviewer:1.2.0");
    assert_eq!(
        (
            reference.registry.as_str(),
            reference.repository.as_str(),
            reference.tag.as_deref()
        ),
        ("ghcr.io", "acme/reviewer", Some("1.2.0"))
    );
    assert_eq!(base.exclude_skills.as_ref().map(|e| e.names.len()), Some(1));
    assert_eq!(
        base.exclude_mcp_servers.as_ref().map(|e| e.location.line),
        Some(6)
    );
    assert_eq!(base.exclude_instructions.map(|at| at.line), Some(7));
    assert_eq!(base.location.line, 3);
    assert!(definition.has_external_sources());
}

/// `[base]` takes a project or a package and what to leave out of it.
#[test]
fn base_table_problems() {
    let rows: [(&str, &str, IssueCode, &str, &str); 13] = [
        (
            "oci and tag",
            "[base]\noci = \"ghcr.io/acme/reviewer:1\"\ntag = \"v1\"\n",
            IssueCode::ValueInvalid,
            "base.tag",
            "cannot be combined with `oci`",
        ),
        (
            "no source",
            "[base]\n",
            IssueCode::ValueInvalid,
            "base",
            "needs `path`, `git`, or `oci`",
        ),
        (
            "an archive",
            "[base]\nurl = \"https://example.com/a.tar.gz\"\n",
            IssueCode::ValueInvalid,
            "base.url",
            "a base is a project (`path` or `git`) or a package (`oci`)",
        ),
        (
            "a reference without a tag",
            "[base]\noci = \"ghcr.io/acme/reviewer\"\n",
            IssueCode::ValueInvalid,
            "base.oci",
            "needs a tag or a digest",
        ),
        (
            "no reference",
            "[base]\noci = \"not a reference\"\n",
            IssueCode::ValueInvalid,
            "base.oci",
            "must be an OCI reference such as `ghcr.io/acme/reviewer:1.2.0`",
        ),
        (
            "a Git host",
            "[base]\noci = \"github.com/acme/agents\"\n",
            IssueCode::ValueInvalid,
            "base.oci",
            "must be an OCI reference such as `ghcr.io/acme/reviewer:1.2.0`",
        ),
        (
            "oci and path",
            "[base]\noci = \"ghcr.io/acme/reviewer:1\"\npath = \"x\"\n",
            IssueCode::ValueInvalid,
            "base.path",
            "cannot be combined with `oci`",
        ),
        (
            "exclude-instructions that is not a boolean",
            "[base]\npath = \"../base\"\nexclude-instructions = \"yes\"\n",
            IssueCode::ValueInvalid,
            "base.exclude-instructions",
            "must be a boolean",
        ),
        (
            "a misspelled key",
            "[base]\npath = \"../base\"\nexclude-skill = []\n",
            IssueCode::KeyUnknown,
            "base.exclude-skill",
            "did you mean `exclude-skills`?",
        ),
        (
            "exclude-prompt",
            "[base]\npath = \"../base\"\nexclude-prompt = true\n",
            IssueCode::KeyUnknown,
            "base.exclude-prompt",
            "",
        ),
        (
            "a skill listed bare and qualified",
            "[base]\npath = \"../base\"\nexclude-skills = [\"brainstorming\", \"superpowers:brainstorming\"]\n",
            IssueCode::ValueInvalid,
            "base.exclude-skills[1]",
            "is listed twice",
        ),
        (
            "a qualified name with a second colon",
            "[base]\npath = \"../base\"\nexclude-skills = [\"a:b:c\"]\n",
            IssueCode::ValueInvalid,
            "base.exclude-skills[0]",
            "",
        ),
        (
            "a server listed twice",
            "[base]\noci = \"ghcr.io/acme/reviewer:1\"\nexclude-mcp-servers = [\"a\", \"a\"]\n",
            IssueCode::ValueInvalid,
            "base.exclude-mcp-servers[1]",
            "is listed twice",
        ),
    ];
    assert_one_problem_each(&rows);
}

/// `oci` is refused in every table but `[base]`, and the plugin table stays as it was.
#[test]
fn oci_is_a_key_of_the_base_only() {
    let rows: [(&str, &str, IssueCode, &str, &str); 3] = [
        (
            "oci on a skill",
            "[skills.review]\npath = \"skills/review\"\noci = \"ghcr.io/acme/reviewer:1\"\n",
            IssueCode::KeyUnknown,
            "skills.review.oci",
            "",
        ),
        (
            "oci on a plugin",
            "[plugins.tools]\npath = \"p\"\noci = \"ghcr.io/acme/tools:1\"\n",
            IssueCode::KeyUnknown,
            "plugins.tools.oci",
            "",
        ),
        (
            "exclude-mcp-servers on a plugin",
            "[plugins.tools]\npath = \"p\"\nexclude-mcp-servers = [\"a\"]\n",
            IssueCode::KeyUnknown,
            "plugins.tools.exclude-mcp-servers",
            "",
        ),
    ];
    assert_one_problem_each(&rows);
    for table in ["skills.review", "plugins.tools"] {
        let found = problems(&format!(
            "name = \"a\"\n[{table}]\npath = \"p\"\noci = \"ghcr.io/acme/reviewer:1\"\n"
        ));
        assert_eq!(found[0].suggestion, None, "{table}: oci is no key of it");
    }
}

/// Checks that each row's table, after `name = "a"`, has one problem with the row's code and
/// key, whose message contains the row's text.
fn assert_one_problem_each(rows: &[(&str, &str, IssueCode, &str, &str)]) {
    for &(label, table, code, key, text) in rows {
        let found = problems(&format!("name = \"a\"\n{table}"));
        let [problem] = found.as_slice() else {
            panic!("{label}: one problem: {found:?}");
        };
        assert_eq!(problem.kind.code(), code, "{label}: {problem}");
        assert_eq!(problem.key, key, "{label}: {problem}");
        assert!(problem.to_string().contains(text), "{label}: {problem}");
    }
}

#[test]
fn a_path_base_is_not_external() {
    let definition = Definition::parse(
        "name = \"a\"\n[base]\npath = \"../base\"\n",
        &ReservedEnv::pandra(),
    )
    .expect("a valid definition");
    assert!(!definition.has_external_sources());
}

#[test]
fn a_base_table_may_be_inline() {
    let definition = Definition::parse(
        "name = \"a\"\nbase = { path = \"../base\", exclude-skills = [\"a\"] }\n",
        &ReservedEnv::pandra(),
    )
    .expect("a valid definition");
    let base = definition.base().expect("a base");
    assert_eq!(
        base.source,
        Source::Local {
            path: "../base".to_owned()
        }
    );
    let excluded: Vec<String> = base
        .exclude_skills
        .iter()
        .flat_map(|e| &e.names)
        .map(ToString::to_string)
        .collect();
    assert_eq!(excluded, ["a"]);
}
