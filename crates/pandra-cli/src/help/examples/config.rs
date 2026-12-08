//! The examples of the `config` commands, kept apart from the others to keep the files small.

/// Each `config` command's examples: what an example does, and the command.
pub(super) const EXAMPLES: &[(&str, &[(&str, &str)])] = &[
    (
        "config show",
        &[
            ("Show the configuration file", "pandra config show"),
            (
                "Show whether an agent's configuration is complete",
                "pandra config show --agent github.com/acme/reviewer",
            ),
        ],
    ),
    (
        "config setup",
        &[(
            "Configure what an agent needs, on the terminal",
            "pandra config setup github.com/acme/notifier@v1.0.0",
        )],
    ),
    (
        "config set",
        &[
            (
                "Run without permission prompts by default",
                "pandra config set defaults.permission-mode bypass",
            ),
            (
                "Set a target's model",
                "pandra config set targets.work.model claude-opus-5-5",
            ),
            (
                "Give an agent a variable from a secret",
                "pandra config set --agent github.com/acme/reviewer env.GITHUB_TOKEN --secret github-token",
            ),
            (
                "Set a harness setting to a TOML list",
                r#"pandra config set harnesses.claude-code.settings.permissions.allow '["Bash(npm test)", "Read"]'"#,
            ),
            (
                "Give agents the instructions their harness reads without Pandra",
                r#"pandra config set defaults.instruction-sources '["home", "repo"]'"#,
            ),
        ],
    ),
    (
        "config add",
        &[
            (
                "Let every VM run reach two more hosts",
                "pandra config add policy.allow-hosts registry.npmjs.org internal.example.com:8443",
            ),
            (
                "Add an argument that starts with a dash to a target",
                "pandra config add --target work args -- --add-dir /srv/shared",
            ),
        ],
    ),
    (
        "config remove",
        &[(
            "Stop publishing an agent's port",
            "pandra config remove --agent github.com/acme/reviewer vm.ports 3000",
        )],
    ),
    (
        "config unset",
        &[
            (
                "Remove a target's effort",
                "pandra config unset targets.work.effort",
            ),
            (
                "Remove an agent's variable",
                "pandra config unset --agent github.com/acme/notifier env.SLACK_CHANNEL",
            ),
        ],
    ),
    (
        "config edit",
        &[(
            "Edit the configuration file in your editor",
            "pandra config edit",
        )],
    ),
    (
        "config path",
        &[(
            "Print the file to edit with another tool",
            "pandra config path",
        )],
    ),
    (
        "config validate",
        &[
            ("Check the file after editing it", "pandra config validate"),
            (
                "Check another file",
                "pandra --config-file ./team.toml config validate",
            ),
        ],
    ),
    (
        "config target set",
        &[
            (
                "Create a target for Claude Code",
                "pandra config target set claude --harness claude-code",
            ),
            (
                "Create a target that logs in with an API key",
                "pandra config target set work --harness claude-code --login api-key --secret anthropic",
            ),
            (
                "Create a Pi target with a provider and a model",
                "pandra config target set pi-work --harness pi --provider openai --model gpt-6.1-sol",
            ),
        ],
    ),
    (
        "config target use",
        &[
            ("Use a target by default", "pandra config target use claude"),
            (
                "Use a target for one agent",
                "pandra config target use codex --agent ghcr.io/acme/reviewer",
            ),
        ],
    ),
    (
        "config target unuse",
        &[
            (
                "Stop using the default target",
                "pandra config target unuse",
            ),
            (
                "Stop using an agent's own target",
                "pandra config target unuse --agent ghcr.io/acme/reviewer",
            ),
        ],
    ),
    (
        "config target list",
        &[
            ("List the targets", "pandra config target list"),
            ("List them as JSON", "pandra config target list --json"),
        ],
    ),
    (
        "config target remove",
        &[("Remove a target", "pandra config target remove claude")],
    ),
    (
        "config secret set",
        &[
            (
                "Register a logical secret kept in 1Password",
                "pandra config secret set slack-token --1password op://Work/Slack/token",
            ),
            (
                "Register a logical secret read from a variable",
                "pandra config secret set gh --env GITHUB_TOKEN",
            ),
            (
                "Register a logical secret printed by a command",
                "pandra config secret set github-token --command \"gh auth token\"",
            ),
            (
                "Store a secret in the keychain",
                "pandra config secret set claude-work-token --keychain",
            ),
        ],
    ),
    (
        "config secret list",
        &[
            ("List the secrets", "pandra config secret list"),
            ("List them as JSON", "pandra config secret list --json"),
        ],
    ),
    (
        "config secret check",
        &[(
            "Check that a secret's value can be read",
            "pandra config secret check slack-token",
        )],
    ),
    (
        "config secret remove",
        &[("Remove a secret", "pandra config secret remove slack-token")],
    ),
    (
        "config mcp set",
        &[
            (
                "Give an agent's server a token from a secret",
                "pandra config mcp set slack-work --agent ghcr.io/acme/notifier --server slack --secret token=slack-token",
            ),
            (
                "Send a secret in a header, formatted",
                "pandra config mcp set github --agent ghcr.io/acme/reviewer:1.2.0 --server github --secret Authorization=github-token --format Authorization='Bearer {}'",
            ),
            (
                "Run an agent's server from its npm package",
                "pandra config mcp set search-local --agent github.com/acme/researcher --server search --method npm --secret token=search-token",
            ),
        ],
    ),
    (
        "config mcp use",
        &[(
            "Reuse a configuration for another agent's server",
            "pandra config mcp use slack-work --agent ghcr.io/acme/reporter --server slack",
        )],
    ),
    (
        "config mcp unuse",
        &[(
            "Stop using an MCP configuration for an agent's server",
            "pandra config mcp unuse --agent ghcr.io/acme/reporter --server slack",
        )],
    ),
    (
        "config mcp list",
        &[
            ("List the MCP configurations", "pandra config mcp list"),
            ("List them as JSON", "pandra config mcp list --json"),
        ],
    ),
    (
        "config mcp remove",
        &[(
            "Remove an MCP configuration",
            "pandra config mcp remove slack-work",
        )],
    ),
];
