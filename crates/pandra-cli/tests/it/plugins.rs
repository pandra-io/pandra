//! Plugins on the command line: adding, removing, upgrading, and the errors about names.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_protocol::CommandLine;

use crate::common::{Sandbox, assert_valid, json, text};
use crate::sources::{Remote, initialized, pandra};

/// A `hooks/hooks.json` of ponytail's shape: a hook taken, an event Pandra does not deliver, and
/// a key Claude Code reads.
const HOOKS: &str = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"node \"${CLAUDE_PLUGIN_ROOT}/x.js\"","statusMessage":"x"}]}],"SubagentStart":[{"hooks":[{"type":"command","command":"node y.js"}]}]},"modules":["band"]}"#;

const MCP: &str = r#"{"mcpServers":{"playwright":{"command":"npx","args":["-y","@playwright/mcp@latest"]},"local":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/server.js"]}}}"#;

/// Writes `contents` at `rel` under `dir`, with its parent directories.
fn write(dir: &Path, rel: &str, contents: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create directories");
    fs::write(path, contents).expect("write file");
}

/// Writes a Claude Code plugin named `name` at `dir`, with the skills `skills` (the second refers
/// outside its directory), a command, hooks, and two MCP servers.
fn write_plugin_with(dir: &Path, name: &str, skills: [&str; 2]) {
    write(
        dir,
        ".claude-plugin/plugin.json",
        &format!(r#"{{"name":"{name}","version":"1.2.0"}}"#),
    );
    let [first, second] = skills;
    write(
        dir,
        &format!("skills/{first}/SKILL.md"),
        &format!("---\nname: {first}\ndescription: A.\n---\nA\n"),
    );
    write(
        dir,
        &format!("skills/{second}/SKILL.md"),
        &format!("---\nname: {second}\ndescription: B.\n---\nUse ${{CLAUDE_PLUGIN_ROOT}}/x.\n"),
    );
    write(dir, "commands/x.md", "x");
    write(dir, "hooks/hooks.json", HOOKS);
    write(dir, ".mcp.json", MCP);
}

/// Writes a Claude Code plugin named `name` with skills `a` and `b` at `dir`.
fn write_plugin(dir: &Path, name: &str) {
    write_plugin_with(dir, name, ["a", "b"]);
}

/// A project made by `pandra init` beside the plugin `demo` at `p`.
fn project_with_plugin(sandbox: &Sandbox) -> PathBuf {
    write_plugin(&sandbox.root.path().join("p"), "demo");
    let dir = sandbox.project("proj");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    dir
}

/// `project_with_plugin` with the plugin added.
fn project_with_plugin_added(sandbox: &Sandbox) -> PathBuf {
    let dir = project_with_plugin(sandbox);
    let out = sandbox.pandra(&dir, ["add", "--plugin", "../p"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    dir
}

/// Gives the project its own skill `a` beside the plugin's.
fn add_own_skill_a(dir: &Path) {
    write(
        dir,
        "skills/a/SKILL.md",
        "---\nname: a\ndescription: Mine.\n---\nMine\n",
    );
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    definition.push_str("\n[skills.a]\npath = \"skills/a\"\n");
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");
}

/// A step as the output prints it: `words`, quoted as a shell reads them.
fn shown(words: &[&str]) -> String {
    CommandLine::new(words.iter().copied()).render()
}

/// The arguments a printed `pandra` step passes, read as a shell reads them.
fn replayed(step: &str) -> Vec<String> {
    let mut words = shlex::split(step).expect("the step reads as shell words");
    assert_eq!(words.remove(0), "pandra", "{step}");
    words
}

/// A configuration file whose path needs quoting, beside the project.
const CONFIG: &str = "my config.toml";

const ADDED: &str = "Added `[plugins.demo]` to pandra.toml.\npandra.lock is not needed: nothing in pandra.toml is pinned\n\nPlugin demo 1.2.0\n  skills (2): demo:a, demo:b\n  hooks (1):\n    SessionStart runs node \"${CLAUDE_PLUGIN_ROOT}/x.js\"  (new)\n\nPandra takes only the skills and hooks of a plugin. These parts of demo are not in the agent:\n  hooks       SubagentStart (an event Pandra does not deliver), modules in hooks/hooks.json\n  commands    commands/x.md\n\ndemo defines MCP servers, which a plugin cannot bring:\n  local       runs `node ${CLAUDE_PLUGIN_ROOT}/server.js`\n  playwright  runs `npx -y @playwright/mcp@latest`\n    If the agent needs one, add it as its own with `pandra add --mcp`.\n\nThese skills refer to files outside their own directory, which are not in the agent:\n  demo:b  SKILL.md:5  ${CLAUDE_PLUGIN_ROOT}/x\n    Copy such a file into the skill, or name it by its path from the repository root.\n";

const DUPLICATE: &str = "error: two skills are named `a`\n  a        from [skills.a] (pandra.toml:12)\n  demo:a   from [plugins.demo] (pandra.toml:9)\n\nAn agent's skill names must be unique, so that the agent runs on harnesses without skill namespaces.\n\nTo leave it out of demo, change that table in pandra.toml to:\n  [plugins.demo]\n  path = \"../p\"\n  exclude-skills = [\"a\"]\n";

const NAMESPACES: &str = "error: `[plugins.Demo]` and `[plugins.demo]` use one namespace\n  Demo   from [plugins.Demo] (pandra.toml:9)\n  demo   from [plugins.demo] (pandra.toml:12)\n\nA namespace belongs to one table, and namespaces that differ only in letter case count as one, because a harness writes a namespace as a directory name.\n";

#[test]
fn add_plugin_prints_what_it_took_and_left() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin(&sandbox);

    let out = sandbox.pandra(&dir, ["add", "--plugin", "../p"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), ADDED);
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(
        definition.ends_with("\n[plugins.demo]\npath = \"../p\"\n"),
        "{definition}"
    );
}

#[test]
fn remove_plugin() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin_added(&sandbox);

    let out = sandbox.pandra(&dir, ["remove", "--plugin", "demo"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Removed `[plugins.demo]` from pandra.toml.\npandra.lock is not needed: nothing in pandra.toml is pinned\n"
    );
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(!definition.contains("plugins"), "{definition}");
}

#[test]
fn a_duplicate_shows_the_table_to_write() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin_added(&sandbox);
    add_own_skill_a(&dir);

    let out = sandbox.pandra(&dir, ["build"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert_eq!(text(&out.stderr), DUPLICATE);
}

#[test]
fn the_duplicate_as_json() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin_added(&sandbox);
    add_own_skill_a(&dir);

    let out = sandbox.pandra(&dir, ["build", "--json"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("error.schema.json", &document);
    let error = &document["error"];
    assert_eq!(error["code"], "source_invalid");
    let codes: Vec<&str> = error["issues"]
        .as_array()
        .expect("issues")
        .iter()
        .map(|issue| issue["code"].as_str().expect("a code"))
        .collect();
    assert_eq!(codes, ["skill_duplicate", "skill_duplicate"]);
    assert_eq!(error["details"]["exclude"]["owner"], "demo");
}

#[test]
fn a_namespace_clash_shows_both_tables() {
    let sandbox = Sandbox::new();
    let root = sandbox.root.path();
    write_plugin(&root.join("P"), "Demo");
    write_plugin_with(&root.join("q"), "demo", ["c", "d"]);
    let dir = sandbox.project("proj");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let first = sandbox.pandra(&dir, ["add", "--plugin", "../P"], &[]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));

    let out = sandbox.pandra(&dir, ["add", "--plugin", "../q"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert_eq!(text(&out.stderr), NAMESPACES);
}

#[test]
fn lock_upgrade_plugin() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    write_plugin(&remote.repo.path().join("plugins/demo"), "demo");
    let old = remote.repo.commit_all("plugin");
    let dir = initialized(&sandbox, &remote);
    let url = remote.repository();
    let added = pandra(
        &sandbox,
        &remote,
        &dir,
        &[
            "add",
            "--plugin",
            "--git",
            &url,
            "--path",
            "plugins/demo",
            "--branch",
            "main",
        ],
        &[],
    );
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    let skill = |name: &str| {
        write(
            remote.repo.path(),
            &format!("plugins/demo/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: New.\n---\nNew\n"),
        );
        remote.repo.commit_all(name)
    };
    let new = skill("c");

    let out = pandra(
        &sandbox,
        &remote,
        &dir,
        &["lock", "--upgrade", "--plugin", "demo"],
        &[],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let block = format!(
        "  pinned again plugin demo\n      source   {url}//plugins/demo\n      ref      branch main\n      version  1.2.0\n    - commit   {}\n    + commit   {}\n",
        &old[..12],
        &new[..12]
    );
    assert!(stdout.contains(&block), "{block} in {stdout}");
    let heading = format!("Plugin demo 1.2.0 (branch main, commit {})", &new[..12]);
    assert!(
        stdout.lines().any(|line| line == heading),
        "{heading} in {stdout}"
    );
    assert!(!stdout.contains(" -> "), "{stdout}");
    assert!(
        stdout.lines().any(|line| line == "  added: demo:c"),
        "{stdout}"
    );

    skill("e");
    let out = pandra(
        &sandbox,
        &remote,
        &dir,
        &["lock", "--upgrade", "--plugin", "demo", "--json"],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("lock.schema.json", &document);
    assert_eq!(document["plugins"][0]["added"], serde_json::json!(["e"]));
}

#[test]
fn add_json_validates() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin(&sandbox);

    let out = sandbox.pandra(&dir, ["add", "--plugin", "../p", "--json"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("add.schema.json", &document);
    assert_eq!(
        document["plugins"][0]["mcp_servers"][1],
        serde_json::json!({"name": "playwright", "runs": "npx -y @playwright/mcp@latest"})
    );
    assert_eq!(document["plugins"][0]["left_out"][0]["kind"], "commands");
    assert_eq!(
        document["plugins"][0]["hooks"],
        serde_json::json!([{
            "event": "SessionStart",
            "matcher": null,
            "runs": "node \"${CLAUDE_PLUGIN_ROOT}/x.js\"",
            "plugin": null,
            "new": true,
        }])
    );
    assert_eq!(
        document["plugins"][0]["hooks_not_taken"][1],
        serde_json::json!({
            "event": "modules",
            "reason": "a key Pandra does not read",
            "file": "hooks/hooks.json",
        })
    );
    assert_eq!(document["plugin_command"], serde_json::Value::Null);
}

/// The command a name clash shows adds the plugin as printed, with the skills it names and
/// `--no-hooks`, a source that starts with a dash included.
#[test]
fn a_clash_shows_a_command_that_adds_the_plugin() {
    // The command keeps the configuration file the failed one used, `{config}` in it, and the
    // table takes the list it names.
    let cases: [(&str, &[&str], &[&str], &str); 4] = [
        (
            "../p",
            &[
                "--config-file",
                CONFIG,
                "add",
                "--plugin",
                "../p",
                "--skill",
                "a",
                "--skill",
                "b",
            ],
            &[
                "pandra",
                "--config-file",
                "{config}",
                "add",
                "--plugin",
                "../p",
                "--skill",
                "b",
            ],
            "skills = [\"b\"]",
        ),
        (
            "-p",
            &[
                "add", "--plugin", "--skill", "a", "--skill", "b", "--", "-p",
            ],
            &["pandra", "add", "--plugin", "--skill", "b", "--", "-p"],
            "skills = [\"b\"]",
        ),
        (
            "../p",
            &["add", "--plugin", "../p"],
            &["pandra", "add", "--plugin", "../p", "--exclude-skill", "a"],
            "exclude-skills = [\"a\"]",
        ),
        (
            "../p",
            &["add", "--plugin", "../p", "--no-hooks"],
            &[
                "pandra",
                "add",
                "--plugin",
                "../p",
                "--exclude-skill",
                "a",
                "--no-hooks",
            ],
            "exclude-skills = [\"a\"]\nhooks = false",
        ),
    ];
    for (source, args, command, list) in cases {
        let sandbox = Sandbox::new();
        let dir = project_with_plugin(&sandbox);
        write_plugin(&dir.join("-p"), "demo");
        add_own_skill_a(&dir);
        fs::write(dir.join(CONFIG), "").expect("write the configuration");
        let config = dir.join(CONFIG).display().to_string();
        let words: Vec<&str> = (command.iter())
            .map(|word| if *word == "{config}" { &config } else { *word })
            .collect();
        let command = shown(&words);

        let out = sandbox.pandra(&dir, args, &[]);

        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
        let stderr = text(&out.stderr);
        assert!(
            stderr.ends_with(&format!(
                "  To add the plugin without them:\n    {command}\n"
            )),
            "{stderr}"
        );
        let out = sandbox.pandra(&dir, replayed(&command), &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
        assert!(
            definition.ends_with(&format!("\n[plugins.demo]\npath = \"{source}\"\n{list}\n")),
            "{definition}"
        );
        assert!(definition.contains("\n[skills.a]\n"), "{definition}");
    }
}

/// The steps a command shows keep the configuration file it used, and work as printed.
#[test]
fn shown_steps_keep_the_configuration_file() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin(&sandbox);
    fs::write(dir.join(CONFIG), "").expect("write the configuration");
    let config = dir.join(CONFIG).display().to_string();
    let with_config = |args: &[&str]| {
        let mut all = vec!["--config-file", CONFIG];
        all.extend_from_slice(args);
        sandbox.pandra(&dir, all, &[])
    };

    let out = with_config(&["add", "../p", "--skill", "b"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let steps = [
        shown(&["pandra", "--config-file", &config, "remove", "b"]),
        shown(&[
            "pandra",
            "--config-file",
            &config,
            "add",
            "--plugin",
            "../p",
        ]),
    ];
    assert!(
        stdout.ends_with(&format!("  {}\n  {}\n", steps[0], steps[1])),
        "{stdout}"
    );
    for step in &steps {
        let out = sandbox.pandra(&dir, replayed(step), &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(!definition.contains("[skills.b]"), "{definition}");
    assert!(definition.contains("[plugins.demo]"), "{definition}");

    // A skill and the plugin with one name: each step names the plugin with `--plugin`.
    write(
        &dir,
        "skills/demo/SKILL.md",
        "---\nname: demo\ndescription: Mine.\n---\nMine\n",
    );
    let out = with_config(&["add", "skills/demo"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    for (args, step) in [
        (
            ["lock", "--upgrade", "demo"].as_slice(),
            ["lock", "--upgrade", "--plugin", "demo"].as_slice(),
        ),
        (&["remove", "demo"], &["remove", "--plugin", "demo"]),
    ] {
        let out = with_config(args);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
        let stderr = text(&out.stderr);
        let words: Vec<&str> = ["pandra", "--config-file", &config]
            .into_iter()
            .chain(step.iter().copied())
            .collect();
        let step = shown(&words);
        assert!(stderr.ends_with(&format!("    {step}\n")), "{stderr}");
        let out = sandbox.pandra(&dir, replayed(&step), &[]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(!definition.contains("[plugins.demo]"), "{definition}");
}

#[test]
fn skills_from_a_plugin_show_its_command() {
    let sandbox = Sandbox::new();
    let dir = project_with_plugin(&sandbox);

    let out = sandbox.pandra(&dir, ["add", "../p", "--skill", "b"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(definition.contains("[skills.b]"), "{definition}");
    assert!(!definition.contains("[plugins.demo]"), "{definition}");
    let stdout = text(&out.stdout);
    assert!(
        stdout.ends_with(
            "\nTo add the whole plugin instead, following its skills when it is upgraded:\n  pandra remove b\n  pandra add --plugin ../p\n"
        ),
        "{stdout}"
    );

    let out = sandbox.pandra(&dir, ["add", "../p/skills/a"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        !text(&out.stdout).contains("To add the whole plugin"),
        "{}",
        text(&out.stdout)
    );

    // The steps work as printed, once `a` is out of the way as `b` is in them.
    for args in [
        ["remove", "a"].as_slice(),
        &["remove", "b"],
        &["add", "--plugin", "../p"],
    ] {
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    assert!(definition.contains("[plugins.demo]"), "{definition}");
}

/// Commits the plugin `demo` to `remote`, with a skill that pre-approves a tool.
fn commit_plugin_with_tool(remote: &Remote) {
    let root = remote.repo.path().join("plugins/demo");
    write_plugin(&root, "demo");
    write(
        &root,
        "skills/t/SKILL.md",
        "---\nname: t\ndescription: T.\nallowed-tools: Bash(git:*)\n---\nT\n",
    );
    remote.repo.commit_all("plugin");
}

/// A project whose hand-written `[plugins.demo]` (from Git, as [`commit_plugin_with_tool`]
/// commits it) is not pinned yet, beside a server table for `add --mcp` to update.
fn project_with_unpinned_plugin(sandbox: &Sandbox, remote: &Remote, registry: &str) -> PathBuf {
    let dir = initialized(sandbox, remote);
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    let _ = write!(
        definition,
        "\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\nbranch = \"main\"\n\n[mcp-servers.github]\nregistry = \"io.github.github/github-mcp-server\"\nregistry-url = \"{registry}\"\n",
        remote.repository()
    );
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");
    dir
}

#[test]
fn add_mcp_shows_the_plugin_it_pins() {
    let registry = crate::add_mcp::registry();
    let url = registry.url("");
    let args = ["add", "--mcp", "io.github.github/github-mcp-server"];

    // One remote, which neither run changes, serves a sandbox of each run's own.
    let remote = Remote::new();
    commit_plugin_with_tool(&remote);
    let sandbox = Sandbox::new();
    let dir = project_with_unpinned_plugin(&sandbox, &remote, &url);
    let out = pandra(&sandbox, &remote, &dir, &args, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("\nPlugin demo 1.2.0 ("), "{stdout}");
    assert!(stdout.contains("Bash(git:*)"), "{stdout}");

    let sandbox = Sandbox::new();
    let dir = project_with_unpinned_plugin(&sandbox, &remote, &url);
    let mut json_args = args.to_vec();
    json_args.push("--json");
    let out = pandra(&sandbox, &remote, &dir, &json_args, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("add.schema.json", &document);
    assert_eq!(document["plugins"][0]["name"], "demo");
    assert!(
        document["skills"].to_string().contains("Bash(git:*)"),
        "{document}"
    );
}

/// `agent inspect` lists each component under its kind with its source beside it in one column:
/// a plugin's skills under their namespace with the shared source once, an instructions entry by
/// its position counted from 1, and the project's own components with nothing beside them.
#[test]
fn inspect_shows_each_component_with_its_source() {
    let sandbox = Sandbox::new();
    let remote = Remote::new();
    write_plugin(&remote.repo.path().join("plugins/demo"), "demo");
    write(remote.repo.path(), "prompts/start.md", "Start.\n");
    let commit = remote.repo.commit_all("plugin");
    let dir = initialized(&sandbox, &remote);
    write(
        &dir,
        "skills/mine/SKILL.md",
        "---\nname: mine\ndescription: Mine.\n---\nMine\n",
    );
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    definition.push_str("\n[skills.mine]\npath = \"skills/mine\"\n");
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");
    let url = remote.repository();
    let from_git = |kind: &str, path: &str| {
        let added = pandra(
            &sandbox,
            &remote,
            &dir,
            &[
                "add", kind, "--git", &url, "--path", path, "--branch", "main",
            ],
            &[],
        );
        assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    };
    from_git("--plugin", "plugins/demo");
    from_git("--instructions", "prompts/start.md");
    from_git("--prompt", "prompts/start.md");

    let out = pandra(&sandbox, &remote, &dir, &["agent", "inspect", "."], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let source = format!("git+{url} at {}", commit.trim());
    let components = format!(
        "\nInstructions (46 bytes)\n  Describe what the agent does and how.\n  Start.\n  #2        {source}, path prompts/start.md\n\nPrompt (7 bytes)  {source}, path prompts/start.md\n  Start.\n\nSkills\n  mine\n  demo:     {source}, path plugins/demo\n    demo:a\n    demo:b\n"
    );
    assert!(stdout.contains(&components), "{stdout}");
}
