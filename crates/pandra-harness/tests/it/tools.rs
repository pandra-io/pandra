//! Tool call titles: the name and the main argument, one line, at most 100 characters, and
//! the `Skill:` title of a call that reads a skill's `SKILL.md`.

use std::{path::PathBuf, sync::LazyLock};

use pandra_harness::{
    BraceLists, FileRole, RoleRef, SkillDirOrigin, SkillDirs, SkillRead, command_skill_read,
    skill_read, tool_title,
};

/// The directories of a run on Pi with the user's skills.
static DIRS: LazyLock<SkillDirs> = LazyLock::new(|| {
    SkillDirs::new(
        [
            "/d/homes/h/skills",
            "/d/agents/a/generations/g/skills",
            "/d/agents/a/generations/g/plugins",
            "/home/u/.agents/skills",
        ]
        .map(|dir| (PathBuf::from(dir), SkillDirOrigin::User)),
    )
});

/// The one directory the command and title rows read below.
static DIRS_H: LazyLock<SkillDirs> =
    LazyLock::new(|| SkillDirs::new([(PathBuf::from("/h/skills"), SkillDirOrigin::User)]));

fn skill_document(path: &str) -> Option<String> {
    DIRS_H.skill_document(path)
}

fn home(path: &str) -> RoleRef {
    RoleRef {
        role: FileRole::Home,
        path: path.to_owned(),
    }
}

#[test]
fn a_title_is_the_name_and_the_argument() {
    assert_eq!(tool_title("Bash", Some("cargo test")), "Bash: cargo test");
}

#[test]
fn a_missing_or_empty_argument_leaves_the_name() {
    assert_eq!(
        tool_title("mcp__github__get_issue", None),
        "mcp__github__get_issue"
    );
    assert_eq!(tool_title("Bash", Some("")), "Bash");
}

#[test]
fn a_title_of_100_characters_is_kept() {
    let argument = "a".repeat(94);
    let title = tool_title("Bash", Some(&argument));
    assert_eq!(title, format!("Bash: {argument}"));
    assert_eq!(title.chars().count(), 100);
}

#[test]
fn only_the_first_line_is_kept() {
    assert_eq!(
        tool_title("Bash", Some("cd src\ncargo test")),
        "Bash: cd src…"
    );
    assert_eq!(tool_title("Bash", Some("ls\n")), "Bash: ls");
}

#[test]
fn characters_are_counted_not_bytes() {
    let argument = "é".repeat(94);
    assert_eq!(
        tool_title("Read", Some(&argument)),
        format!("Read: {argument}")
    );
    let title = tool_title("Read", Some(&"é".repeat(95)));
    assert_eq!(title, format!("Read: {}…", "é".repeat(93)));
}

#[test]
fn a_skill_document_is_named_by_its_directory() {
    for (path, name) in [
        ("/d/agents/a/generations/g/skills/review/SKILL.md", "review"),
        (
            "/d/homes/h/skills/plugin_superpowers/skills/brainstorming/SKILL.md",
            "superpowers:brainstorming",
        ),
        (
            "/d/agents/a/generations/g/plugins/superpowers/skills/brainstorming/SKILL.md",
            "superpowers:brainstorming",
        ),
        ("/home/u/.agents/skills/kiwi-check/SKILL.md", "kiwi-check"),
        ("/d/homes//h/skills/review/SKILL.md", "review"),
        ("/d/homes/./h/skills/review/SKILL.md", "review"),
        (
            "/d/agents/a/generations/g/plugins/Not A Namespace/skills/review/SKILL.md",
            "review",
        ),
    ] {
        assert_eq!(DIRS.skill_document(path).as_deref(), Some(name), "{path}");
    }
}

#[test]
fn other_paths_name_no_skill() {
    for path in [
        ".claude/skills/review/SKILL.md",
        "/x/skills/review/README.md",
        "/x/skills/review/skill.md",
        "/x/docs/review/SKILL.md",
        "/x/skills/Not A Name/SKILL.md",
        "/x/skills/review/sub/SKILL.md",
        "/x/SKILL.md",
        "/x/skills/.system/skill-creator/SKILL.md",
    ] {
        assert_eq!(
            SkillDirs::new([(PathBuf::from("/x"), SkillDirOrigin::User)]).skill_document(path),
            None,
            "{path}"
        );
    }
}

#[test]
fn a_path_outside_the_skill_dirs_names_no_skill() {
    for path in [
        "/w/repo/.claude/skills/review/SKILL.md",
        "/d/homes/h/skills2/skills/review/SKILL.md",
        "/d/homes/h/skills/../../../w/skills/review/SKILL.md",
    ] {
        assert_eq!(DIRS.skill_document(path), None, "{path}");
    }
}

