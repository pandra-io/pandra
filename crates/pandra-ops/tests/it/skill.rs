//! `pandra skill --harness`: the skill written where each harness reads the user's skills, and
//! refused in a nested invocation, which may still write where it names with `--dir`.

use std::fs;
use std::path::Path;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{SKILL_MD, install_skill, write_skill};
use pandra_protocol::{ErrorCode, HarnessKind};
use pandra_test_support::{TempDir, hermetic_env};

#[test]
fn install_skill_writes_where_each_harness_reads_skills() {
    let rows = [
        (
            HarnessKind::ClaudeCode,
            vec![("CLAUDE_CONFIG_DIR", "claude-config")],
            "claude-config/skills/pandra",
        ),
        (HarnessKind::Codex, vec![], "home/.agents/skills/pandra"),
        (HarnessKind::Pi, vec![], "home/.agents/skills/pandra"),
    ];
    for (harness, extra, expected) in rows {
        let temp = TempDir::new();
        let root = temp.path();
        let mut builder = ContextBuilder::new(root).vars(hermetic_env(root));
        for (name, below_root) in extra {
            builder = builder.var(name, root.join(below_root));
        }
        let cx = builder.build().expect("HOME is set");

        let document = install_skill(&cx, harness).expect("installs");

        let expected = root.join(expected);
        assert_eq!(Path::new(&document.directory), expected, "{harness:?}");
        let written = fs::read_to_string(expected.join("SKILL.md")).expect("SKILL.md");
        assert_eq!(written, SKILL_MD, "{harness:?}");
    }
}

#[test]
fn a_nested_invocation_refuses_harness_but_not_dir() {
    let temp = TempDir::new();
    let root = temp.path();
    let cx = ContextBuilder::new(root)
        .vars(hermetic_env(root))
        .var("PANDRA_RUN_ID", "0123456789abcdef0123456789abcdef")
        .var("CLAUDE_CONFIG_DIR", root.join("claude-config"))
        .build()
        .expect("HOME is set");

    let error = install_skill(&cx, HarnessKind::ClaudeCode).expect_err("nested");
    assert_eq!(error.code(), ErrorCode::NestedRefused);
    assert!(!root.join("claude-config").exists());

    write_skill(&cx, &root.join("chosen")).expect("--dir writes in a nested invocation");
    assert!(root.join("chosen/pandra/SKILL.md").is_file());
}
