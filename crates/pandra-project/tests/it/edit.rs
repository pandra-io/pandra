//! Format-preserving edits of `pandra.toml`: what an edit adds or removes changes, and every
//! other byte stays.

use std::collections::BTreeMap;

use pandra_mcp::{NativeForm, NativeInput, PackageKind, RemoteKind};
use pandra_package::bundle::Runtime;
use pandra_package::{InputFormat, Namespace, ServerName, SkillName};
use pandra_project::{
    ComponentRef, Definition, DefinitionEdit, EditError, GitRef, SkillChoice, Source,
};
use pandra_protocol::{GitUrl, GitUrlInput, ReservedEnv};

use crate::common::{local, oci};

fn edit(text: &str) -> DefinitionEdit {
    DefinitionEdit::open(text).expect("a TOML document")
}

fn git(url: &str, path: &str, git_ref: Option<GitRef>) -> Source {
    Source::Git {
        url: GitUrl::parse(url, GitUrlInput::Definition).expect("URL"),
        path: Some(path.to_owned()),
        git_ref,
    }
}

fn name(text: &str) -> SkillName {
    SkillName::try_from(text.to_owned()).expect("skill name")
}

fn tag(text: &str) -> GitRef {
    GitRef::Tag(text.to_owned())
}

const WITH_SKILL: &str = r#"#:schema https://pandra.io/schemas/agent-definition/v0.schema.json
name = "reviewer"   # the local name

[[instructions]]
path = "instructions.md"

# reviews pull requests
[skills.review]
path = "skills/review"

[mcp-servers.github]
url = "https://mcp.example.com/mcp"   # kept as written

[env.TOKEN]
secret = true
"#;

#[test]
fn adds_a_skill_after_the_last_skill() {
    let mut edit = edit(WITH_SKILL);
    edit.add_skill(
        &name("tdd"),
        &git(
            "https://github.com/obra/superpowers",
            "skills/tdd",
            Some(tag("v1")),
        ),
    );
    assert_eq!(
        edit.to_text(),
        r#"#:schema https://pandra.io/schemas/agent-definition/v0.schema.json
name = "reviewer"   # the local name

[[instructions]]
path = "instructions.md"

# reviews pull requests
[skills.review]
path = "skills/review"

[skills.tdd]
git = "https://github.com/obra/superpowers"
path = "skills/tdd"
tag = "v1"

[mcp-servers.github]
url = "https://mcp.example.com/mcp"   # kept as written

[env.TOKEN]
secret = true
"#
    );
}

#[test]
fn adds_the_first_skill_before_mcp_and_env() {
    let mut edit = edit(
        "name = \"a\"\n\n[mcp-servers.github]\nurl = \"https://x\"\n\n[env.TOKEN]\nsecret = true\n",
    );
    edit.add_skill(
        &name("review"),
        &Source::Local {
            path: "skills/review".to_owned(),
        },
    );
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n[skills.review]\npath = \"skills/review\"\n\n[mcp-servers.github]\nurl = \"https://x\"\n\n[env.TOKEN]\nsecret = true\n"
    );
}

#[test]
fn updates_a_ref_in_place() {
    let rows = [
        (
            "tag to branch, comments kept",
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"   # upstream\n# pinned for now\ntag = \"v1\"   # see #12\npath = \"skills/tdd\"\n",
            Some(GitRef::Branch("main".to_owned())),
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"   # upstream\n# pinned for now\nbranch = \"main\"   # see #12\npath = \"skills/tdd\"\n",
        ),
        (
            "no ref to a tag after path",
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\n# end\n",
            Some(tag("v2")),
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v2\"\n# end\n",
        ),
        (
            "a tag removed",
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\ntag = \"v1\"\npath = \"skills/tdd\"\n",
            None,
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\n",
        ),
    ];
    for (row, text, git_ref, expected) in rows {
        let mut edit = edit(text);
        edit.update_git_ref(&ComponentRef::Skill { name: name("tdd") }, git_ref.as_ref());
        assert_eq!(edit.to_text(), expected, "{row}");
    }
}

#[test]
fn removes_a_skill_and_keeps_comments() {
    let text = "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/o/r\"\npath = \"skills/tdd\"\n\n# our fork\n[skills.tdd-fork]\ngit = \"https://github.com/me/r\"\npath = \"skills/tdd\"\n\n[env.TOKEN]\nsecret = true\n";
    let mut edit = edit(text);
    edit.remove(&ComponentRef::Skill { name: name("tdd") });
    edit.remove(&ComponentRef::Skill {
        name: name("tdd-fork"),
    });
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n# our fork\n\n[env.TOKEN]\nsecret = true\n"
    );
}

