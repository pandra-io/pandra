//! Black-box tests of `pandra init` and `pandra build -o`: rendering, JSON documents, errors, and
//! the global options they read.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use pandra_package::{Limits, read_package_file};
use serde_json::Value;

use crate::common;

use common::{Sandbox, assert_valid, json, printed_step, text};

#[test]
fn init_then_build_writes_a_package() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("My_Agent");

    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "init prints its result on stderr");
    assert_eq!(
        text(&out.stderr),
        "Created pandra.toml for agent my-agent (name derived from the directory name; use --name to choose another)\n"
    );

    let out = sandbox.pandra(&dir, ["build", "-o", "r.agent.tar"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let digest = stdout
        .strip_prefix("Wrote my-agent 0.1.0\n  File:    r.agent.tar\n  Digest:  ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("unexpected result line: {stdout:?}"));
    let bytes = fs::read(dir.join("r.agent.tar")).expect("read the package file");
    let read = read_package_file(&bytes, &Limits::default()).expect("a valid package file");
    assert_eq!(read.artifact.digest().to_string(), digest);
}

#[test]
fn json_documents_match_their_schemas() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    for (args, schema_name) in [
        (&["init", "--json"][..], "init.schema.json"),
        (&["build", "-o", "x", "--json"][..], "build.schema.json"),
    ] {
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}: {}", text(&out.stderr));
        let document = json(&out);
        assert_valid(schema_name, &document);
    }
}

