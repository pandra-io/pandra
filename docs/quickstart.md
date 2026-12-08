# Quickstart

[![A terminal session that follows this guide: pandra harness list, a headless run of the hello-world agent from GitHub, pandra init and pandra add of a skill and an MCP server, pandra run . picking Claude Code, pandra build and pandra agent list, and a git push after which a teammate runs the agent on Codex.](https://media.pandra.io/out/demo-full.jpg?v=ae0fc6f162a37996)](https://media.pandra.io/out/demo-full.mp4?v=62d4e7fb082adbb9)

This guide walks you through your first steps with Pandra.  
Before you continue, make sure you have Pandra installed and ready by following the [installation guide](installation.md).

## Run Agents

### Check your harness

Pandra works with the harness and subscription that you already have installed (Claude Code, Codex, Pi, or Antigravity CLI for example):

```sh
# Check that Pandra recognizes your installed harness
pandra harness list
```

### Run an agent

```sh
# Run a test agent
pandra run github.com/pandra-io/pandra/examples/hello-world \
    --harness claude-code --headless
# First time you run an agent, Pandra will ask you to approve it
```

The agent "hello-world" greets you in a unique way, as instructed by its creator. The agent carries its own configuration, so you don't have to install its skills or MCP servers. It is powered by your coding agent, Claude Code in this case, but it doesn't pollute your Claude with its own baggage, nor is it affected by your personal configurations.

The `--headless` flag told Pandra to run the agent to completion without your involvement. This is possible since the creator of that agent included a built-in prompt that was used to bootstrap the agent.

### Change the prompt, or chat with the agent

You can override that prompt with your own, and you can also start a fully interactive chat with that Pandra agent.

```sh
# Override the prompt
pandra run github.com/pandra-io/pandra/examples/hello-world \
    --headless \
    --prompt "goodbye"
# Start a chat with the agent
pandra run github.com/pandra-io/pandra/examples/hello-world \
    --tui
```

### Pull the agents you use often

For agents you use frequently, pull them into the local store. This builds the agent once into the cache, and registers its short name for easy usage.

```sh
# Pull the agent
pandra pull github.com/pandra-io/pandra/examples/hello-world
# Verify
pandra agent list
# Run the agent from the local store
pandra run hello-world
```

## Build Agents

### Create the project

Let's create an agent that specializes in software development based on our preferences and requirements:

```sh
# create a directory for our agent
mkdir python-developer && cd python-developer
# initialize a new pandra agent
pandra init
```

We got a boilerplate agent definition file `pandra.toml`. We could edit it directly, but it's easier via Pandra commands.

### Add skills

```sh
# add a skill from GitHub
pandra add https://github.com/trailofbits/skills/tree/main/plugins/modern-python/skills/modern-python
# add skills from a plugin (select the skills interactively)
pandra add --plugin https://github.com/DietrichGebert/ponytail/
# add skills from a plugin (select the skills explicitly)
pandra add --plugin https://github.com/obra/superpowers --exclude-skill diagnosing-superpowers
```

### Add MCP servers

```sh
# add MCP server from the MCP registry
pandra add --mcp io.github.github/github-mcp-server
```

Observe the resulting `pandra.toml`:

```toml
#:schema https://pandra.io/schemas/agent-definition/v0.schema.json
name = "python-developer"
version = "0.1.0"
description = "Add your description here"

[[instructions]]
path = "instructions.md"

[skills.modern-python]
git = "https://github.com/trailofbits/skills"
path = "plugins/modern-python/skills/modern-python"
branch = "main"

[plugins.ponytail]
git = "https://github.com/DietrichGebert/ponytail"
exclude-skills = ["ponytail-audit", "ponytail-debt", "ponytail-gain", "ponytail-help", "ponytail-review"]

[plugins.superpowers]
git = "https://github.com/obra/superpowers"
exclude-skills = ["diagnosing-superpowers"]

[mcp-servers.github]
registry = "io.github.github/github-mcp-server"
version = "2.3.0"
method = "remote"
```

### Write the instructions

The template also created an `instructions.md` file. This is where you define the personality and specialization of the agent, and how it should operate. Replace its placeholder text with your own, for example:

```
You are a python developer.
...
```

Pandra creates `pandra.lock` to pin the agent's dependencies, which makes the agent package reproducible.

### Run it

We've already seen how to run remote agents. The same run command can build and run our local agent at once:

```sh
pandra run .
```

Pandra will assemble the agent's features, prepare an agent environment, and start the agent in TUI mode (your harness's native chat interface).
You can run `/skills` and `/mcp` inside the chat and see that everything our agent defined is here, and that none of your personal configurations are.

### Build it into the local store

Earlier we used the `pull` command to register a remote agent in the local store. Similarly, the `build` command builds the agent from source into the local store so we can run it from anywhere. This time we'll also give it a memorable name for easy usage.

```sh
# Build the agent into the local store
pandra build . --name "py-dev"
# Verify
pandra agent list
# Run the agent from another directory
cd /path/to/code
pandra run py-dev
```

## Share Agents

If you're happy with the agent you've built, you can share it with others. Sharing Pandra agents is super easy - just push the agent source directory to a Git repository, and everyone with access to this repository can run the agent from there.

### Push the agent to GitHub

```sh
# Initialize a GitHub repository and publish our agent
git init
git add pandra.toml pandra.lock instructions.md
git commit -m "python-developer"
gh repo create python-developer --private --source . --push
```

### Run it from another machine

On the target machine:

```sh
# Anyone with access to the repo can run the agent
# The user runs the agents on their own harness and preferences
pandra run github.com/acme/python-developer \
    --harness pi --model deepseek/deepseek-v4.1-flash --effort "high"
```

There are more ways to share an agent, such as sharing a package archive, or sharing through OCI registries, but sharing through Git is the most straightforward way.


## Next steps

Continue learning about Pandra features in [Pandra at a glance](/glance), and go play with Pandra on your own!