#[test]
fn instructions_append_and_prompt_rules() {
    let mut first = edit("name = \"a\"\n\n[prompt]\npath = \"p.md\"\n");
    first.add_instructions(&Source::Local {
        path: "a.md".to_owned(),
    });
    assert_eq!(
        first.to_text(),
        "name = \"a\"\n\n[[instructions]]\npath = \"a.md\"\n\n[prompt]\npath = \"p.md\"\n",
        "the first instructions go before the prompt"
    );

    let text = "name = \"a\"\n\n[[instructions]]\npath = \"a.md\"\n\n[prompt]\ntext = \"Go.\"\n\n[skills.review]\npath = \"skills/review\"\n";
    let mut edit = edit(text);
    edit.add_instructions(&Source::Https {
        url: "https://example.com/b.md".to_owned(),
        path: None,
        sha256: None,
    });
    assert_eq!(
        edit.add_prompt(&Source::Local {
            path: "p.md".to_owned()
        }),
        Err(EditError::PromptExists)
    );
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n[[instructions]]\npath = \"a.md\"\n\n[[instructions]]\nurl = \"https://example.com/b.md\"\n\n[prompt]\ntext = \"Go.\"\n\n[skills.review]\npath = \"skills/review\"\n"
    );

    edit.remove(&ComponentRef::Prompt);
    assert_eq!(
        edit.add_prompt(&Source::Local {
            path: "p.md".to_owned()
        }),
        Ok(())
    );
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n[[instructions]]\npath = \"a.md\"\n\n[[instructions]]\nurl = \"https://example.com/b.md\"\n\n[prompt]\npath = \"p.md\"\n\n[skills.review]\npath = \"skills/review\"\n"
    );
}

#[test]
fn inline_instructions_and_prompt_are_edited() {
    let local = |path: &str| Source::Local {
        path: path.to_owned(),
    };
    let inline = "name = \"a\"\n# the role\ninstructions = [{ path = \"a.md\" }, { path = \"b.md\" }]\nprompt = { text = \"Go.\" }\n";

    // An edit elsewhere leaves both inline.
    let mut skill = edit(inline);
    skill.add_skill(&name("review"), &local("skills/review"));
    assert_eq!(
        skill.to_text(),
        format!("{inline}\n[skills.review]\npath = \"skills/review\"\n"),
        "adding a skill"
    );

    let mut added = edit(inline);
    added.add_instructions(&local("c.md"));
    assert_eq!(
        added.to_text(),
        "name = \"a\"\nprompt = { text = \"Go.\" }\n\n# the role\n[[instructions]]\npath = \"a.md\"\n\n[[instructions]]\npath = \"b.md\"\n\n[[instructions]]\npath = \"c.md\"\n",
        "adding instructions"
    );

    let mut removed = edit(inline);
    removed.remove(&ComponentRef::Instructions { index: 0 });
    assert_eq!(
        removed.to_text(),
        "name = \"a\"\nprompt = { text = \"Go.\" }\n\n# the role\n\n[[instructions]]\npath = \"b.md\"\n",
        "removing instructions: the comment stays, as for the header form"
    );

    let mut prompt = edit(inline);
    prompt.remove(&ComponentRef::Prompt);
    assert_eq!(
        prompt.to_text(),
        "name = \"a\"\n# the role\ninstructions = [{ path = \"a.md\" }, { path = \"b.md\" }]\n",
        "removing the prompt"
    );

    // Comments inside the inline array and after it go with the tables.
    let mut commented = edit(
        "name = \"a\"\ninstructions = [\n  # first\n  { path = \"a.md\" },\n  # second\n  { path = \"b.md\" },\n  # last\n] # tail\n",
    );
    commented.add_instructions(&local("c.md"));
    assert_eq!(
        commented.to_text(),
        "name = \"a\"\n\n# first\n[[instructions]] # tail\npath = \"a.md\"\n\n# second\n# last\n[[instructions]]\npath = \"b.md\"\n\n[[instructions]]\npath = \"c.md\"\n",
        "comments inside the inline array"
    );

    // Comments at the ends of entries' lines go on their tables' header lines.
    let mut trailing = edit(
        "name = \"a\"\n\n\n# the list\ninstructions = [\n  { path = \"a.md\" }, # the role\n  { path = \"b.md\" } # the style\n]\n",
    );
    trailing.add_instructions(&local("c.md"));
    assert_eq!(
        trailing.to_text(),
        "name = \"a\"\n\n# the list\n[[instructions]] # the role\npath = \"a.md\"\n\n[[instructions]] # the style\npath = \"b.md\"\n\n[[instructions]]\npath = \"c.md\"\n",
        "comments at the ends of entries"
    );

    let mut pinned = edit(
        "name = \"a\"\ninstructions = [{ git = \"https://github.com/o/r\", path = \"i.md\", tag = \"v1\" }]\n",
    );
    pinned.update_git_ref(
        &ComponentRef::Instructions { index: 0 },
        Some(&GitRef::Branch("main".to_owned())),
    );
    assert_eq!(
        pinned.to_text(),
        "name = \"a\"\n\n[[instructions]]\ngit = \"https://github.com/o/r\"\npath = \"i.md\"\nbranch = \"main\"\n",
        "updating an inline instruction's ref"
    );
}

