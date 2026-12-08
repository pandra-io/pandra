//! Black-box tests of editing the configuration file directly: `config path`, `config validate`,
//! and harness settings that `config set` reads as TOML.

use std::fs;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

#[test]
fn path_names_the_file_whether_or_not_it_exists() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let default = dir.join("config/pandra/config.toml");

    let out = sandbox.pandra(dir, ["config", "path"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("{}\n", default.display()));
    assert_eq!(text(&out.stderr), "");

    let out = sandbox.pandra(dir, ["config", "path", "--json"], &[]);
    let document = json(&out);
    assert_valid("config-file.schema.json", &document);
    assert_eq!(document["file"], default.to_string_lossy().as_ref());
    assert_eq!(document["exists"], false);

    // A file that is not TOML still has its path, which reads nothing.
    fs::create_dir_all(default.parent().expect("parent")).expect("mkdir");
    fs::write(&default, "not = [toml").expect("write");
    let out = sandbox.pandra(dir, ["config", "path", "--json"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(json(&out)["exists"], true);

    // `--quiet` keeps the path, which is the command's output.
    let out = sandbox.pandra(dir, ["-q", "config", "path"], &[]);
    assert_eq!(text(&out.stdout), format!("{}\n", default.display()));

    // A relative file is printed absolute, without its `.` component.
    let out = sandbox.pandra(
        dir,
        ["--config-file", "./other.toml", "config", "path"],
        &[],
    );
    assert_eq!(
        text(&out.stdout),
        format!("{}\n", dir.join("other.toml").display())
    );
    let out = sandbox.pandra(
        dir,
        ["config", "path"],
        &[("PANDRA_CONFIG_FILE", "named.toml")],
    );
    assert_eq!(
        text(&out.stdout),
        format!("{}\n", dir.join("named.toml").display())
    );

    // A symbolic link is printed as given, not resolved, because writes go through it.
    let link = dir.join("link.toml");
    std::os::unix::fs::symlink(&default, &link).expect("link the file");
    let out = sandbox.pandra(dir, ["--config-file", "link.toml", "config", "path"], &[]);
    assert_eq!(text(&out.stdout), format!("{}\n", link.display()));
}

#[test]
fn no_config_refuses_path_and_validate() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    for command in ["path", "validate"] {
        let out = sandbox.pandra(dir, ["--no-config", "config", command], &[]);
        assert_eq!(out.status.code(), Some(2), "{command}");
        assert_eq!(
            text(&out.stderr),
            format!("error: --no-config cannot be combined with config {command}\n")
        );
        let out = sandbox.pandra(dir, ["config", command], &[("PANDRA_NO_CONFIG", "1")]);
        assert_eq!(out.status.code(), Some(2), "{command}");
        assert!(
            text(&out.stderr).starts_with("error: PANDRA_NO_CONFIG cannot be combined with"),
            "{}",
            text(&out.stderr)
        );
    }
}

#[test]
fn validate_reports_the_verdict() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");

    // No file at the default location: the defaults apply.
    let out = sandbox.pandra(dir, ["config", "validate"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        format!("{} does not exist, so the defaults apply\n", file.display())
    );
    let out = sandbox.pandra(dir, ["config", "validate", "--json"], &[]);
    let document = json(&out);
    assert_valid("config-file.schema.json", &document);
    assert_eq!(document["exists"], false);

    fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    fs::write(
        &file,
        "[targets.work]\nharness = \"claude-code\"\nmodel = \"opus\"\n",
    )
    .expect("write");
    let out = sandbox.pandra(dir, ["config", "validate"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), format!("{} is valid\n", file.display()));
    let out = sandbox.pandra(dir, ["-q", "config", "validate"], &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), "");
    let out = sandbox.pandra(dir, ["config", "validate", "--json"], &[]);
    assert_eq!(json(&out)["exists"], true);

    // A file named by the user that does not exist fails as for every command that reads.
    let out = sandbox.pandra(
        dir,
        [
            "--config-file",
            "./missing.toml",
            "config",
            "validate",
            "--json",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let error = &json(&out)["error"];
    assert_eq!(error["code"], "configuration_not_found");
    let message = error["message"].as_str().expect("message");
    let missing = dir.join("missing.toml");
    assert!(
        message.starts_with(&format!("{}: ", missing.display())),
        "{message}"
    );
}

#[test]
fn validate_reports_each_problem_without_values() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");
    fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    // A credential written as text, which only the rules of a run find, and an unknown key.
    fs::write(
        &file,
        "[targets.work]\nharness = \"claude-code\"\nmodle = \"opus\"\n\n\
         [targets.work.env]\nANTHROPIC_API_KEY = \"dummy-credential-value\"\n",
    )
    .expect("write");

    let out = sandbox.pandra(dir, ["config", "validate"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("config.toml:3:"), "{stderr}");
    assert!(!stderr.contains("dummy-credential-value"), "{stderr}");

    // The rules of a run apply too: a file with only the credential fails.
    fs::write(
        &file,
        "[targets.work]\nharness = \"claude-code\"\n\n\
         [targets.work.env]\nANTHROPIC_API_KEY = \"dummy-credential-value\"\n",
    )
    .expect("write");
    let out = sandbox.pandra(dir, ["config", "validate", "--json"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    assert_eq!(document["error"]["code"], "configuration_invalid");
    assert_eq!(document["error"]["issues"][0]["details"]["line"], 5);
    assert!(
        !document.to_string().contains("dummy-credential-value"),
        "{document}"
    );
}

#[test]
fn set_reads_a_harness_setting_as_toml() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");
    let pandra = |args: &[&str]| sandbox.pandra(dir, args, &[]);

    let out = pandra(&[
        "config",
        "set",
        "harnesses.claude-code.settings.permissions.allow",
        r#"["Bash(npm test)", "Read"]"#,
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stderr),
        "set harnesses.claude-code.settings.permissions.allow = [\"Bash(npm test)\", \"Read\"]\n"
    );
    for (value, written) in [
        ("{ enabled = false }", "sandbox = { enabled = false }"),
        ("dark", "sandbox = \"dark\""),
        (r#""30""#, "sandbox = \"30\""),
        ("30", "sandbox = 30"),
    ] {
        let out = pandra(&[
            "config",
            "set",
            "harnesses.claude-code.settings.sandbox",
            value,
        ]);
        assert!(out.status.success(), "{value}: {}", text(&out.stderr));
        let toml = fs::read_to_string(&file).expect("read");
        assert!(toml.contains(&format!("\n{written}\n")), "{value}: {toml}");
    }
    let toml = fs::read_to_string(&file).expect("read");
    assert!(
        toml.contains("allow = [\"Bash(npm test)\", \"Read\"]\n"),
        "{toml}"
    );

    // A key the adapter sets is refused with its reason, whatever the value.
    let out = pandra(&[
        "config",
        "set",
        "harnesses.claude-code.settings.cleanupPeriodDays",
        "30",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: harnesses.claude-code.settings.cleanupPeriodDays is reserved: Pandra decides \
         retention; use `pandra session prune`\n"
    );

    // Text that begins as a list and does not parse changes nothing.
    let out = pandra(&[
        "config",
        "set",
        "harnesses.claude-code.settings.permissions.deny",
        r#"["Bash"#,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "error: \"harnesses.claude-code.settings.permissions.deny\" must be a TOML value, or text \
         that neither begins nor ends with a quote, a bracket, or a brace\n"
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), toml);
}
