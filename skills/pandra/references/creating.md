# Creating and changing Pandra agents

An agent is defined by `pandra.toml` at the root of a project directory, beside the local files it names, such as `instructions.md` and `skills/`, and `pandra.lock` pins what it takes from elsewhere. Run the commands below in the project directory: they write both files, and only once the result passes every check. Never edit `pandra.lock`; commit it with `pandra.toml`.

```sh
"${PANDRA_BIN:-pandra}" init --name reviewer
"${PANDRA_BIN:-pandra}" add ./skills/review
"${PANDRA_BIN:-pandra}" add --mcp io.github.github/github-mcp-server
```

- `init` writes `pandra.toml` and `instructions.md` with placeholders: replace the `description`, which `agent list` shows to other agents, and the placeholder line of `instructions.md` with the agent's standing guidance.
- Never write a secret value in `pandra.toml`: an MCP server receives tokens and keys through inputs with `secret = true`, and the user sets their values in the configuration.
- A plugin (`add --plugin`), in the Agent Plugins or the Claude Code form, gives the agent every skill it has at the pinned revision, each named `PLUGIN:SKILL`. Pandra takes only its skills, so add an MCP server they need with `--mcp`.
- The base (`add --base`) is one other Pandra agent that this agent starts from whole: its instructions, which this agent's own follow, its prompt, skills, MCP servers, and environment variables. This agent's own prompt, or a skill or MCP server of the same name, replaces the base's, and `exclude-skills`, `exclude-mcp-servers`, and `exclude-instructions`, which you write in `[base]` by hand, leave parts out. Use a plugin instead to take only skills.
- After you edit `pandra.toml` by hand, run `lock`. To follow a branch or a moved tag, run `lock --upgrade`, and to move a plugin or the base to another release, `add` it again with the new reference.

`add` and `lock` print what each part they add or pin brings, such as the MCP servers and what they run, marking with `(new)` what the previous pin did not have. Tell the user about these: they are what the agent will be able to do.

Try the agent, and see what it holds:

```sh
"${PANDRA_BIN:-pandra}" agent inspect . --json
"${PANDRA_BIN:-pandra}" run . --harness HARNESS --prompt "Review the uncommitted changes." --json
```

A local project needs no approval. `run . --prompt TEXT --dry-run --json` lists the `problems` that would stop a run, such as an input the user has not set, and `build` stores the package under the agent's name, so that `run reviewer` runs it from anywhere.

A project committed to a Git repository runs from there as `github.com/OWNER/REPO/PATH@REF`. Publishing to an OCI registry is the user's step: `push REGISTRY/REPOSITORY` in the project's directory, which tags the package with the `version` in `pandra.toml`.