#[test]
fn inline_skill_tables_are_edited() {
    let tdd = || {
        git(
            "https://github.com/obra/superpowers",
            "skills/tdd",
            Some(tag("v1")),
        )
    };
    let rows = [
        (
            "an inline skills table",
            "name = \"a\"\nskills = { review = { path = \"skills/review\" } }\n",
            "name = \"a\"\n\n[skills]\nreview = { path = \"skills/review\" }\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            "name = \"a\"\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
        ),
        (
            "an inline skill under a header",
            "name = \"a\"\n[skills]\nreview = { path = \"skills/review\" }\n",
            "name = \"a\"\n[skills]\nreview = { path = \"skills/review\" }\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            "name = \"a\"\n[skills]\n\n[skills.tdd]\ngit = \"https://github.com/obra/superpowers\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
        ),
    ];
    for (row, text, added, removed) in rows {
        let mut edit = edit(text);
        edit.add_skill(&name("tdd"), &tdd());
        assert_eq!(edit.to_text(), added, "{row}: added");
        edit.remove(&ComponentRef::Skill {
            name: name("review"),
        });
        assert_eq!(edit.to_text(), removed, "{row}: removed");
    }

    let mut inline = edit(
        "name = \"a\"\n[skills]\ntdd = { git = \"https://github.com/obra/superpowers\", tag = \"v1\", path = \"skills/tdd\" }\n",
    );
    inline.update_git_ref(
        &ComponentRef::Skill { name: name("tdd") },
        Some(&GitRef::Branch("main".to_owned())),
    );
    assert_eq!(
        inline.to_text(),
        "name = \"a\"\n[skills]\ntdd = { git = \"https://github.com/obra/superpowers\", path = \"skills/tdd\", branch = \"main\" }\n",
        "an inline skill's ref changes in place"
    );
}

#[test]
fn edited_text_parses_as_the_expected_definition() {
    let mut edit = edit(WITH_SKILL);
    let source = git(
        "https://github.com/obra/superpowers",
        "skills/tdd",
        Some(tag("v1")),
    );
    edit.add_skill(&name("tdd"), &source);
    edit.remove(&ComponentRef::Skill {
        name: name("review"),
    });

    let definition =
        Definition::parse(&edit.to_text(), &ReservedEnv::pandra()).expect("a valid definition");

    let skills: Vec<(&str, &Source)> = definition
        .skills()
        .iter()
        .map(|s| (s.name.as_str(), &s.source))
        .collect();
    assert_eq!(skills, [("tdd", &source)]);
}