#[test]
fn below_finds_the_named_directory_among_the_path_s_directories() {
    let cache = home("plugins/cache");
    let dirs = SkillDirs::new([
        (
            PathBuf::from("/c/cache"),
            SkillDirOrigin::Role(cache.clone()),
        ),
        (PathBuf::from("/c/cache"), SkillDirOrigin::User),
        (PathBuf::from("/c/cache/m/p/1/skills"), SkillDirOrigin::User),
    ]);
    let below = |dir: &RoleRef, path| dirs.below(dir, path).map(Iterator::collect::<Vec<_>>);
    let path = "/c/cache/m/p/1/skills/a/SKILL.md";
    let rest = Some(vec!["m", "p", "1", "skills", "a", "SKILL.md"]);
    assert_eq!(below(&cache, path), rest);
    assert_eq!(below(&cache, "/c/cache//m/./p/1/skills/a/SKILL.md"), rest);
    assert_eq!(below(&home("skills"), path), None);
    assert_eq!(below(&cache, "/c/cachex/m/p/1/skills/a/SKILL.md"), None);
    assert_eq!(
        below(&cache, "/c/cache/../cache/m/p/1/skills/a/SKILL.md"),
        None
    );
}

/// The title of the shell script `command`'s read of skills below `/h/skills`, with its brace
/// lists expanded.
fn script_title(command: &str) -> Option<String> {
    command_skill_read(command, BraceLists::Expand, skill_document).map(|read| read.title)
}

/// The names of the skills the shell script `command` reads below `/h/skills`, with its brace
/// lists expanded, empty when it reads none.
fn script_names(command: &str) -> Vec<String> {
    command_skill_read(command, BraceLists::Expand, skill_document)
        .map_or_else(Vec::new, |read| read.names)
}

#[test]
fn a_command_names_the_skills_it_reads() {
    for (command, title) in [
        ("cat '/h/skills/my-review/SKILL.md'", "Skill: my-review"),
        ("cat /h/skills/a/SKILL.md; echo done", "Skill: a"),
        ("(cat /h/skills/a/SKILL.md)", "Skill: a"),
        ("cat 'oops /h/skills/a/SKILL.md", "Skill: a"),
        // An open quote anywhere sends the whole command to the whitespace reading, as Codex's
        // `tokenize_command` reads one, so the quoted path before it keeps its quotes.
        (
            "cat '/h/skills/a/SKILL.md' /h/skills/b/SKILL.md 'oops",
            "Skill: b",
        ),
    ] {
        assert_eq!(script_title(command).as_deref(), Some(title), "{command}");
    }
}

#[test]
fn a_path_is_matched_as_given() {
    assert_eq!(
        skill_read(["/h/skills/review/SKILL.md;"], skill_document),
        None
    );
}

#[test]
fn a_title_names_each_skill_once_in_order() {
    assert_eq!(
        skill_read(
            [
                "cat",
                "/h/skills/zeta/SKILL.md",
                "/h/skills/alpha/SKILL.md",
                "/h/skills/zeta/SKILL.md",
            ],
            skill_document,
        ),
        Some(SkillRead {
            title: "Skill: zeta, alpha".to_owned(),
            names: vec!["zeta".to_owned(), "alpha".to_owned()],
        })
    );
    assert_eq!(skill_read(["cat", "pandra.toml"], skill_document), None);
}

#[test]
fn a_long_command_cuts_its_title_and_keeps_every_name() {
    let paths: Vec<String> = (0..101)
        .map(|i| format!("/h/skills/skill-{i:04}/SKILL.md"))
        .collect();
    let command = format!("cat {}", paths.join(" "));

    let read =
        command_skill_read(&command, BraceLists::Expand, skill_document).expect("a read of skills");

    assert_eq!(
        read.title,
        "Skill: skill-0000, skill-0001, skill-0002, skill-0003, skill-0004, skill-0005, \
         skill-0006, skill-00…"
    );
    assert_eq!(read.names.len(), 101);
    assert_eq!(read.names.last().map(String::as_str), Some("skill-0100"));
}

/// A word of `bytes` bytes that names the skills `review` and `simplify` through a brace list,
/// padded by a third item that names no skill.
fn padded_list(bytes: usize) -> String {
    let (head, tail) = ("/h/skills/{review,simplify,", "}/SKILL.md");
    format!(
        "{head}{}{tail}",
        "x".repeat(bytes - head.len() - tail.len())
    )
}

/// A word whose brace list gives `count` words: the skill `first`, then names that are no
/// skill's.
fn wide_list(first: &str, count: usize) -> String {
    let others: Vec<String> = (1..count).map(|i| format!("X{i}")).collect();
    format!("/h/skills/{{{first},{}}}/SKILL.md", others.join(","))
}

