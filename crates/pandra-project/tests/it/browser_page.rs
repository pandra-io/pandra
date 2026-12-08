//! A `git` value that is a page a browser shows is refused when `pandra.toml` is read, with the
//! keys to write.

use pandra_project::{Definition, DefinitionProblem};
use pandra_protocol::ReservedEnv;

fn problems(text: &str) -> Vec<DefinitionProblem> {
    Definition::parse(text, &ReservedEnv::pandra())
        .expect_err("the definition is invalid")
        .problems()
        .to_vec()
}

/// The start of every refusal of a browser page as a `git` value.
const PAGE: &str = "is a page a browser shows, not a repository";

#[test]
fn a_browser_page_as_git_names_the_keys() {
    const COMMIT: &str = "3f1c2d4e5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d";
    let skill = |url: &str| format!("[skills.x]\ngit = \"{url}\"\n");
    // The example of a files page whose ref is `main` and whose directory is `reviewer`.
    let files = |repository: &str| {
        format!(
            "write `git = \"{repository}\"` with the ref in `tag`, `branch`, or `rev` and the directory in `path`, such as `branch = \"main\"` and `path = \"reviewer\"`"
        )
    };
    let rows: Vec<(&str, String, &str, String)> = vec![
        (
            "files with a path",
            skill("https://github.com/acme/agents/tree/main/reviewer"),
            "skills.x.git",
            files("https://github.com/acme/agents"),
        ),
        (
            "files without a path",
            skill("https://github.com/acme/agents/blob/main"),
            "skills.x.git",
            "write `git = \"https://github.com/acme/agents\"` with the ref in `tag`, `branch`, or `rev`, such as `branch = \"main\"`".to_owned(),
        ),
        (
            "a host in another case",
            skill("https://GitHub.com/acme/agents/tree/main/reviewer"),
            "skills.x.git",
            files("https://GitHub.com/acme/agents"),
        ),
        (
            "gitlab",
            skill("https://gitlab.com/acme/agents/-/tree/main/reviewer"),
            "skills.x.git",
            files("https://gitlab.com/acme/agents"),
        ),
        (
            "bitbucket",
            skill("https://bitbucket.org/acme/agents/src/main/reviewer"),
            "skills.x.git",
            files("https://bitbucket.org/acme/agents"),
        ),
        (
            "codeberg with the branch stated",
            skill("https://codeberg.org/acme/agents/src/branch/main/reviewer"),
            "skills.x.git",
            "write `git = \"https://codeberg.org/acme/agents\"` with the ref in `branch` and the directory in `path`, such as `branch = \"main\"` and `path = \"reviewer\"`".to_owned(),
        ),
        (
            "codeberg at a commit",
            skill(&format!("https://codeberg.org/acme/agents/src/commit/{COMMIT}/reviewer")),
            "skills.x.git",
            format!("write `git = \"https://codeberg.org/acme/agents\"`, `rev = \"{COMMIT}\"`, and `path = \"reviewer\"`"),
        ),
        (
            "a release",
            skill("https://github.com/acme/agents/releases/tag/v1.0"),
            "skills.x.git",
            "write `git = \"https://github.com/acme/agents\"` and `tag = \"v1.0\"`".to_owned(),
        ),
        (
            "a commit",
            skill(&format!("https://github.com/acme/agents/commit/{COMMIT}")),
            "skills.x.git",
            format!("write `git = \"https://github.com/acme/agents\"` and `rev = \"{COMMIT}\"`"),
        ),
        (
            "a short commit",
            skill("https://github.com/acme/agents/commit/abc1234"),
            "skills.x.git",
            "write `git = \"https://github.com/acme/agents\"`; abc1234 names no branch or tag; give the full 40-character commit instead".to_owned(),
        ),
        (
            "no ref",
            skill("https://github.com/acme/agents/tree/"),
            "skills.x.git",
            "write `git = \"https://github.com/acme/agents\"`; it names no ref".to_owned(),
        ),
        (
            "no repository URL",
            skill("https://user@github.com/acme/agents/tree/main"),
            "skills.x.git",
            "`https://***@github.com/acme/agents` has user information, which an `https://` Git URL must not carry".to_owned(),
        ),
        (
            "no tag",
            skill("https://github.com/acme/agents/releases"),
            "skills.x.git",
            "write `git = \"https://github.com/acme/agents\"`; it names no tag; write the tag in `tag`".to_owned(),
        ),
    ];
    assert_refused(&rows);
}

