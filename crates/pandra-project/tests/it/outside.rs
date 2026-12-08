//! The references of a skill's Markdown to files outside the skill's directory.

use std::fmt::Write as _;

use pandra_package::{FileMode, PackagePath, Tree};
use pandra_project::outside_references;

/// The `(file, line, target)` of each reference in a skill whose files are `files`.
fn found(files: &[(&str, &str)]) -> Vec<(String, u32, String)> {
    let mut tree = Tree::new();
    for (path, content) in files {
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, content.as_bytes().to_vec(), FileMode::Regular)
            .expect("a free path");
    }
    outside_references(&tree)
        .listed
        .into_iter()
        .map(|reference| (reference.file, reference.line, reference.target))
        .collect()
}

/// A skill whose only file is a `SKILL.md` holding `text`.
fn skill_md(text: &str) -> Tree {
    let mut tree = Tree::new();
    let path = PackagePath::try_new("SKILL.md").expect("a package path");
    tree.insert_file(path, text.as_bytes().to_vec(), FileMode::Regular)
        .expect("a free path");
    tree
}

/// How many references a `SKILL.md` that holds `text` has, listed or counted.
fn count(text: &str) -> usize {
    let found = outside_references(&skill_md(text));
    found.listed.len() + usize::try_from(found.more).expect("a count")
}

/// The references of a `SKILL.md` that holds `text`, by line and target.
fn in_skill_md(text: &str) -> Vec<(u32, String)> {
    found(&[("SKILL.md", text)])
        .into_iter()
        .map(|(_, line, target)| (line, target))
        .collect()
}

fn at(line: u32, target: &str) -> (u32, String) {
    (line, target.to_owned())
}

#[test]
fn links_images_and_reference_definitions_that_leave_the_skill_are_found() {
    let text = "\
See [scope](../../../docs/README.md#scope) and ![logo](../logo.png \"Logo\").
  [guide]: ../guide.md
Nested [x](../a_(b).md), angled [y](<../with space.md>).
A colon after a path is no scheme: [z](../a:b.md).
";

    assert_eq!(
        in_skill_md(text),
        [
            at(1, "../../../docs/README.md#scope"),
            at(1, "../logo.png"),
            at(2, "../guide.md"),
            at(3, "../a_(b).md"),
            at(3, "../with space.md"),
            at(4, "../a:b.md"),
        ]
    );
}