#[test]
fn a_brace_list_reads_each_skill() {
    assert_eq!(
        script_title("cat /h/skills/{review,simplify}/SKILL.md").as_deref(),
        Some("Skill: review, simplify")
    );
    let plain = "/h/skills/plain/SKILL.md";
    let rows: [(&str, String, &[&str]); 9] = [
        (
            "a list",
            "cat /h/skills/{review,simplify}/SKILL.md".to_owned(),
            &["review", "simplify"],
        ),
        (
            "two lists, of which one leaves the skill directories",
            "cat /h/{skills,other}/{review,simplify}/SKILL.md".to_owned(),
            &["review", "simplify"],
        ),
        (
            "a quoted list",
            "cat '/h/skills/{review,simplify}/SKILL.md'".to_owned(),
            &["review", "simplify"],
        ),
        (
            "a nested list",
            "cat /h/skills/{review,{simplify,x}}/SKILL.md".to_owned(),
            &[],
        ),
        ("a range", "cat /h/skills/{a..c}/SKILL.md".to_owned(), &[]),
        (
            "a word of 4,096 bytes",
            format!("cat {}", padded_list(4096)),
            &["review", "simplify"],
        ),
        (
            "a word of 4,097 bytes",
            format!("cat {}", padded_list(4097)),
            &[],
        ),
        (
            "lists that give 256 words",
            format!(
                "cat {} {} {plain}",
                wide_list("review", 200),
                wide_list("simplify", 56)
            ),
            &["review", "simplify", "plain"],
        ),
        (
            "lists that would give 257 words",
            format!(
                "cat {} {} {plain}",
                wide_list("review", 200),
                wide_list("simplify", 57)
            ),
            &["plain"],
        ),
    ];
    for (name, command, names) in rows {
        assert_eq!(script_names(&command), names, "{name}");
    }
}

#[test]
fn a_command_read_as_written_keeps_its_lists() {
    assert_eq!(
        command_skill_read(
            "cat /h/skills/{review,simplify}/SKILL.md /h/skills/plain/SKILL.md",
            BraceLists::AsWritten,
            skill_document
        ),
        Some(SkillRead {
            title: "Skill: plain".to_owned(),
            names: vec!["plain".to_owned()],
        })
    );
}

#[test]
fn a_long_qualified_name_is_kept_whole() {
    let namespace = "n".repeat(48);
    let name = "s".repeat(48);

    let read = skill_read(
        [format!(
            "/h/skills/plugin_{namespace}/skills/{name}/SKILL.md"
        )],
        skill_document,
    )
    .expect("a read of a skill");

    assert_eq!(read.title.chars().count(), 100);
    assert!(read.title.ends_with('…'), "{}", read.title);
    assert_eq!(read.names, [format!("{namespace}:{name}")]);
}

/// A command with an open quote after enough skill paths to fill the title is read by its
/// whitespace as a whole, as Codex's `tokenize_command` reads it, so the quoted first path keeps
/// its quotes and names no skill, and the title starts at the second.
#[test]
fn an_open_quote_past_a_full_title_reads_the_whole_command_by_whitespace() {
    let paths: Vec<String> = (1..20)
        .map(|i| format!("/h/skills/skill-{i:04}/SKILL.md"))
        .collect();
    let command = format!(
        "cat '/h/skills/skill-0000/SKILL.md' {} 'unterminated",
        paths.join(" ")
    );

    let read =
        command_skill_read(&command, BraceLists::Expand, skill_document).expect("a read of skills");

    assert_eq!(
        read.title,
        "Skill: skill-0001, skill-0002, skill-0003, skill-0004, skill-0005, skill-0006, \
         skill-0007, skill-00…"
    );
    assert_eq!(read.names.first().map(String::as_str), Some("skill-0001"));
}

/// A title that its names fill to exactly 100 characters is still cut when another name follows,
/// so it ends with `…` rather than looking whole.
#[test]
fn a_title_filled_by_its_names_is_cut_when_another_follows() {
    let (first, second) = ("a".repeat(45), "b".repeat(46));
    let read = skill_read(
        [
            format!("/h/skills/{first}/SKILL.md"),
            format!("/h/skills/{second}/SKILL.md"),
            "/h/skills/c/SKILL.md".to_owned(),
        ],
        skill_document,
    )
    .expect("a read of skills");

    assert_eq!(read.title, format!("Skill: {first}, {}…", "b".repeat(45)));
}

/// Braces around no `,` before a list stay in the word as written, so a skill directory whose
/// path holds them is still matched.
#[test]
fn braces_around_no_comma_stay_in_a_word_with_a_list() {
    let dirs = SkillDirs::new([(PathBuf::from("/h/{x}/skills"), SkillDirOrigin::User)]);

    let read = command_skill_read(
        "cat /h/{x}/skills/{review,simplify}/SKILL.md",
        BraceLists::Expand,
        |path| dirs.skill_document(path),
    );

    assert_eq!(
        read.map(|read| read.names),
        Some(vec!["review".to_owned(), "simplify".to_owned()])
    );
}
