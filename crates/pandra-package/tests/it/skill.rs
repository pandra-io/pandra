//! Skill front matter as harness preparation and approval read it: the pre-approved tools, the hook
//! events, and the removal of `hooks`.

use std::fmt::Write as _;

use pandra_package::{
    SkillError, front_matter_has_key, front_matter_string, skill_front_matter, skill_name,
    strip_hooks,
};

#[test]
fn strip_hooks_removes_the_root_entry_and_nothing_else() {
    let rows: [(&str, &str, Option<&str>); 6] = [
        (
            "block value with a key after it",
            "---\nname: a\ndescription: d\nhooks:\n  PreToolUse:\n    - command: x\nallowed-tools: Bash\n---\nbody\n",
            Some("---\nname: a\ndescription: d\nallowed-tools: Bash\n---\nbody\n"),
        ),
        (
            "quoted key",
            "---\nname: a\ndescription: d\n\"hooks\": {}\n---\n",
            Some("---\nname: a\ndescription: d\n---\n"),
        ),
        (
            "tagged key",
            "---\nname: a\ndescription: d\n!!str hooks: {}\n---\n",
            Some("---\nname: a\ndescription: d\n---\n"),
        ),
        (
            "CRLF line ends",
            "---\r\nname: a\r\nhooks: {}\r\ndescription: d\r\n---\r\nbody\r\n",
            Some("---\r\nname: a\r\ndescription: d\r\n---\r\nbody\r\n"),
        ),
        (
            "an anchor inside hooks does not change the anchors after it",
            "---\nname: a\ndescription: d\nhooks: &h {}\nx: &y 1\nz: *y\n---\n",
            Some("---\nname: a\ndescription: d\nx: &y 1\nz: *y\n---\n"),
        ),
        ("no hooks", "---\nname: a\ndescription: d\n---\n", None),
    ];
    for (name, skill_md, want) in rows {
        let got =
            strip_hooks(skill_md.as_bytes()).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            got.as_deref()
                .map(|bytes| std::str::from_utf8(bytes).expect("UTF-8")),
            want,
            "{name}"
        );
    }
}

#[test]
fn strip_hooks_fails_closed_on_yaml_it_cannot_edit_safely() {
    for (name, skill_md) in [
        (
            "flow root",
            "---\n{name: a, description: d, hooks: {}}\n---\n",
        ),
        (
            "merge key",
            "---\nname: a\ndescription: d\nbase: &base {hooks: {}}\n<<: *base\n---\n",
        ),
        (
            "alias key",
            "---\nname: a\ndescription: d\nx: &k hooks\n*k : {}\n---\n",
        ),
        (
            "hooks twice",
            "---\nname: a\ndescription: d\nhooks: {}\nhooks: {}\n---\n",
        ),
        (
            "another key refers to an anchor inside hooks",
            "---\nname: a\ndescription: d\nhooks: &h {Stop: []}\nx: *h\n---\n",
        ),
    ] {
        match strip_hooks(skill_md.as_bytes()) {
            Err(SkillError::HooksNotRemovable { .. }) => {}
            other => panic!("{name}: {other:?}"),
        }
    }
}

/// A `SKILL.md` named `review` with the given extra front matter lines.
fn skill_md(extra: &str) -> String {
    format!("---\nname: review\ndescription: d\n{extra}---\nbody\n")
}

#[test]
fn front_matter_lists_pre_approved_tools_and_hook_events() {
    let rows: [(&str, &[&str], &[&str]); 8] = [
        (
            "allowed-tools: Read, Grep, Bash(git diff:*)\n",
            &["Read", "Grep", "Bash(git diff:*)"],
            &[],
        ),
        (
            "allowed-tools: Bash(a, b), Read\n",
            &["Bash(a, b)", "Read"],
            &[],
        ),
        (
            "allowed-tools: Bash(git add *) Bash(git commit *)\n",
            &["Bash(git add *)", "Bash(git commit *)"],
            &[],
        ),
        ("allowed-tools: [Bash, Read]\n", &["Bash", "Read"], &[]),
        ("allowed-tools: ~\n", &[], &[]),
        ("", &[], &[]),
        (
            "hooks:\n  PreToolUse:\n    - command: x\n  Stop: []\n",
            &[],
            &["PreToolUse", "Stop"],
        ),
        ("hooks: ~\n", &[], &[]),
    ];
    for (extra, tools, events) in rows {
        let fields = skill_front_matter(skill_md(extra).as_bytes())
            .unwrap_or_else(|error| panic!("{extra:?}: {error}"));
        assert_eq!(fields.name().as_str(), "review", "{extra:?}");
        assert_eq!(fields.allowed_tools(), tools, "{extra:?}");
        assert_eq!(fields.hook_events(), events, "{extra:?}");
    }
}