#[test]
fn project_errors_are_typed_documents() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("empty");
    let out = sandbox.pandra(&dir, ["build", "-o", "x", "--json"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    assert_eq!(document["error"]["code"], "project_not_found");
    assert_eq!(
        document["error"]["remediation"][0]["command"],
        "pandra init"
    );

    // The same failure for people: the message, then the command that fixes it.
    let out = sandbox.pandra(&dir, ["build", "-o", "x"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"");
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("error: no pandra.toml in ")
            && stderr.ends_with(
                "\n  To create an agent project in the current directory:\n    pandra init\n"
            ),
        "{stderr}"
    );
}

#[test]
fn invalid_definition_lists_every_problem() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    fs::write(
        dir.join("pandra.toml"),
        "name = \"agent\"\ndescripton = \"x\"\nlicnese = \"MIT\"\n\n[[instructions]]\ntext = \"Be brief.\"\n",
    )
    .expect("write pandra.toml");

    let out = sandbox.pandra(&dir, ["build", "-o", "x"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    for line in [
        "\n  pandra.toml:2:1: unknown key `descripton`; did you mean `description`?\n",
        "\n  pandra.toml:3:1: unknown key `licnese`; did you mean `license`?\n",
    ] {
        assert!(stderr.contains(line), "{line:?} missing from:\n{stderr}");
    }

    let out = sandbox.pandra(&dir, ["build", "-o", "x", "--json"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let document = json(&out);
    assert_eq!(document["error"]["code"], "project_invalid");
    let codes: Vec<&Value> = document["error"]["issues"]
        .as_array()
        .expect("issues is an array")
        .iter()
        .map(|issue| &issue["code"])
        .collect();
    assert_eq!(codes, ["key_unknown", "key_unknown"], "{document}");
}

#[test]
fn untrusted_names_are_escaped_in_human_output() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init", "--name", "agent"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let name = "LICENSE\u{1b}[31m";
    fs::write(dir.join(name), "MIT\n").expect("write the license file");

    let out = sandbox.pandra(&dir, ["build", "-o", "x"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with(r"warning: left out the license file LICENSE\u{1b}[31m: ")
            && !stderr.contains('\u{1b}'),
        "{stderr:?}"
    );

    let out = sandbox.pandra(&dir, ["build", "-o", "x", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let document = json(&out);
    let path = document["warnings"][0]["details"]["path"]
        .as_str()
        .expect("the warning names the file");
    assert_eq!(
        Path::new(path).file_name(),
        Some(OsStr::new(name)),
        "{document}"
    );
}

#[test]
fn json_is_detected_after_option_values() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");

    // `--json` is the value of `--name` here, so the error is for people.
    let out = sandbox.pandra(&dir, ["init", "--name", "--json"], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("must be 1 to 64 characters from [a-z0-9-]"),
        "the error shows the grammar: {stderr}"
    );

    let out = sandbox.pandra(&dir, ["--json", "init", "--name"], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "usage_error");
    assert!(!dir.join("pandra.toml").exists());
}

#[test]
fn standard_output_is_not_a_package_file() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["build", "-o", "-", "--json"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let message = json(&out)["error"]["message"].clone();
    assert!(
        message
            .as_str()
            .is_some_and(|message| message.contains("standard output is not supported")),
        "{message}"
    );
}

#[test]
fn boolean_environment_variables_are_checked() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    for name in [
        "PANDRA_NO_INTERACTIVE",
        "PANDRA_NO_PROGRESS",
        "PANDRA_OFFLINE",
    ] {
        let out = sandbox.pandra(&dir, ["init"], &[(name, "maybe")]);
        assert_eq!(out.status.code(), Some(2), "{name}");
        let stderr = text(&out.stderr);
        assert!(
            stderr.starts_with(&format!("error: {name}=maybe: ")),
            "{name}: {stderr}"
        );
        assert!(!dir.join("pandra.toml").exists(), "{name}");
    }
    // An entry point that never asks checks the variable too.
    let out = sandbox.pandra(
        &dir,
        ["run", ".", "--acp"],
        &[("PANDRA_NO_INTERACTIVE", "maybe")],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).starts_with("error: PANDRA_NO_INTERACTIVE=maybe: "),
        "{}",
        text(&out.stderr)
    );
}

/// clap lets an option through whose `requires` names an argument that conflicts with one given,
/// so each option of one source form is refused beside another form rather than dropped.
#[test]
fn an_option_of_another_source_form_is_refused() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let init = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(init.status.code(), Some(0), "{}", text(&init.stderr));
    let before = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    let rows: [(&str, &[&str]); 7] = [
        (
            "--rev with --url",
            &["--url", "https://example.com/a.tar.gz", "--rev", "a"],
        ),
        ("--tag with --mcp", &["--mcp", "npm:server", "--tag", "v1"]),
        (
            "--branch with --url",
            &["--url", "https://example.com/a.tar.gz", "--branch", "main"],
        ),
        (
            "--sha256 with SOURCE",
            &["https://example.com/a.tar.gz", "--sha256", "ab"],
        ),
        ("--name with SOURCE", &["./skills", "--name", "server"]),
        (
            "--method with --git",
            &["--git", "https://example.com/a.git", "--method", "npm"],
        ),
        (
            "--exclude-skill with --skill",
            &["./skills", "--skill", "a", "--exclude-skill", "b"],
        ),
    ];

    for (case, args) in rows {
        let out = sandbox.pandra(&dir, ["add"].iter().chain(args), &[]);
        assert_eq!(out.status.code(), Some(2), "{case}: {}", text(&out.stderr));
        assert!(
            text(&out.stderr).contains("cannot be used with"),
            "{case}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml"),
        before
    );
}

#[test]
fn a_source_given_to_skill_shows_the_command() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let source = "https://github.com/acme/skills/";

    let out = sandbox.pandra(&dir, ["add", "--skill", source], &[]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "error: --skill names a skill inside SOURCE, and SOURCE is missing\n  Skills are the default kind, so the source is given without --skill:\n    pandra add {source}\n"
        )),
        "the error shows the command: {stderr}"
    );

    // A source that holds an escape character is shown as a terminal reads it back.
    let out = sandbox.pandra(&dir, ["add", "--skill", "https://a.test/s\u{1b}[2J"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = text(&out.stderr);
    assert!(
        !stderr.contains('\u{1b}') && stderr.contains(r"pandra add 'https://a.test/s'$'\x1b''[2J'"),
        "{stderr:?}"
    );

    // A skill's name may be what the author meant, so only the missing SOURCE is reported.
    let out = sandbox.pandra(&dir, ["add", "--skill", "review"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("required arguments were not provided")
            && !stderr.contains("pandra add review"),
        "{stderr}"
    );
}

#[test]
fn build_takes_a_directory_as_a_bare_path() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("app");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(sandbox.root.path(), ["build", "app"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("Built app 0.1.0\n  Digest:  sha256:"),
        "{stdout}"
    );

    let out = sandbox.pandra(sandbox.root.path(), ["build", "./app", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("build.schema.json", &document);
    assert_eq!(
        (
            &document["package"]["local_name"],
            &document["package"]["unchanged"]
        ),
        (&Value::from("app"), &Value::from(true))
    );
}

#[test]
fn a_name_in_use_step_names_the_path() {
    let sandbox = Sandbox::new();
    let a = sandbox.project("a");
    let b = sandbox.project("b");
    for dir in [&a, &b] {
        let out = sandbox.pandra(dir, ["init", "--name", "app"], &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    fs::write(b.join("instructions.md"), "Other rules.\n").expect("edit");
    let out = sandbox.pandra(&a, ["build"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = sandbox.pandra(sandbox.root.path(), ["build", "./b"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("error: the local name app is in use"),
        "{stderr}"
    );
    let canonical = fs::canonicalize(&b).expect("canonical b");
    let canonical = canonical.to_str().expect("UTF-8");
    let step = printed_step(
        &stderr,
        "store the package as app, moving the name if it names another package:",
    );
    assert_eq!(step, ["build", canonical, "--name", "app"]);

    let out = sandbox.pandra(sandbox.root.path(), &step, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(sandbox.root.path(), ["agent", "inspect", "app"], &[]);
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains(&format!("(built from {canonical})")),
        "{stdout}"
    );
}

/// A project with the local skill `lint`, the skill `extra` beside it not added, and a
/// `pandra.lock` at version 0, which only a build with failure points reads.
fn older_project(sandbox: &Sandbox, name: &str) -> std::path::PathBuf {
    let dir = sandbox.project(name);
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    for skill in ["lint", "extra"] {
        let skill_dir = dir.join("skills").join(skill);
        fs::create_dir_all(&skill_dir).expect("a skill directory");
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: S.\n---\nS\n"),
        )
        .expect("a SKILL.md");
    }
    let out = sandbox.pandra(&dir, ["add", "./skills/lint"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    fs::write(dir.join("pandra.lock"), "version = 0\n").expect("an older lockfile");
    dir
}

#[test]
fn the_json_reports_the_rewrite() {
    let sandbox = Sandbox::new();
    let rows: [(&str, &[&str], &str); 3] = [
        ("lock", &["lock", "--json"], "lock.schema.json"),
        (
            "add",
            &["add", "./skills/extra", "--json"],
            "add.schema.json",
        ),
        (
            "remove",
            &["remove", "lint", "--json"],
            "remove-components.schema.json",
        ),
    ];
    let mut dirs = Vec::new();
    for (label, args, schema) in rows {
        let dir = older_project(&sandbox, label);
        dirs.push(dir.clone());

        let out = sandbox.pandra(&dir, args, &[]);

        assert_eq!(out.status.code(), Some(0), "{label}: {}", text(&out.stderr));
        let document = json(&out);
        assert_valid(schema, &document);
        assert_eq!(
            document["lockfile"]["version_rewritten"],
            serde_json::json!({"found": 0, "current": 1}),
            "{label}"
        );
    }

    // The lockfile the first row rewrote is in the current version.
    let out = sandbox.pandra(&dirs[0], ["lock", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        json(&out)["lockfile"].get("version_rewritten"),
        Some(&Value::Null)
    );
}

#[test]
fn lock_prints_the_rewrite() {
    let sandbox = Sandbox::new();
    let dir = older_project(&sandbox, "agent");

    let out = sandbox.pandra(&dir, ["lock"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Rewrote pandra.lock at version 1, keeping every pin\n"
    );
}

/// `pandra lock --check` on a lockfile an older Pandra wrote: the stale error on stderr with the
/// step that rewrites it, and the issue with both versions in the JSON.
#[test]
fn lock_check_reports_an_older_version() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    fs::write(dir.join("pandra.lock"), "version = 0\n").expect("an older lockfile");

    let out = sandbox.pandra(&dir, ["lock", "--check"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "error: pandra.lock was written by an older Pandra (version 0; this Pandra writes 1)\n  pandra.lock is at version 0, which an older Pandra wrote; this Pandra writes version 1\n  To rewrite pandra.lock in the current version, keeping every pin:\n    pandra lock\n"
    );

    let out = sandbox.pandra(&dir, ["lock", "--check", "--json"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    let issue = &document["error"]["issues"][0];
    assert_eq!(issue["code"], "lockfile_version_older");
    assert_eq!(
        issue["details"],
        serde_json::json!({"found": 0, "current": 1})
    );

    // The step as printed rewrites the lockfile, which is then up to date.
    let out = sandbox.pandra(&dir, ["lock"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sandbox.pandra(&dir, ["lock", "--check"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}