#[test]
fn adds_updates_and_removes_mcp_tables() {
    let github: ServerName = "github".parse().expect("a server name");
    let registry = NativeForm::Registry {
        name: "io.github.github/github-mcp-server".to_owned(),
        version: Some("1.4.0".to_owned()),
        registry_url: "https://registry.modelcontextprotocol.io".to_owned(),
        method: Some("remote".to_owned()),
        adjustments: BTreeMap::new(),
    };
    let mut edit = DefinitionEdit::open("name = \"a\"\n").expect("a definition");
    edit.add_mcp_server(&github, &registry);
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n[mcp-servers.github]\nregistry = \"io.github.github/github-mcp-server\"\nversion = \"1.4.0\"\nmethod = \"remote\"\n"
    );

    let time: ServerName = "time".parse().expect("a server name");
    edit.add_mcp_server(
        &time,
        &NativeForm::Package {
            kind: PackageKind::Npm,
            name: "@modelcontextprotocol/server-time".to_owned(),
            version: "1.0.0".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            inputs: BTreeMap::new(),
        },
    );
    assert!(
        edit.to_text().ends_with("\n\n[mcp-servers.time]\npackage = \"npm\"\nname = \"@modelcontextprotocol/server-time\"\nversion = \"1.0.0\"\n"),
        "{}",
        edit.to_text()
    );

    let commented = "name = \"a\"\n\n# the GitHub server\n[mcp-servers.github]\nregistry = \"io.github.github/github-mcp-server\"\nversion = \"1.2.0\" # pinned for now\nmethod = \"remote\"\n\n[env.TOKEN]\nsecret = true\n";
    let mut edit = DefinitionEdit::open(commented).expect("a definition");
    edit.update_mcp_server(&github, Some("1.4.0"), None);
    assert_eq!(
        edit.to_text(),
        commented.replace("\"1.2.0\"", "\"1.4.0\""),
        "only the version changes"
    );
    assert!(edit.remove_mcp_server(&github));
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n# the GitHub server\n\n[env.TOKEN]\nsecret = true\n",
        "the comment above stays, above the next table"
    );
    assert!(!edit.remove_mcp_server(&github));

    let inline = "name = \"a\"\n\n[mcp-servers]\ngithub = { registry = \"io.github.github/github-mcp-server\", version = \"1.2.0\" }\n";
    let mut edit = DefinitionEdit::open(inline).expect("a definition");
    edit.update_mcp_server(&github, Some("1.4.0"), None);
    assert_eq!(edit.to_text(), inline.replace("\"1.2.0\"", "\"1.4.0\""));
    assert!(edit.remove_mcp_server(&github));
    assert_eq!(edit.to_text(), "name = \"a\"\n\n[mcp-servers]\n");

    let inline_root = "name = \"a\"\nmcp-servers = { time = { package = \"npm\", name = \"t\", version = \"1.0.0\" } }\n";
    let mut edit = DefinitionEdit::open(inline_root).expect("a definition");
    edit.add_mcp_server(
        &github,
        &NativeForm::Remote {
            url: "https://h/mcp".to_owned(),
            transport: RemoteKind::StreamableHttp,
            headers: Vec::new(),
            inputs: BTreeMap::new(),
        },
    );
    let text = edit.to_text();
    assert!(
        text.contains("[mcp-servers.github]") && text.contains("time = {"),
        "{text}"
    );
    let mut edit = DefinitionEdit::open(inline_root).expect("a definition");
    assert!(edit.remove_mcp_server(&"time".parse().expect("a name")));
    assert!(!edit.to_text().contains("time"), "{}", edit.to_text());
}

#[test]
fn writes_a_bundled_table() {
    let notes: ServerName = "notes".parse().expect("a server name");
    let form = NativeForm::Bundled {
        runtime: Runtime::Uv,
        path: "servers/notes".to_owned(),
        entry: "main.py".to_owned(),
        args: vec![
            "--root".to_owned(),
            "${WORKSPACE}".to_owned(),
            "--tz={zone}".to_owned(),
        ],
        env: vec![(
            "NOTES_TOKEN".parse().expect("a variable name"),
            "{token}".to_owned(),
        )],
        inputs: BTreeMap::from([
            (
                "token".to_owned(),
                NativeInput {
                    description: Some("Notes API token".to_owned()),
                    required: true,
                    secret: true,
                    ..NativeInput::default()
                },
            ),
            (
                "zone".to_owned(),
                NativeInput {
                    default: Some("UTC".to_owned()),
                    format: InputFormat::Filepath,
                    ..NativeInput::default()
                },
            ),
        ]),
    };
    let mut edit = DefinitionEdit::open("name = \"a\"\n").expect("a definition");
    edit.add_mcp_server(&notes, &form);
    let text = edit.to_text();
    assert_eq!(
        text,
        r#"name = "a"

[mcp-servers.notes]
runtime = "uv"
path = "servers/notes"
entry = "main.py"
args = ["--root", "${WORKSPACE}", "--tz={zone}"]
env = { NOTES_TOKEN = "{token}" }

[mcp-servers.notes.inputs.token]
description = "Notes API token"
required = true
secret = true

[mcp-servers.notes.inputs.zone]
default = "UTC"
format = "filepath"
"#
    );
    let read = Definition::parse(&text, &ReservedEnv::pandra()).expect("the table reads back");
    assert_eq!(read.mcp_servers()[0].server.form, form);
}