#[test]
fn every_source_table_refuses_a_browser_page() {
    let files = "write `git = \"https://github.com/acme/agents\"` with the ref in `tag`, `branch`, or `rev` and the directory in `path`, such as `branch = \"main\"` and `path = \"reviewer\"`";
    let rows: Vec<(&str, String, &str, String)> = vec![
        (
            "base",
            "[base]\ngit = \"https://github.com/acme/agents/tree/main/reviewer\"\n".to_owned(),
            "base.git",
            files.to_owned(),
        ),
        (
            "a plugin",
            "[plugins.x]\ngit = \"https://github.com/acme/agents/tree/main/reviewer\"\n".to_owned(),
            "plugins.x.git",
            files.to_owned(),
        ),
        (
            "instructions",
            "[[instructions]]\ngit = \"https://github.com/acme/agents/blob/main/AGENTS.md\"\n".to_owned(),
            "instructions[0].git",
            "write `git = \"https://github.com/acme/agents\"` with the ref in `tag`, `branch`, or `rev` and the directory in `path`, such as `branch = \"main\"` and `path = \"AGENTS.md\"`".to_owned(),
        ),
    ];
    assert_refused(&rows);
}

/// Checks that each row's table, after `name = "a"`, has one problem, at the row's key, whose
/// whole message is the refusal with the row's reason.
fn assert_refused(rows: &[(&str, String, &str, String)]) {
    for (label, table, key, reason) in rows {
        let found = problems(&format!("name = \"a\"\n{table}"));
        let [problem] = found.as_slice() else {
            panic!("{label}: one problem: {found:?}");
        };
        assert_eq!(problem.key, *key, "{label}: {problem}");
        assert_eq!(
            problem.to_string(),
            format!("3:7: `{key}`: {PAGE}: {reason}"),
            "{label}"
        );
    }
}

#[test]
fn a_browser_page_s_suggested_values_are_escaped() {
    let found = problems(
        "name = \"a\"\n[skills.x]\ngit = \"https://github.com/acme/agents/tree/main/a\\u001b\\\"b\\U0001F600\"\n",
    );
    let [problem] = found.as_slice() else {
        panic!("one problem: {found:?}");
    };
    let message = problem.to_string();
    assert_eq!(
        message,
        format!(
            "3:7: `skills.x.git`: {PAGE}: write `git = \"https://github.com/acme/agents\"` with the ref in `tag`, `branch`, or `rev` and the directory in `path`, such as `branch = \"main\"` and `path = \"a\\u001B\\\"b\\U0001F600\"`"
        )
    );
    assert!(
        message.is_ascii() && !message.chars().any(|c| c.is_ascii_control()),
        "no character a terminal acts on or hides: {message:?}"
    );
    let assignment = message
        .rsplit_once("such as `branch = \"main\"` and `")
        .and_then(|(_, rest)| rest.strip_suffix('`'))
        .expect("the path's assignment");
    let document: toml_edit::DocumentMut = assignment.parse().expect("the assignment is TOML");
    assert_eq!(document["path"].as_str(), Some("a\u{1b}\"b\u{1f600}"));
}

#[test]
fn repository_urls_still_parse() {
    for url in [
        "https://github.com/acme/agents",
        "https://github.com/acme/agents.git",
        "https://gitlab.com/group/sub/agents",
        "https://git.example.com/acme/agents/tree/main",
    ] {
        let text = format!("name = \"a\"\n[skills.x]\ngit = \"{url}\"\n");
        Definition::parse(&text, &ReservedEnv::pandra())
            .unwrap_or_else(|error| panic!("{url}: {error:?}"));
    }
}

#[test]
fn a_recognized_host_without_a_path_is_no_page() {
    // With no `/` after the host the URL has no path, and the query's characters take two bytes
    // each, so a path taken to start anywhere but the URL's end can fall inside a character.
    let query = format!("https://github.com?{}", "\u{e9}".repeat(39));
    let rows = [
        (
            "the host alone",
            "https://github.com".to_owned(),
            "`https://github.com` names no repository".to_owned(),
        ),
        (
            "a query after the host",
            query.clone(),
            format!("`{query}` has a query, which a Git URL must not carry"),
        ),
    ];
    for (label, url, reason) in rows {
        let found = problems(&format!("name = \"a\"\n[skills.x]\ngit = \"{url}\"\n"));
        let messages: Vec<String> = found.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            vec![format!("3:7: `skills.x.git`: {reason}")],
            "{label}"
        );
    }
}
