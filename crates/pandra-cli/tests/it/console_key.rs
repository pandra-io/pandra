//! The steps of the warning that Claude Code's Console key is not used, run as printed.

use std::fs;

use pandra_test_support::Scenario;

use crate::common::{printed_step, text};
use crate::runs::RunFixture;

const GATEWAY: &str = "https://gateway.example.test";

/// Each step after `intro` in `stderr`, with its placeholders filled in, runs and succeeds; the
/// run on the target then gives the harness the gateway and `key_shown`'s check of its key.
#[test]
fn the_unused_key_steps_run_as_printed() {
    let settings_url = format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{GATEWAY}"}}}}"#);
    for (name, env, settings, intros) in [
        (
            "a certificate beside the shell's base URL",
            &[
                ("CLAUDE_CODE_CLIENT_CERT", "/c.pem"),
                ("ANTHROPIC_BASE_URL", GATEWAY),
            ][..],
            None,
            &[
                "To keep the key in a target instead:",
                "To give the target your base URL:",
                "To turn the secret proxy off for Claude Code:",
            ][..],
        ),
        (
            "a base URL in the settings",
            &[][..],
            Some(settings_url.as_str()),
            &[
                "To keep the key in a target instead:",
                "To give the target your base URL:",
            ][..],
        ),
    ] {
        let f = RunFixture::new(&Scenario::answer("OK"));
        let home = f.sandbox.root.path().join("home");
        fs::create_dir_all(home.join(".claude")).expect("create the configuration directory");
        fs::write(
            home.join(".claude.json"),
            r#"{"primaryApiKey":"sk-ant-api03-console"}"#,
        )
        .expect("write the global file");
        if let Some(settings) = settings {
            fs::write(home.join(".claude/settings.json"), settings).expect("write the settings");
        }
        let mut with_key = env.to_vec();
        with_key.push(("TARGET_KEY", "sk-ant-api03-target"));
        let out = f.pandra(["config", "secret", "set", "k", "--env", "TARGET_KEY"]);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));

        // A named run, since the session keeps its name after the run ends.
        let out = f.pandra_with(["run", ".", "--prompt", "x", "--name", "s"], env);

        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        let stderr = text(&out.stderr);
        for intro in intros.iter().chain(&["To run with that target:"]) {
            let args: Vec<String> = printed_step(&stderr, intro)
                .into_iter()
                .map(|word| match word.as_str() {
                    "NAME" => "w".to_owned(),
                    "SECRET" => "k".to_owned(),
                    "URL" => GATEWAY.to_owned(),
                    _ => word,
                })
                .collect();
            let out = f.pandra_with(&args, &with_key);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{name}: {intro} {}",
                text(&out.stderr)
            );
        }
        let start = f
            .harness
            .invocations()
            .into_iter()
            .rfind(|invocation| invocation.argv.get(1..) != Some(&["--version".to_owned()][..]))
            .expect("the run on the target");
        assert_eq!(
            start.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some(GATEWAY),
            "{name}"
        );
        assert!(start.env.contains_key("ANTHROPIC_API_KEY"), "{name}");
    }
}