/// Front matter lines, and the check the error of [`skill_front_matter`] must pass.
type Malformed<'a> = (&'a str, fn(&SkillError) -> bool);

#[test]
fn malformed_tools_and_hooks_fail_only_the_front_matter_reading() {
    let rows: [Malformed<'_>; 3] = [
        ("allowed-tools: 5\n", |error| {
            matches!(error, SkillError::AllowedTools { .. })
        }),
        ("allowed-tools: [Bash, 5]\n", |error| {
            matches!(error, SkillError::AllowedTools { .. })
        }),
        ("hooks: 5\n", |error| {
            matches!(error, SkillError::Hooks { .. })
        }),
    ];
    for (extra, expected) in rows {
        let skill_md = skill_md(extra);
        let error = skill_front_matter(skill_md.as_bytes()).expect_err(extra);
        assert!(expected(&error), "{extra:?}: {error:?}");
        // Package validity does not change: the skill's name still reads.
        let name = skill_name(skill_md.as_bytes()).expect("the name still reads");
        assert_eq!(name.as_str(), "review", "{extra:?}");
    }
}

/// A package can list any number of hook events, so repeats are found in linear time: listing
/// 10,000 distinct ones reads them all in order at once, and one repeat at the end is refused.
#[test]
fn many_hook_events_read_in_linear_time() {
    const EVENTS: usize = 10_000;
    let names: Vec<String> = (0..EVENTS).map(|i| format!("E{i:06}")).collect();
    let mut hooks = String::from("hooks:\n");
    for name in &names {
        writeln!(hooks, "  {name}: []").expect("writing to a string");
    }
    let fields = skill_front_matter(skill_md(&hooks).as_bytes()).expect("distinct events read");
    assert_eq!(fields.hook_events(), names.as_slice());

    hooks.push_str("  E000000: []\n");
    let error = skill_front_matter(skill_md(&hooks).as_bytes()).expect_err("a repeat");
    assert!(matches!(error, SkillError::Hooks { .. }), "{error:?}");
}

#[test]
fn front_matter_has_key_reads_only_the_front_matter_s_keys() {
    let rows = [
        ("a block key", "---\npaths:\n  - a\n---\nbody\n", true),
        ("a flow mapping", "---\n{paths: [a]}\n---\nbody\n", true),
        ("another key", "---\npath: a\n---\nbody\n", false),
        ("a body line", "---\ndescription: x\n---\npaths: x\n", false),
        ("no front matter", "paths: x\n", false),
        (
            "front matter that cannot be read",
            "---\npaths: [a\n---\nbody\n",
            false,
        ),
    ];
    for (case, text, expected) in rows {
        assert_eq!(front_matter_has_key(text, "paths"), expected, "{case}");
    }
}

#[test]
fn front_matter_string_reads_a_top_level_string() {
    let rows = [
        (
            "a plain string",
            "---\ntrigger: always_on\n---\nbody\n",
            Some("always_on"),
        ),
        (
            "a quoted string",
            "---\ntrigger: \"always_on\"\n---\n",
            Some("always_on"),
        ),
        (
            "the second key",
            "---\nname: x\ntrigger: manual\n---\n",
            Some("manual"),
        ),
        ("a number", "---\ntrigger: 1\n---\n", None),
        ("a list", "---\ntrigger: [always_on]\n---\n", None),
        ("another key", "---\ntriggers: always_on\n---\n", None),
        (
            "a body line",
            "---\nname: x\n---\ntrigger: always_on\n",
            None,
        ),
        ("no front matter", "trigger: always_on\n", None),
    ];
    for (case, text, expected) in rows {
        assert_eq!(
            front_matter_string(text, "trigger").as_deref(),
            expected,
            "{case}"
        );
    }
}

/// A crafted front matter: one 512 KiB key (explicit, since YAML caps an implicit key at 1024
/// characters) above 50,000 entries, the last of them `paths`. A reader that copied a key into
/// every entry would do work that grows faster than the file.
#[test]
fn front_matter_has_key_reads_a_crafted_front_matter_in_linear_time() {
    let mut text = format!("---\n? {}\n: x\n", "k".repeat(512 * 1024));
    for index in 0..50_000 {
        writeln!(text, "e{index}: x").expect("writing to a string");
    }
    text.push_str("paths: x\n---\nbody\n");
    assert!(front_matter_has_key(&text, "paths"));
}