#[test]
fn replaces_a_bundled_table_in_place() {
    let notes: ServerName = "notes".parse().expect("a server name");
    let form = NativeForm::Bundled {
        runtime: Runtime::Binary,
        path: "ignored/by/the/replacement".to_owned(),
        entry: "bin/notes".to_owned(),
        args: Vec::new(),
        env: vec![("TZ".parse().expect("a variable name"), "{zone}".to_owned())],
        inputs: BTreeMap::from([(
            "zone".to_owned(),
            NativeInput {
                default: Some("UTC".to_owned()),
                ..NativeInput::default()
            },
        )]),
    };
    // (case, the definition, the definition after the replacement)
    let cases = [
        (
            "a table under its header",
            r#"name = "a"

# Notes, converted from a bundle.
[mcp-servers.notes]
runtime = "node" # what the bundle runs on
path = "tools/notes"
# The program it starts.
entry = "index.js"
args = ["--old"]
required = true

[mcp-servers.notes.inputs.old]
default = "x"
"#,
            r#"name = "a"

# Notes, converted from a bundle.
[mcp-servers.notes]
runtime = "binary" # what the bundle runs on
path = "tools/notes"
# The program it starts.
entry = "bin/notes"
required = true
env = { TZ = "{zone}" }

[mcp-servers.notes.inputs.zone]
default = "UTC"
"#,
        ),
        (
            "inline inputs under a header",
            r#"name = "a"

[mcp-servers.notes]
runtime = "node"
path = "tools/notes"
entry = "index.js"
inputs = { old = { default = "x" } } # what it asks for
"#,
            r#"name = "a"

[mcp-servers.notes]
runtime = "binary"
path = "tools/notes"
entry = "bin/notes"
inputs = { zone = { default = "UTC" } } # what it asks for
env = { TZ = "{zone}" }
"#,
        ),
        (
            "an inline table",
            r#"name = "a"
mcp-servers.notes = { runtime = "node", path = "tools/notes", entry = "index.js", args = ["--old"] }
"#,
            r#"name = "a"
mcp-servers.notes = { runtime = "binary", path = "tools/notes", entry = "bin/notes", env = { TZ = "{zone}" }, inputs = { zone = { default = "UTC" } } }
"#,
        ),
    ];
    for (case, before, after) in cases {
        let mut edit = DefinitionEdit::open(before).expect(case);
        edit.replace_bundled_server(&notes, &form);
        assert_eq!(edit.to_text(), after, "{case}");
    }
}

/// The repository of the plugin tests.
const D: &str = "https://github.com/acme/demo";

fn namespace(text: &str) -> Namespace {
    text.parse().expect("a namespace")
}

/// A Git repository's root at `git_ref`.
fn git_root(url: &str, git_ref: Option<GitRef>) -> Source {
    Source::Git {
        url: GitUrl::parse(url, GitUrlInput::Definition).expect("URL"),
        path: None,
        git_ref,
    }
}

#[test]
fn a_plugin_goes_after_the_skills() {
    let mut edit = edit(
        "name = \"a\"\n\n[skills.review]\npath = \"skills/review\"\n\n[env.TOKEN]\nrequired = true\n",
    );
    edit.add_plugin(
        &namespace("demo"),
        &git_root("https://github.com/acme/demo", Some(tag("v1"))),
        &SkillChoice::Except(Vec::new()),
        None,
    );
    let after = edit.to_text();
    assert_eq!(
        after,
        "name = \"a\"\n\n[skills.review]\npath = \"skills/review\"\n\n[plugins.demo]\ngit = \"https://github.com/acme/demo\"\ntag = \"v1\"\n\n[env.TOKEN]\nrequired = true\n"
    );
    assert!(Definition::parse(&after, &ReservedEnv::pandra()).is_ok());
}

