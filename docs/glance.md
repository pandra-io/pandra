# Pandra at a glance

This guide gives a brief overview of Pandra's main features and capabilities.

Before continuing, read the [Quickstart](/quickstart).

## Agent runtime and lifecycle

By default, Pandra agents run in the current working directory where you ran them, but you can also set the workspace explicitly:

```sh
pandra run py-dev --workspace /path/to/another/code
# Run the agent in a new disposable workspace managed by Pandra
pandra run py-dev --workspace new
# Run the agent in a new worktree managed by Pandra
pandra run py-dev --worktree
```

You can control any underlying harness configuration at run time:

```sh
# Select harness, model and effort for one run
pandra run py-dev --harness codex --model gpt-6.2-astra --effort xhigh
# Select permission mode for one run
pandra run py-dev --permission-mode bypass
# Set direct harness args after --
pandra run py-dev --harness claude-code -- --tools Read,Grep
```

Each run typically starts a fresh session. You can also reuse and resume existing sessions when running agents, to pick up the work from the point the agent left it.

```sh
# Start a headless agent, Pandra prints the session ID
pandra run py-dev --prompt "create a Fibonacci function" --headless
# List sessions (aka pandra ps)
pandra session list -a
# Resume a previous session, select from the list
pandra resume
# Resume the last session (prompt is optional)
pandra resume --last
# You can name a session, to refer to it later
pandra run py-dev --name "fib"
# Resume a specific session (by session ID or name)
pandra resume fib --prompt "it's not working" --headless
# Remove a session
pandra session remove fib
# Prune all inactive sessions
pandra session prune
```

Pandra makes agents scriptable. Use them in shell scripts, CI jobs or workflows, just like other commands.

```sh
# Start an agent in the background, steer mid-run, and wait for completion
id=$(pandra run py-dev --prompt "create a Fibonacci function" --headless --detach)
pandra session send "$id" --prompt "and don't make mistakes!"
pandra session wait "$id" && echo "DONE!"
# Use pipes and output redirection
# -q is optional since logging is printed to stderr
cat generated-instructions.md | pandra run py-dev --prompt - --headless -q > answer.txt
```

## Reviewing sessions

You can review what Pandra agents did, dive into the trail of work turn-by-turn, and inspect and troubleshoot previous sessions. Pandra is harness agnostic, and each supported harness stores conversation records and traces in different places and formats. Pandra aggregates and unifies these so that you can efficiently review any Pandra agent and past sessions.

```sh
# Review the session summary
pandra logs <session-id>
# Expand step 3 in full detail
pandra logs <session-id> --item 3
# Every failed tool call in full detail
pandra logs <session-id> --failed
# Last 5 steps
pandra logs <session-id> --tail 5
# All steps in the last 10 minutes
pandra logs <session-id> --since 10m
# Keep streaming events until the agent stops
pandra logs <session-id> --follow
```

The session summary shows a compact view of the agent's course of action run-by-run: prompts, messages, tool calls, cost, and changes of its plan.

## Agent configuration

You may have noticed when running the `/mcp` command that although the GitHub MCP was configured, it could not connect. In some cases Pandra would detect agent requirements and prompt you to satisfy them at run time, but since the GitHub MCP doesn't declare a required input, we will configure it proactively.

To authenticate the GitHub MCP server, give Pandra a GitHub token. You can use your preferred [secret store](secrets/stores.md), or read the token from a command as shown below. In any case, secret values never reach the agent.

```sh
# Inspect an agent to learn about its requirements
pandra agent inspect py-dev

# Create a Pandra secret whose value comes from a command output
pandra config secret set github --command "gh auth token"

# Create an MCP configuration for the "github" server using that secret,
# formatted as a Bearer token, and apply it to py-dev
pandra config mcp set github \
    --server github \
    --secret Authorization=github \
    --format Authorization="Bearer {}" \
    --agent py-dev

# Alternatively, you can let Pandra walk you through a wizard:
# pandra config setup py-dev

# Run the agent again and verify MCP connectivity
pandra run py-dev --prompt "are you connected to the github mcp?" --headless
```

Pandra saves all of its configuration into one config file that you could also edit directly.
Observe the changes we've made with `cat $(pandra config path)`:

```toml
#:schema https://pandra.io/schemas/config/v0.schema.json

[secrets.github]
command = "gh auth token"

[mcp.github]
inputs.Authorization = { secret = "github", format = "Bearer {}" }

[agents."py-dev"]
mcp.github = "github"

[allowed-servers.py-dev.github]
inputs = { Authorization = { secret = "github", format = "Bearer {}" } }
url = "https://api.githubcopilot.com/mcp/"
```

## Agents in production

You can deploy Pandra agents to production or CI, and integrate them into other agent orchestration systems by packaging the agent in a container image.

```dockerfile
FROM ghcr.io/pandra-io/pandra:0.1.0 AS pandra

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git
# Add Pandra runtime
COPY --from=pandra /pandra /usr/local/bin/pandra
# Add Pandra's configuration
ENV PANDRA_CONFIG_FILE=/etc/pandra/config.toml
COPY config.toml /etc/pandra/config.toml
# Add the agent
WORKDIR /agent
COPY pandra.toml pandra.lock instructions.md ./
# Install Claude Code and configure it with the agent's configuration
RUN pandra sync --harness claude-code
# Run with --offline flag to ensure only assets baked into the image are used
ENTRYPOINT ["pandra", "run", "--offline", "--harness", "claude-code", "/agent"]
```

```sh
# Build the image
docker build -t my-agent .

# Run the agent image with a mounted workspace and secret environment variables
docker run \
    -v "$PWD:/work" \
    -e ANTHROPIC_API_KEY \
    my-agent \
    --workspace /work \
    --prompt "hello"
```

## Next steps

By now you've read more than enough to take your first steps with Pandra, so go try it for yourself! What agents will you build and run?
