//! Plugin skills in a run: their commands, a local plugin directory, and several skills without a terminal.

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, add};
use pandra_protocol::{ComponentKind, ErrorCode};

use super::{SKILL_A, commit_plugin, define_on_base, definition, plugin_request, tag, write_files};

/// `pandra add --git <url> --path plugins/demo --tag plugin-v1 [--skill <name>]...`
fn skill_request(fixture: &Fixture, skills: &[&str]) -> AddRequest {
    AddRequest {
        kind: ComponentKind::Skill,
        skills: skills.iter().map(|name| (*name).to_owned()).collect(),
        ..plugin_request(fixture, tag("plugin-v1"), &[])
    }
}

fn write_local_plugin(fixture: &Fixture, name: &str, skill: &str) {
    let manifest = format!(r#"{{"name":"{name}"}}"#);
    let skill_md = format!("---\nname: {skill}\ndescription: S.\n---\nS\n");
    write_files(
        &fixture.project().join("p"),
        &[
            (".claude-plugin/plugin.json", manifest.as_str()),
            (&format!("skills/{skill}/SKILL.md"), skill_md.as_str()),
        ],
    );
}

#[tokio::test]
async fn skills_from_a_plugin_end_with_its_command() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");

    let document = add(
        &fixture.context(NetworkMode::Online),
        skill_request(&fixture, &["b"]),
    )
    .await
    .expect("added");

    let toml = definition(&fixture);
    assert!(toml.contains("\n[skills.b]\n"), "{toml}");
    assert!(!toml.contains("[plugins."), "{toml}");
    assert_eq!(
        document.plugin_command.as_deref(),
        Some(
            format!(
                "pandra add --plugin --git {} --path plugins/demo --tag plugin-v1",
                fixture.git_url()
            )
            .as_str()
        )
    );
}

#[tokio::test]
async fn plugin_command_after_adding_a_skill() {
    struct Row {
        label: &'static str,
        skill: &'static str,
        setup: fn(&Fixture),
        shows_command: bool,
    }
    let rows = [
        Row {
            // `pandra remove b`, the command's first step, would also select this plugin.
            label: "a plugin table with the skill's key hides the command",
            skill: "b",
            setup: |fixture| {
                write_local_plugin(fixture, "b", "c");
                fixture.define("\n[plugins.b]\npath = \"p\"\n");
            },
            shows_command: false,
        },
        Row {
            // `pandra remove a` would bring the base's `a` back, and the plugin's would clash with it.
            label: "a skill the base has hides the command",
            skill: "a",
            setup: |fixture| {
                define_on_base(
                    fixture,
                    &[("skills/a/SKILL.md", SKILL_A)],
                    "\n[skills.a]\npath = \"skills/a\"\n",
                );
            },
            shows_command: false,
        },
        Row {
            // The project's `[plugins.tools]` replaces the base's `tools:a`, so `pandra remove a`
            // does not bring it back, and the command is shown.
            label: "a base skill replaced by a plugin table keeps the command",
            skill: "a",
            setup: |fixture| {
                define_on_base(
                    fixture,
                    &[("tools/skills/a/SKILL.md", SKILL_A)],
                    "\n[plugins.tools]\npath = \"tools\"\n",
                );
                write_files(
                    &fixture.project().join("tools"),
                    &[(
                        "skills/z/SKILL.md",
                        "---\nname: z\ndescription: Z.\n---\nZ\n",
                    )],
                );
                let toml = definition(fixture);
                std::fs::write(
                    fixture.project().join("pandra.toml"),
                    format!("{toml}\n[plugins.tools]\npath = \"tools\"\n"),
                )
                .expect("write pandra.toml");
            },
            shows_command: true,
        },
        Row {
            // The table may be the plugin's own, whose list `pandra add --plugin` would keep.
            label: "a skill another table leaves out hides the command",
            skill: "b",
            setup: |fixture| {
                write_local_plugin(fixture, "x", "b");
                fixture.define("\n[plugins.x]\npath = \"p\"\nskills = []\n");
            },
            shows_command: false,
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        commit_plugin(&fixture);
        (row.setup)(&fixture);

        let document = add(
            &fixture.context(NetworkMode::Online),
            skill_request(&fixture, &[row.skill]),
        )
        .await
        .unwrap_or_else(|error| panic!("{}: {error}", row.label));

        let toml = definition(&fixture);
        assert!(
            toml.contains(&format!("\n[skills.{}]\n", row.skill)),
            "{}: {toml}",
            row.label
        );
        assert!(!toml.contains("[plugins.demo]"), "{}: {toml}", row.label);
        let expected = row.shows_command.then(|| {
            format!(
                "pandra add --plugin --git {} --path plugins/demo --tag plugin-v1",
                fixture.git_url()
            )
        });
        assert_eq!(document.plugin_command, expected, "{}", row.label);
    }
}

#[tokio::test]
async fn a_skill_path_gives_no_plugin_command() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let request = AddRequest {
        source: AddSource::Git {
            url: fixture.git_url(),
            path: Some("plugins/demo/skills/b".to_owned()),
            git_ref: Some(tag("plugin-v1")),
        },
        ..skill_request(&fixture, &[])
    };

    let document = add(&fixture.context(NetworkMode::Online), request)
        .await
        .expect("added");

    assert!(definition(&fixture).contains("\n[skills.b]\n"));
    assert_eq!(document.plugin_command, None);
}

#[tokio::test]
async fn a_local_plugin_directory_is_noticed() {
    let fixture = Fixture::new();
    write_files(
        &fixture.project().join("p"),
        &[
            // No `skills` directory: only the manifest on disk marks the plugin.
            (
                ".claude-plugin/plugin.json",
                r#"{"name":"demo","skills":"./tools"}"#,
            ),
            ("tools/a/SKILL.md", SKILL_A),
        ],
    );
    fixture.define("");
    let request = AddRequest {
        source: AddSource::Input {
            text: "./p".to_owned(),
            path: None,
            git_ref: None,
        },
        kind: ComponentKind::Skill,
        skills: vec!["a".to_owned()],
        exclude_skills: Vec::new(),
        no_hooks: false,
    };

    let document = add(&fixture.context(NetworkMode::Online), request)
        .await
        .expect("added");

    assert_eq!(
        document.plugin_command.as_deref(),
        Some("pandra add --plugin ./p")
    );
}

#[tokio::test]
async fn several_skills_without_a_terminal_still_fail() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");

    let error = add(
        &fixture.context(NetworkMode::Online),
        skill_request(&fixture, &[]),
    )
    .await
    .expect_err("ambiguous");

    assert_eq!(error.code(), ErrorCode::SkillAmbiguous);
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}
