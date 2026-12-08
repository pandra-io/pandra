# Example agents

Each directory here is an agent project: a `pandra.toml` with the files it names. Run one straight from GitHub, from any directory, without cloning this repository. The first run of an agent shows what it contains and asks you to approve it.

| Agent | What it does |
| --- | --- |
| [hello-world](hello-world/) | Greets you with a card that shows Pandra delivered its instructions, its skill, and its prompt. |
| [python-developer](python-developer/) | Writes typed, tested Python code: the agent the [Quickstart](../docs/quickstart.md) builds, with skills from trailofbits, ponytail, and superpowers, and GitHub's MCP server. |
| [reviewer](reviewer/) | Reviews the changes in your repository, built from widely recommended parts: Karpathy's coding guidelines, the ponytail-review skill, and the Context7 MCP server. |
| [spec-checker](spec-checker/) | Checks the changes in your repository against the spec pages you keep in Notion, through Notion's own MCP server, which needs a token. |
| [changelog](changelog/) | Writes the changelog entry for the commits since the last tag, grouped by kind. |
| [my-reviewer](my-reviewer/) | Your own version of reviewer: builds on it as its base, adds one house rule, and leaves out its Context7 server. |

## hello-world

The smallest agent that uses every part a definition usually has: instructions (`instructions.md`), one skill (`skills/greet`), and a prompt (`prompts/initial.md`). It reads and changes nothing in the workspace.

Run it headless. The agent's prompt is the message, so no `--prompt` is needed, and the answer goes to stdout:

```sh
pandra run github.com/pandra-io/pandra/examples/hello-world --harness claude-code
```

The answer looks like this, with your directory's name and the harness filled in:

```text
+----------------------------------+
|  Beep from Pandra!               |
+----------------------------------+
Workspace: my-project
Harness:   Claude Code

Hope my-project is treating you well today, Boop!

-- hello-world agent
```

Each part of the answer shows that one part of the agent arrived:

- "Beep" and "Boop" are words of a made-up language that only the skill defines, and the prompt, `Say hello.`, does not name the skill, so they show that the harness loaded the skill and chose it by its description.
- The last line comes from the instructions.
- The answer itself shows that the prompt was sent.

To check that `--prompt-append` reaches the agent, ask for the sentence in another language:

```sh
pandra run github.com/pandra-io/pandra/examples/hello-world --harness claude-code \
    --prompt-append "Write the sentence in Japanese."
```

## python-developer

