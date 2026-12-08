//! The examples each acting command's help shows, keyed by the command's path below `pandra`.

mod config;

/// The long forms whose help shows their short form's examples, which are written with it.
pub(super) const SHORT_FORMS: &[(&str, &str)] = &[
    ("session run", "run"),
    ("session resume", "resume"),
    ("session list", "ps"),
    ("session logs", "logs"),
    ("agent pull", "pull"),
    ("agent push", "push"),
];

/// Each acting command's examples apart from the `config` commands': what an example does, and
/// the command.
const EXAMPLES: &[(&str, &[(&str, &str)])] = &[
    (
        "init",
        &[
            (
                "Create pandra.toml, named after the current directory",
                "pandra init",
            ),
            (
                "Create pandra.toml for an agent named reviewer",
                "pandra init --name reviewer",
            ),
        ],
    ),
    (
        "add",
        &[
            (
                "Add a skill from a local directory",
                "pandra add ./skills/review",
            ),
            (
                "Add one skill of a repository, pinned to a tag",
                "pandra add https://github.com/obra/superpowers@v7.0.2 --skill brainstorming",
            ),
            (
                "Add a plugin, pinned to a tag",
                "pandra add --plugin https://github.com/obra/superpowers@v7.0.2",
            ),
            (
                "Add an MCP server from the MCP Registry",
                "pandra add --mcp io.github.github/github-mcp-server",
            ),
            (
                "Build on a published agent",
                "pandra add --base ghcr.io/acme/reviewer:1.2.0",
            ),
        ],
    ),
    (
        "remove",
        &[
            (
                "Remove a skill by its name",
                "pandra remove test-driven-development",
            ),
            (
                "Remove a plugin by its key",
                "pandra remove --plugin superpowers",
            ),
            (
                "Remove an MCP server by its key",
                "pandra remove --mcp github",
            ),
            (
                "Remove instructions by their source",
                "pandra remove --instructions review-base.md",
            ),
            ("Remove the base", "pandra remove --base"),
        ],
    ),
    (
        "search",
        &[
            (
                "List MCP Registry servers whose name contains github",
                "pandra search --mcp github",
            ),
            (
                "List up to 50 of them",
                "pandra search --mcp github --limit 50",
            ),
        ],
    ),
    (
        "lock",
        &[
            ("Create or update pandra.lock", "pandra lock"),
            (
                "Check that pandra.lock is current, changing nothing",
                "pandra lock --check",
            ),
            (
                "Move one skill to its newest version",
                "pandra lock --upgrade test-driven-development",
            ),
            (
                "Move a plugin to its newest version",
                "pandra lock --upgrade --plugin superpowers",
            ),
        ],
    ),
    (
        "build",
        &[
            ("Build the project into the store", "pandra build"),
            (
                "Build the project in another directory",
                "pandra build ./agents/reviewer",
            ),
            (
                "Build under another local name",
                "pandra build --name reviewer-dev",
            ),
            ("Write a package file", "pandra build -o reviewer.agent.tar"),
            (
                "Update pandra.lock as the build resolves",
                "pandra build --lock-update",
            ),
        ],
    ),
    (
        "push",
        &[
            (
                "Publish the current project under a version",
                "pandra push ghcr.io/acme/reviewer:1.2.0",
            ),
            (
                "Publish a stored agent by its local name",
                "pandra push ghcr.io/acme/reviewer:1.2.0 --from reviewer",
            ),
            (
                "Copy a published agent to another registry",
                "pandra push registry.example.com/team/reviewer:1.2.0 --from ghcr.io/acme/reviewer:1.2.0",
            ),
        ],
    ),
    (
        "run",
        &[
            (
                "Open the current project's agent in its harness's terminal UI",
                "pandra run .",
            ),
            (
                "Open it with a first message",
                "pandra run . --prompt \"Review PR 12.\"",
            ),
            (
                "Print the answer and exit, also on a terminal",
                "pandra run . --headless --prompt \"Review PR 12.\"",
            ),
            (
                "Show what a run would do, changing nothing",
                "pandra run ghcr.io/acme/reviewer:1.2.0 --model claude-opus-5-5 --dry-run",
            ),
            (
                "Pass options to the harness after --",
                "pandra run . --harness claude-code --prompt \"Review the docs.\" -- --tools Read,Grep",
            ),
        ],
    ),
    (
        "resume",
        &[
            (
                "Send a follow-up to the last session and print the answer",
                "pandra resume --last --headless --prompt \"Fix it.\"",
            ),
            (
                "Continue a session by its id prefix in the terminal UI",
                "pandra resume 9f2c",
            ),
            ("Pick a session from a list and open it", "pandra resume"),
        ],
    ),
    (
        "ps",
        &[
            ("List the active sessions", "pandra ps"),
            ("List every session", "pandra ps -a"),
            ("List every session as JSON", "pandra ps -a --json"),
        ],
    ),
    (
        "logs",
        &[
            ("Show what a session's agent did", "pandra logs 9f2c"),
            (
                "Show the failed tool calls with their whole output",
                "pandra logs 9f2c --failed",
            ),
            (
                "Follow a running session's log as JSON lines",
                "pandra logs 9f2c --follow --json",
            ),
        ],
    ),
    (
        "pull",
        &[
            (
                "Fetch a published agent",
                "pandra pull ghcr.io/acme/reviewer:1.2.0",
            ),
            (
                "Fetch an agent from a Git tag",
                "pandra pull github.com/acme/reviewer@v1.2.0",
            ),
            (
                "Fetch an agent from a directory of a repository",
                "pandra pull github.com/acme/agents/reviewer@v1.2.0",
            ),
        ],
    ),
    (
        "sync",
        &[
            ("Prepare the current project", "pandra sync"),
            (
                "Prepare a published agent",
                "pandra sync ghcr.io/acme/reviewer:1.2.0",
            ),
            (
                "Prepare an agent for one harness",
                "pandra sync github.com/acme/reviewer@v1.2.0 --harness claude-code",
            ),
        ],
    ),
    (
        "session inspect",
        &[
            (
                "Show a session by its id prefix",
                "pandra session inspect 9f2c",
            ),
            (
                "Show a session as JSON",
                "pandra session inspect 9f2c --json",
            ),
            (
                "Show the session of a run, by its full ID",
                "pandra session inspect --run 5ab43a2c1d0e4f60718293a4b5c6d7e8",
            ),
        ],
    ),
    (
        "session prune",
        &[
            (
                "Remove idle sessions after a confirmation",
                "pandra session prune",
            ),
            (
                "Remove idle sessions without asking",
                "pandra session prune --yes",
            ),
        ],
    ),
    (
        "session remove",
        &[
            ("Remove a session", "pandra session remove 4b1d"),
            (
                "Stop the run working on a session and remove it",
                "pandra session remove --force 4b1d",
            ),
        ],
    ),
    (
        "session send",
        &[
            (
                "Tell the agent of a running session something",
                "pandra session send 4b1d --prompt \"Use the staging database.\"",
            ),
            (
                "Send a message read from standard input",
                "pandra session send 4b1d --prompt -",
            ),
        ],
    ),
    (
        "policy list",
        &[
            (
                "Show what a session's VM may reach and what it refused",
                "pandra policy list 4b1d",
            ),
            ("Show it as JSON", "pandra policy list 4b1d --json"),
        ],
    ),
    (
        "policy allow host",
        &[
            (
                "Let a session's VM reach a host on port 443",
                "pandra policy allow host 4b1d registry.npmjs.org",
            ),
            (
                "Allow a host's subdomains on another port",
                "pandra policy allow host 4b1d '*.example.com:8443'",
            ),
            (
                "Allow it and keep it in the agent's configuration",
                "pandra policy allow host 4b1d registry.npmjs.org --save",
            ),
        ],
    ),
    (
        "policy remove host",
        &[(
            "Take back a host approved for a session's VM",
            "pandra policy remove host 4b1d registry.npmjs.org",
        )],
    ),
    (
        "policy network-preset",
        &[
            (
                "Let a running session's VM reach every public destination",
                "pandra policy network-preset 4b1d open",
            ),
            (
                "Start a session's later runs from the balanced preset",
                "pandra policy network-preset 4b1d balanced",
            ),
        ],
    ),
    (
        "session stop",
        &[(
            "Stop the run working on a session",
            "pandra session stop 4b1d",
        )],
    ),
    (
        "session wait",
        &[
            (
                "Wait for a session's run and print its answer",
                "pandra session wait 4b1d",
            ),
            (
                "Give up after ten minutes, leaving the run going",
                "pandra session wait --timeout 10m 4b1d",
            ),
        ],
    ),
    (
        "agent list",
        &[
            ("List the agents in the store", "pandra agent list"),
            ("List them as JSON", "pandra agent list --json"),
        ],
    ),
    (
        "agent inspect",
        &[
            ("Show the current project", "pandra agent inspect ."),
            (
                "Show a published agent",
                "pandra agent inspect ghcr.io/acme/reviewer:1.2.0",
            ),
            (
                "Show an agent from a Git tag",
                "pandra agent inspect github.com/acme/reviewer@v1.2.0",
            ),
        ],
    ),
    (
        "agent remove",
        &[
            (
                "Remove an agent from the store",
                "pandra agent remove github.com/acme/reviewer@v1.2.0",
            ),
            ("Remove a local name", "pandra agent remove reviewer"),
        ],
    ),
    (
        "agent save",
        &[(
            "Write a stored agent to a package file",
            "pandra agent save ghcr.io/acme/reviewer:1.2.0 -o reviewer.agent.tar",
        )],
    ),
    (
        "agent trust",
        &[
            (
                "Approve an agent from a Git tag",
                "pandra agent trust github.com/acme/reviewer@v1.2.0",
            ),
            (
                "Approve a loaded agent by its local name",
                "pandra agent trust reviewer",
            ),
        ],
    ),
    (
        "agent untrust",
        &[
            (
                "Withdraw the approval of an agent's source",
                "pandra agent untrust github.com/acme/reviewer",
            ),
            (
                "Withdraw the approval of a published agent",
                "pandra agent untrust ghcr.io/acme/reviewer",
            ),
        ],
    ),
    (
        "agent load",
        &[(
            "Read a package file into the store",
            "pandra agent load ./reviewer.agent.tar --name reviewer",
        )],
    ),
    (
        "guild list",
        &[
            ("List the guild's members and quests", "pandra guild list"),
            ("List them as JSON", "pandra guild list --json"),
            (
                "Show the harness and model each member runs on under a profile",
                "pandra guild list --profile cross-review",
            ),
        ],
    ),
    (
        "guild add",
        &[
            (
                "Add a member from the URL a browser shows",
                "pandra guild add release-notes https://github.com/acme/agents/tree/v0.3.0/release-notes",
            ),
            (
                "Add a member from a registry",
                "pandra guild add reviewer ghcr.io/acme/reviewer:1.2.0",
            ),
        ],
    ),
    (
        "guild remove",
        &[("Remove a member", "pandra guild remove release-notes")],
    ),
    (
        "guild lock",
        &[
            ("Pin every remote member", "pandra guild lock"),
            (
                "Move one member to its newest version",
                "pandra guild lock --upgrade reviewer",
            ),
        ],
    ),
    (
        "guild pull",
        &[
            ("Fetch every pinned member", "pandra guild pull"),
            ("Fetch one member", "pandra guild pull reviewer"),
        ],
    ),
    (
        "guild trust",
        &[
            (
                "Show what the members contain and approve them",
                "pandra guild trust",
            ),
            ("Approve one member", "pandra guild trust reviewer"),
        ],
    ),
    (
        "guild sync",
        &[
            ("Prepare every member", "pandra guild sync"),
            (
                "Prepare every member for one harness",
                "pandra guild sync --harness claude-code",
            ),
            (
                "Prepare every member for the harness a profile gives it",
                "pandra guild sync --profile cross-review",
            ),
        ],
    ),
    (
        "guild run",
        &[
            (
                "Run a member with a prompt",
                "pandra guild run reviewer --prompt \"Review the current branch.\"",
            ),
            (
                "Run a member in a harness's terminal UI",
                "pandra guild run release-notes --tui",
            ),
            (
                "Run a member with a profile of the guild",
                "pandra guild run reviewer --profile cross-review --prompt \"Review the current branch.\"",
            ),
        ],
    ),
    (
        "quest run",
        &[
            (
                "Carry out a quest with a prompt",
                "pandra quest run change --prompt \"Add --json to app list.\"",
            ),
            (
                "Carry it out in a new worktree of the repository",
                "pandra quest run change --prompt \"...\" --worktree",
            ),
            (
                "Carry it out with a profile of the guild",
                "pandra quest run change --profile cross-review --prompt \"...\"",
            ),
        ],
    ),
    (
        "quest resume",
        &[
            (
                "Resume an interrupted quest",
                "pandra quest resume 7d3e01a2b3c4",
            ),
            (
                "Resume it in the background",
                "pandra quest resume --detach 7d3e01a2b3c4",
            ),
        ],
    ),
    (
        "quest list",
        &[
            (
                "List the repository's running quests and those that wait for the user",
                "pandra quest list",
            ),
            ("List every quest of the repository", "pandra quest list -a"),
            (
                "Find a quest of any repository",
                "pandra quest list --all-guilds",
            ),
        ],
    ),
    (
        "quest inspect",
        &[
            (
                "Show a quest's record and how it ended",
                "pandra quest inspect 7f3a9c2e1b04",
            ),
            (
                "Read every answer of every step and check",
                "pandra quest inspect --json --history 7f3a9c2e1b04",
            ),
        ],
    ),
    (
        "quest wait",
        &[(
            "Wait up to 100 minutes for a quest, then print its output",
            "pandra quest wait --timeout 100m 7f3a9c2e1b04",
        )],
    ),
    (
        "quest stop",
        &[("Stop a quest", "pandra quest stop 7f3a9c2e1b04")],
    ),
    (
        "quest remove",
        &[
            (
                "Remove a quest with its sessions and workspace",
                "pandra quest remove 7f3a9c2e1b04",
            ),
            (
                "Remove a running quest, or one whose worktree holds work",
                "pandra quest remove --force 7f3a9c2e1b04",
            ),
        ],
    ),
    (
        "quest logs",
        &[
            (
                "Follow what a quest prints until it ends",
                "pandra quest logs -f 7f3a9c2e1b04",
            ),
            (
                "Print every line its commands wrote too",
                "pandra quest logs --full 7f3a9c2e1b04",
            ),
            (
                "Print the events of its output",
                "pandra quest logs --json 7f3a9c2e1b04",
            ),
        ],
    ),
    (
        "guild ps",
        &[
            ("List the guild's active sessions", "pandra guild ps"),
            ("List every session of the guild", "pandra guild ps -a"),
        ],
    ),
    (
        "serve mcp",
        &[
            (
                "Serve MCP; `claude mcp add pandra -- pandra serve mcp` adds it to Claude Code",
                "pandra serve mcp",
            ),
            (
                "Serve with a configuration file every run uses",
                "pandra --config-file ./pandra-config.toml serve mcp",
            ),
        ],
    ),
    (
        "harness install",
        &[
            (
                "Install the newest stable Claude Code",
                "pandra harness install claude-code",
            ),
            (
                "Install an exact version",
                "pandra harness install claude-code@2.1.317",
            ),
            (
                "Install the versions the configuration pins",
                "pandra harness install",
            ),
        ],
    ),
    (
        "harness use",
        &[
            (
                "Use a version in every run",
                "pandra harness use claude-code@2.1.317",
            ),
            (
                "Use a program you installed yourself",
                "pandra harness use pi --path /usr/local/bin/pi",
            ),
        ],
    ),
    (
        "harness unuse",
        &[(
            "Stop pinning the harness",
            "pandra harness unuse claude-code",
        )],
    ),
    (
        "harness login",
        &[
            ("Sign in to Claude Code", "pandra harness login claude-code"),
            (
                "Sign Pi in to a provider",
                "pandra harness login pi --provider anthropic",
            ),
            (
                "Sign Codex in with a device code, without the question",
                "pandra harness login codex -- --device-auth",
            ),
        ],
    ),
    (
        "harness list",
        &[
            ("List the installed harnesses", "pandra harness list"),
            ("List them as JSON", "pandra harness list --json"),
        ],
    ),
    (
        "harness remove",
        &[(
            "Remove a managed harness",
            "pandra harness remove claude-code@2.1.285",
        )],
    ),
    (
        "auth login",
        &[
            ("Log in to a registry", "pandra auth login ghcr.io"),
            (
                "Log in with a password from standard input",
                "pandra auth login registry.example.com -u ci --password-stdin",
            ),
        ],
    ),
    (
        "auth logout",
        &[(
            "Remove the login for a registry",
            "pandra auth logout ghcr.io",
        )],
    ),
    (
        "auth status",
        &[
            ("List the registries with a login", "pandra auth status"),
            ("List them as JSON", "pandra auth status --json"),
        ],
    ),
    (
        "system prune",
        &[
            ("Remove what nothing uses", "pandra system prune"),
            ("Remove idle sessions too", "pandra system prune --sessions"),
        ],
    ),
    (
        "schema",
        &[
            ("List the schemas", "pandra schema"),
            (
                "Print the schema of the configuration file",
                "pandra schema config",
            ),
            (
                "Write every schema into a directory",
                "pandra schema --dir ./schemas",
            ),
        ],
    ),
    (
        "skill",
        &[
            ("Print Pandra's SKILL.md", "pandra skill"),
            (
                "Install the skill for Claude Code",
                "pandra skill --harness claude-code",
            ),
        ],
    ),
    (
        "version",
        &[
            ("Print the version", "pandra version"),
            ("Print it as JSON", "pandra version --json"),
        ],
    ),
    (
        "completion",
        &[
            ("Print the bash script", "pandra completion bash"),
            ("Print the zsh script", "pandra completion zsh"),
        ],
    ),
];

/// The examples of the command at `path` below `pandra`, such as `config target set`.
pub(crate) fn examples(path: &str) -> Option<&'static [(&'static str, &'static str)]> {
    let path = SHORT_FORMS
        .iter()
        .find(|(long, _)| *long == path)
        .map_or(path, |(_, short)| short);
    all_examples()
        .find(|(key, _)| *key == path)
        .map(|(_, list)| *list)
}

/// Every acting command's examples, keyed by its path.
pub(super) fn all_examples()
-> impl Iterator<Item = &'static (&'static str, &'static [(&'static str, &'static str)])> {
    EXAMPLES.iter().chain(config::EXAMPLES)
}