#[test]
fn every_component_joins_its_section_whatever_the_order_of_the_commands() {
    // Each section is missing when its component is added, and a later section is already there.
    let mut edit =
        edit("name = \"a\"\n\n[plugins.demo]\npath = \"demo\"\n\n[env.TOKEN]\nrequired = true\n");
    edit.add_mcp_server(
        &"notes".parse().expect("a name"),
        &NativeForm::Remote {
            url: "https://h/mcp".to_owned(),
            transport: RemoteKind::StreamableHttp,
            headers: Vec::new(),
            inputs: BTreeMap::new(),
        },
    );
    edit.add_skill(&name("review"), &local("skills/review"));
    edit.add_prompt(&local("prompt.md")).expect("no prompt yet");
    edit.add_instructions(&local("instructions.md"));
    edit.add_skill(&name("lint"), &local("skills/lint"));
    let after = edit.to_text();
    assert_eq!(
        after,
        "name = \"a\"\n\n[[instructions]]\npath = \"instructions.md\"\n\n[prompt]\npath = \"prompt.md\"\n\n[skills.review]\npath = \"skills/review\"\n\n[skills.lint]\npath = \"skills/lint\"\n\n[plugins.demo]\npath = \"demo\"\n\n[mcp-servers.notes]\nurl = \"https://h/mcp\"\n\n[env.TOKEN]\nrequired = true\n"
    );
    assert!(Definition::parse(&after, &ReservedEnv::pandra()).is_ok());
}

#[test]
fn a_note_a_blank_line_keeps_apart_stays_above_a_new_table() {
    let mut edit = edit(
        "name = \"a\"\n\n# Notes for later.\n\n# The team's plugin\n[plugins.tools]\npath = \"tools\"\n",
    );
    edit.add_skill(&name("a"), &local("skills/a"));
    edit.add_skill(&name("b"), &local("skills/b"));
    assert_eq!(
        edit.to_text(),
        "name = \"a\"\n\n# Notes for later.\n\n[skills.a]\npath = \"skills/a\"\n\n[skills.b]\npath = \"skills/b\"\n\n# The team's plugin\n[plugins.tools]\npath = \"tools\"\n"
    );

    // The same note after the last skill stays above a skill added after it.
    let mut after = self::edit(
        "name = \"a\"\n\n[skills.a]\npath = \"skills/a\"\n\n# Notes for later.\n\n# The team's plugin\n[plugins.tools]\npath = \"tools\"\n",
    );
    after.add_skill(&name("b"), &local("skills/b"));
    assert_eq!(
        after.to_text(),
        "name = \"a\"\n\n[skills.a]\npath = \"skills/a\"\n\n# Notes for later.\n\n[skills.b]\npath = \"skills/b\"\n\n# The team's plugin\n[plugins.tools]\npath = \"tools\"\n",
        "after the last skill"
    );
}