The agent that [Build Agents](../docs/quickstart.md#build-agents) in the Quickstart builds, with its instructions written: the `modern-python` skill of trailofbits, the skills of the ponytail and superpowers plugins, and GitHub's MCP server, pinned in `pandra.lock`. GitHub's server connects only once you give it a token, as [Agent configuration](../docs/glance.md#agent-configuration) shows.

Run it in the project to change, with the task as the prompt:

```sh
cd ~/src/my-project
pandra run github.com/pandra-io/pandra/examples/python-developer --harness claude-code \
    --prompt "Add a function that returns the n-th Fibonacci number, with a test."
```

## reviewer

A code reviewer for the repository you run it in. It reads the uncommitted changes, or the last commit when there are none, and reports what is wrong with them, most severe first, each finding with its `path:line` and a suggested fix. It never changes your files.

It is made of parts that many coding-agent setups recommend, each pinned in `pandra.lock`:

| Part | Source | What it adds |
| --- | --- | --- |
| Instructions | [`CLAUDE.md`](https://github.com/forrestchang/andrej-karpathy-skills/blob/2c606141936f1eeef17fa3043a72095b4765b9c2/CLAUDE.md) of forrestchang/andrej-karpathy-skills, at a commit | Karpathy's guidelines against common LLM coding mistakes: hidden assumptions, overcomplication, and changes nobody asked for |
| Instructions | `instructions.md` | What to review, the form of the review, and that a headless run states its assumptions instead of asking |
| Skill | [`ponytail-review`](https://github.com/DietrichGebert/ponytail/tree/v5.3.3/skills/ponytail-review) of DietrichGebert/ponytail, at `v5.3.3` | A review in order of importance: correct, safe, holds under load, tested, fast, lean |
| MCP server | [`io.github.upstash/context7`](https://github.com/upstash/context7) 4.9.7, remote | Current documentation of the libraries a change uses, so the reviewer checks an API instead of guessing |
| Prompt | `prompts/initial.md` | "Review the uncommitted changes in the workspace. If there are none, review the last commit." |

Run it headless from inside the repository to review:

```sh
cd ~/src/my-project
pandra run github.com/pandra-io/pandra/examples/reviewer --harness codex > review.md
```

To review something else, replace the agent's prompt:

```sh
pandra run github.com/pandra-io/pandra/examples/reviewer --harness codex \
    --prompt "Review the changes since main."
```

Context7 works without an API key, within its rate limits for anonymous use. To use a key, supply it as the server's `Authorization` input ([supplying values to servers](../docs/mcp-servers/README.md#supplying-values)).

## spec-checker

A spec checker for the repository you run it in. It reads the uncommitted changes, or the last commit when there are none, and the spec pages you keep in Notion, and reports where they differ, each finding with its `path:line` and the page it comes from. It never changes your files, and it never creates or changes a Notion page.

Its MCP server, `notion`, is Notion's local server, the npm package [`@notionhq/notion-mcp-server`](https://www.npmjs.com/package/@notionhq/notion-mcp-server) 2.6.1, which `npx` runs, so the agent needs Node.js. The package is not in the MCP Registry. The registry's only Notion entry is Notion's remote server, which signs in only with OAuth, and Pandra does not support OAuth yet. So `pandra.toml` declares the token the package reads, as a required secret input that reaches the server in the environment variable `NOTION_TOKEN` ([MCP servers in a definition](../docs/build/components.md#mcp-servers)). The package's README says that Notion no longer actively maintains this local server and may retire it in favor of the remote one.

The token is a required input. A run on a terminal asks for it, and a run without a terminal, such as in CI or a script, stops before the harness starts:

```text
error: github.com/pandra-io/pandra/examples/spec-checker cannot start: 1 problem
  MCP server "notion" of github.com/pandra-io/pandra/examples/spec-checker needs input "token" (secret), which is not configured.
    Server:   npm package @notionhq/notion-mcp-server 2.6.1
    Command:  npx
    Args:     -y @notionhq/notion-mcp-server@2.6.1
    Input:    token (secret): API token of a Notion connection (ntn_...) that can read your spec pages
...
```

To give the agent a token:

1. At [app.notion.com/developers/connections](https://app.notion.com/developers/connections), on the **Developer connections** tab, select **New connection**, name it, choose **API token** as the **Authentication method**, and select **Create connection**. Only a workspace owner can create one.
2. On the connection's **Configuration** tab, check only **Read content** among the content capabilities, so the token cannot change a page, and set the user capabilities to **No user information**.
3. On its **Content access** tab, select **Edit access** and add your spec pages, or add the connection from a page's **•••** menu, under **Connections**, **+ Add connection**. Access to a page covers its child pages. The agent reads only these pages, and a page you leave out causes no error: the agent does not find it.
4. Copy the **API token** from the **Configuration** tab. It starts with `ntn_`. Give it to the server's input `token`, as [Give an MCP server a token](../docs/examples/mcp-server-token.md) does with the keychain. A token from the **Personal access tokens** tab does not replace it, because that token reads everything you can read and has no read-only choice.

Before the first run, check that your `npx` starts the server. The command prints the server's options:

```sh
npx -y @notionhq/notion-mcp-server@2.6.1 --help
```

If it fails, fix your Node.js installation first. Without a working `npx`, a headless run stops before it sends the prompt, with `required MCP server "notion" ... did not connect`. A TUI run opens anyway, shows the server as failed, and the agent says that it cannot check.

Then run it headless from inside the repository to check:

```sh
cd ~/src/my-project
pandra run github.com/pandra-io/pandra/examples/spec-checker --harness claude-code > spec-check.md
```

To check against one page only, add it to the agent's prompt:

```sh
pandra run github.com/pandra-io/pandra/examples/spec-checker --harness claude-code \
    --prompt-append "Read only the page Payments API."
```

## changelog

Writes the changelog entry for the repository you run it in: the commits since the last tag, or every commit when the repository has no tag, read with `git log` and grouped by kind (Added, Changed, Deprecated, Removed, Fixed, Security). It prints the entry and changes no files. It has instructions and a prompt and no MCP servers, so it needs no configuration.

Run it headless from inside the repository:

```sh
cd ~/src/my-project
pandra run github.com/pandra-io/pandra/examples/changelog --harness claude-code > entry.md
```

To cover another range, replace the agent's prompt:

```sh
pandra run github.com/pandra-io/pandra/examples/changelog --harness claude-code \
    --prompt "Write the changelog entry for the commits since v1.2.0."
```

## my-reviewer

The finished agent of [Build on another agent and change part of it](../docs/examples/override-a-base-agent.md): reviewer with one house rule, "Flag every SQL query built with string formatting.", and without its `context7` MCP server. Its `pandra.toml` names reviewer as its [base](../docs/build/base.md) and leaves the server out, and its `instructions.md` holds the rule, which follows reviewer's instructions:

```toml
# pandra.toml (excerpt)
[base]
path = "../reviewer"
exclude-mcp-servers = ["context7"]

[[instructions]]
path = "instructions.md"
```

The recipe names its base by its Git repository, as an agent in another repository does. This one names it by path, because both agents are in this repository: when you run my-reviewer from GitHub, Pandra takes reviewer from the same commit ([agents that share a repository](../docs/build/base.md#agents-that-share-a-repository)).

Run it as you run reviewer:

```sh
cd ~/src/my-project
pandra run github.com/pandra-io/pandra/examples/my-reviewer --harness codex > review.md
```

## Running from a branch or a clone

To run an agent as it is on another branch or at a tag, add `@` and the ref:

```sh
pandra run github.com/pandra-io/pandra/examples/hello-world@main --harness claude-code
```

From a clone of this repository, run the local copy instead:

```sh
pandra run ./examples/hello-world --harness claude-code
```