#[test]
fn targets_inside_the_skill_urls_fragments_and_plain_paths_are_not_found() {
    let text = "\
[ref](references/api.md) [web](https://example.com/../x) [proto](//example.com/../x)
[mail](mailto:someone@example.com) [here](#usage) [query](?x=../y)
Read `../docs/glossary.md`, and docs/README.md from the repository root.
";

    assert_eq!(found(&[("SKILL.md", text)]), []);
}

#[test]
fn a_relative_target_resolves_against_the_directory_of_its_file() {
    let files = [
        ("references/up-one.md", "[a](../SKILL.md)"),
        ("references/up-two.md", "[a](../../x.md)"),
        ("SKILL.md", "[a](references/../../x.md)"),
    ];

    assert_eq!(
        found(&files),
        [
            ("SKILL.md".to_owned(), 1, "references/../../x.md".to_owned()),
            (
                "references/up-two.md".to_owned(),
                1,
                "../../x.md".to_owned()
            ),
        ]
    );
}

#[test]
fn an_absolute_path_is_outside() {
    assert_eq!(
        in_skill_md("[notes](/etc/notes.md)"),
        [at(1, "/etc/notes.md")]
    );
}

#[test]
fn only_markdown_files_are_read() {
    let files = [
        (
            "scripts/run.sh",
            "# see [x](../../x.md) and ${CLAUDE_PLUGIN_ROOT}/y",
        ),
        ("notes.txt", "[x](../x.md)"),
    ];

    assert_eq!(found(&files), []);
}

#[test]
fn fenced_code_blocks_and_code_spans_are_skipped() {
    let text = "\
```markdown
[a](../in-backticks.md)
```
~~~~
[b](../in-tildes.md)
```
a shorter or other fence does not close it
~~~~
`[c](../in-span.md)` and ``[d](`../x`)`` but [e](../after.md)
```` not a fence ` because its info string has a backtick, so [f](../f.md) counts
";

    assert_eq!(in_skill_md(text), [at(9, "../after.md"), at(10, "../f.md")]);
}

#[test]
fn a_link_between_two_code_spans_is_found() {
    assert_eq!(in_skill_md("`a` [x](../x.md) `b`"), [at(1, "../x.md")]);
}

#[test]
fn an_unclosed_backtick_starts_no_code_span() {
    assert_eq!(
        in_skill_md("A `` alone, then [x](../x.md), `[y](../in-span.md)`"),
        [at(1, "../x.md")]
    );
}

#[test]
fn plugin_root_references_are_found_in_code_too() {
    let text = "\
Run `${CLAUDE_PLUGIN_ROOT}/scripts/check.sh`, or ${CLAUDE_PLUGIN_ROOT}/scripts/fix.sh.
```
${PLUGIN_ROOT}/x ${PLUGIN_ROOT}/y
```
";

    assert_eq!(
        in_skill_md(text),
        [
            at(1, "${CLAUDE_PLUGIN_ROOT}/scripts/check.sh"),
            at(1, "${CLAUDE_PLUGIN_ROOT}/scripts/fix.sh"),
            at(3, "${PLUGIN_ROOT}/x"),
            at(3, "${PLUGIN_ROOT}/y"),
        ]
    );
}

#[test]
fn angle_destinations_and_non_ascii_targets_are_read_whole() {
    let text = "\
[文書](<参考 資料.md>) [é](<../é>) [ü](../ü.md)
[ref]: <../参考.md>
";

    assert_eq!(
        in_skill_md(text),
        [at(1, "../é"), at(1, "../ü.md"), at(2, "../参考.md")]
    );
}

#[test]
fn an_angle_destination_that_holds_a_code_span_is_no_link() {
    // Found by a property test: the code span's text was reported.
    assert_eq!(in_skill_md("[a](<../`[`>"), []);
}

#[test]
fn a_backslash_does_not_carry_a_destination_into_a_code_span() {
    // Found by a property test at seed 9909.
    assert_eq!(in_skill_md("[x]: ../\\```~~~```["), [at(1, "../\\")]);
}

#[test]
fn an_escaped_bracket_ends_no_link_text() {
    assert_eq!(
        in_skill_md("[a\\](../escaped.md) but \\\\[b](../after-a-backslash.md)"),
        [at(1, "../after-a-backslash.md")]
    );
}

#[test]
fn link_text_opens_with_an_unescaped_bracket() {
    assert_eq!(
        in_skill_md("example](../plain.md), \\[x](../escaped.md), and [notes](../notes.md)"),
        [at(1, "../notes.md")]
    );
}

#[test]
fn brackets_inside_link_text_are_balanced() {
    assert_eq!(
        in_skill_md("[the [RFC] notes](../rfc.md)"),
        [at(1, "../rfc.md")]
    );
}

#[test]
fn a_reference_label_holds_escaped_brackets_as_text() {
    let text = "\
[id\\]: ../escaped-closer.md

[id\\[]: ../escaped-opener.md
";

    assert_eq!(in_skill_md(text), [at(3, "../escaped-opener.md")]);
}

#[test]
fn link_text_wraps_onto_the_next_line_of_its_paragraph_only() {
    let text = "\
See [the style
guide](../style.md).
[unclosed

example](../plain.md)
[unclosed
```
code
```
example](../fenced.md)
";

    assert_eq!(in_skill_md(text), [at(2, "../style.md")]);
}

#[test]
fn a_heading_list_item_or_quote_ends_the_link_text_open_before_it() {
    let text = "\
## Options [beta
see](../after-heading.md)

- [a
- b](../next-item.md)

[a
1. b](../ordered-item.md)

[a
> b](../quote.md)

[a
***
b](../after-break.md)

- [a wrapped
  label](../item.md)
";

    assert_eq!(in_skill_md(text), [at(18, "../item.md")]);
}

#[test]
fn a_code_span_that_wraps_holds_its_brackets() {
    let text = "\
Use `[example
](../ghost.md)` as text.
";

    assert_eq!(in_skill_md(text), []);
}

#[test]
fn past_the_limit_references_are_counted_not_kept() {
    let mut text = String::new();
    for n in 1..=21 {
        let _ = writeln!(text, "[{n}](../{n}.md)");
    }

    let found = outside_references(&skill_md(&text));

    assert_eq!(found.listed.len(), 20);
    assert_eq!(found.listed[19].target, "../20.md");
    assert_eq!(found.more, 1);
}

#[test]
fn a_long_line_of_openers_that_never_close_is_read_in_linear_time() {
    // A scanner that looked for an opener's end from every opener would run on each past the
    // minute after which nextest stops a test.
    let mut backticks = String::new();
    for length in (1..=4096).rev() {
        backticks.push_str(&"`".repeat(length));
        backticks.push(' ');
    }
    let root = "${PLUGIN_ROOT}";
    for (name, line, expected) in [
        (
            "one destination that runs to the end of the line",
            "[](".repeat(1 << 18),
            0,
        ),
        (
            "angle destinations that no `>` closes",
            "[](<".repeat(1 << 20),
            0,
        ),
        ("openers that no `]` closes", "[".repeat(4 << 20), 0),
        ("backtick runs, each longer than any after it", backticks, 0),
        (
            "root references, each up to the next",
            root.repeat(1 << 16),
            1 << 16,
        ),
    ] {
        assert_eq!(count(&line), expected, "{name}");
    }
}