#[test]
fn adds_plugins_in_their_section() {
    let rows = [
        (
            "with_exclusions",
            "name = \"a\"\n",
            "demo",
            local("p"),
            SkillChoice::Except(vec![name("a"), name("b")]),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nexclude-skills = [\"a\", \"b\"]\n",
        ),
        (
            "with_chosen_skills",
            "name = \"a\"\n",
            "demo",
            local("p"),
            SkillChoice::Only(vec![name("a"), name("b")]),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nskills = [\"a\", \"b\"]\n",
        ),
        (
            "second_plugin_follows_first",
            "name = \"a\"\n\n[plugins.one]\npath = \"one\"\n\n[mcp-servers.x]\nurl = \"https://x.example/mcp\"\n",
            "two",
            local("two"),
            SkillChoice::Except(Vec::new()),
            "name = \"a\"\n\n[plugins.one]\npath = \"one\"\n\n[plugins.two]\npath = \"two\"\n\n[mcp-servers.x]\nurl = \"https://x.example/mcp\"\n",
        ),
        (
            "dotted_plugin_name_is_quoted",
            "name = \"a\"\n",
            "a.b",
            local("p"),
            SkillChoice::Except(Vec::new()),
            "name = \"a\"\n\n[plugins.\"a.b\"]\npath = \"p\"\n",
        ),
    ];
    for (row, before, plugin, source, choice, want) in rows {
        let mut edit = DefinitionEdit::open(before).unwrap_or_else(|e| panic!("{row}: {e:?}"));
        let plugin: Namespace = plugin
            .parse()
            .unwrap_or_else(|e| panic!("{row}: namespace {plugin:?}: {e:?}"));
        edit.add_plugin(&plugin, &source, &choice, None);
        let after = edit.to_text();
        assert_eq!(after, want, "{row}");
        assert!(
            Definition::parse(&after, &ReservedEnv::pandra()).is_ok(),
            "{row}: {after}"
        );
    }
}

/// Updating `[plugins.demo]` writes the form of the choice, preserves comments and key order,
/// and switches source kinds in place.
#[test]
fn updates_plugin_tables_in_place() {
    let excluding = "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nexclude-skills = [\"a\"]\n";
    let taking = "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nskills = [\"a\", \"b\"]\n";
    let two_excluded =
        "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nexclude-skills = [\"a\", \"b\"]\n";
    let rows = [
        (
            "except_to_only",
            excluding,
            local("p"),
            SkillChoice::Only(vec![name("b")]),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nskills = [\"b\"]\n",
        ),
        (
            "only_to_empty_only",
            taking,
            local("p"),
            SkillChoice::Only(Vec::new()),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nskills = []\n",
        ),
        (
            "only_to_empty_except",
            taking,
            local("p"),
            SkillChoice::Except(Vec::new()),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\n",
        ),
        (
            "keeps_exclusions_and_comments",
            "name = \"a\"\n\n# ours\n[plugins.demo]\ngit = \"https://github.com/acme/demo\"\ntag = \"v1\" # pinned\nexclude-skills = [\"a\"]\n",
            git_root(D, Some(tag("v2"))),
            SkillChoice::Except(vec![name("b"), name("a")]),
            "name = \"a\"\n\n# ours\n[plugins.demo]\ngit = \"https://github.com/acme/demo\"\ntag = \"v2\" # pinned\nexclude-skills = [\"a\", \"b\"]\n",
        ),
        (
            "drops_exclusions_not_given",
            two_excluded,
            local("p"),
            SkillChoice::Except(vec![name("b"), name("c")]),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\nexclude-skills = [\"b\", \"c\"]\n",
        ),
        (
            "drops_all_exclusions",
            two_excluded,
            local("p"),
            SkillChoice::Except(Vec::new()),
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\n",
        ),
        (
            "adds_exclusion_key",
            "name = \"a\"\n\n[plugins.demo]\npath = \"p\"\n",
            local("p"),
            SkillChoice::Except(vec![name("a")]),
            excluding,
        ),
        (
            "changes_kind_of_source",
            excluding,
            git(D, "plugins/demo", Some(tag("v1"))),
            SkillChoice::Except(vec![name("a")]),
            "name = \"a\"\n\n[plugins.demo]\ngit = \"https://github.com/acme/demo\"\npath = \"plugins/demo\"\ntag = \"v1\"\nexclude-skills = [\"a\"]\n",
        ),
        (
            "keeps_keys_before_source",
            "name = \"a\"\n\n[plugins.demo]\nexclude-skills = [\"a\"]\ngit = \"https://github.com/acme/demo\"\nbranch = \"main\"\n",
            git_root(D, Some(tag("v1"))),
            SkillChoice::Except(vec![name("a")]),
            "name = \"a\"\n\n[plugins.demo]\nexclude-skills = [\"a\"]\ngit = \"https://github.com/acme/demo\"\ntag = \"v1\"\n",
        ),
    ];
    let demo = namespace("demo");
    for (row, before, source, choice, want) in rows {
        let mut edit = DefinitionEdit::open(before).unwrap_or_else(|e| panic!("{row}: {e:?}"));
        edit.update_plugin(&demo, &source, &choice, None);
        let after = edit.to_text();
        assert_eq!(after, want, "{row}");
        assert!(
            Definition::parse(&after, &ReservedEnv::pandra()).is_ok(),
            "{row}: {after}"
        );
    }
}

#[test]
fn removing_a_plugin() {
    let mut edit =
        edit("name = \"a\"\n\n[plugins.demo]\npath = \"p\"\n\n[plugins.other]\npath = \"o\"\n");
    edit.remove(&ComponentRef::Plugin {
        name: namespace("demo"),
    });
    let after = edit.to_text();
    assert_eq!(after, "name = \"a\"\n\n[plugins.other]\npath = \"o\"\n");
    assert!(Definition::parse(&after, &ReservedEnv::pandra()).is_ok());
}

#[test]
fn updating_an_inline_plugin_table() {
    let mut edit = edit("name = \"a\"\nplugins = { demo = { path = \"p\" } }\n");
    edit.update_plugin(
        &namespace("demo"),
        &git_root(D, Some(tag("v1"))),
        &SkillChoice::Except(vec![name("a")]),
        None,
    );
    let after = edit.to_text();
    assert!(
        after
            .lines()
            .nth(1)
            .is_some_and(|line| line.starts_with("plugins = {")),
        "{after}"
    );
    let definition = Definition::parse(&after, &ReservedEnv::pandra()).expect("valid");
    let [plugin] = definition.plugins() else {
        panic!("one plugin: {after}")
    };
    assert_eq!(plugin.name.as_str(), "demo");
    assert_eq!(plugin.source, git_root(D, Some(tag("v1"))));
    assert_eq!(plugin.choice(), SkillChoice::Except(vec![name("a")]));
}

#[test]
fn removing_an_inline_plugin_table() {
    let mut edit =
        edit("name = \"a\"\nplugins = { demo = { path = \"p\" }, other = { path = \"o\" } }\n");
    edit.remove(&ComponentRef::Plugin {
        name: namespace("demo"),
    });
    let after = edit.to_text();
    assert!(!after.contains("demo"), "{after}");
    let definition = Definition::parse(&after, &ReservedEnv::pandra()).expect("valid");
    let names: Vec<&str> = definition
        .plugins()
        .iter()
        .map(|plugin| plugin.name.as_str())
        .collect();
    assert_eq!(names, ["other"]);
}

/// The edits of `[base]`: each row's text before, the source `set_base` writes or `None` to
/// remove the base, and the whole text after, which parses as a definition.
#[test]
fn base_edits() {
    let rows: Vec<(&str, &str, Option<Source>, &str)> = vec![
        (
            "a_base_goes_first",
            "name = \"a\"\n\n[[instructions]]\npath = \"i.md\"\n\n[skills.review]\npath = \"skills/review\"\n",
            Some(oci("ghcr.io/acme/reviewer:1.2.0")),
            "name = \"a\"\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\n\n[[instructions]]\npath = \"i.md\"\n\n[skills.review]\npath = \"skills/review\"\n",
        ),
        (
            "a_base_in_an_empty_definition",
            "name = \"a\"\n",
            Some(local("../base")),
            "name = \"a\"\n\n[base]\npath = \"../base\"\n",
        ),
        (
            "replacing_the_base_keeps_exclusions",
            "name = \"a\"\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\" # pinned\nexclude-skills = [\"legacy\"]\n",
            Some(oci("ghcr.io/acme/reviewer:1.3.0")),
            "name = \"a\"\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.3.0\" # pinned\nexclude-skills = [\"legacy\"]\n",
        ),
        (
            "a_base_changes_its_kind",
            "name = \"a\"\n\n[base]\npath = \"../base\"\nexclude-instructions = true\n",
            Some(git(
                "https://github.com/acme/agents",
                "reviewer",
                Some(tag("v1")),
            )),
            "name = \"a\"\n\n[base]\ngit = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"v1\"\nexclude-instructions = true\n",
        ),
        (
            "removing_the_base",
            "name = \"a\"\n\n[base]\npath = \"../base\"\n\n[skills.review]\npath = \"skills/review\"\n",
            None,
            "name = \"a\"\n\n[skills.review]\npath = \"skills/review\"\n",
        ),
        (
            "replacing_an_inline_base",
            "name = \"a\"\nbase = { path = \"../base\", exclude-skills = [\"legacy\"] }\n\n[skills.review]\npath = \"skills/review\"\n",
            Some(oci("ghcr.io/acme/reviewer:1.2.0")),
            "name = \"a\"\nbase = { exclude-skills = [\"legacy\"], oci = \"ghcr.io/acme/reviewer:1.2.0\" }\n\n[skills.review]\npath = \"skills/review\"\n",
        ),
        (
            "removing_an_inline_base",
            "name = \"a\"\nbase = { path = \"../base\" }\n\n[skills.review]\npath = \"skills/review\"\n",
            None,
            "name = \"a\"\n\n[skills.review]\npath = \"skills/review\"\n",
        ),
    ];
    for (label, before, change, after) in rows {
        let mut definition = edit(before);
        match &change {
            Some(source) => definition.set_base(source),
            None => definition.remove(&ComponentRef::Base),
        }
        let text = definition.to_text();
        assert_eq!(text, after, "{label}");
        Definition::parse(&text, &ReservedEnv::pandra())
            .unwrap_or_else(|error| panic!("{label}: the result parses: {error}"));
    }
}
