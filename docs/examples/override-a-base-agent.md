# Build on another agent and change part of it

Make `my-reviewer`, your own version of the example agent `reviewer`, with one house rule added and the `context7` MCP server left out. Your agent builds on `reviewer` as its [base](../build/base.md), so it keeps everything else that `reviewer` has.

The finished agent is the example agent [my-reviewer](https://github.com/pandra-io/pandra/tree/main/examples/my-reviewer). It names its base by path, `../reviewer`, because it is in the same repository as `reviewer`; your agent is in a repository of its own, so it names the base by its Git repository ([agents that share a repository](../build/base.md#agents-that-share-a-repository)).

## 1. Name the base

Create the project and add `reviewer` as its base:

```sh
mkdir my-reviewer && cd my-reviewer
pandra init
pandra add --base github.com/pandra-io/pandra/examples/reviewer
```

`pandra add --base` prints what your agent inherits from `reviewer`: its `inherited:` list names the instructions, the prompt, the skill `ponytail-review`, and the MCP server `context7`.

::: details What `pandra add --base` prints

```text
Added `[base]` to pandra.toml and updated pandra.lock.
  pinned base from https://github.com/pandra-io/pandra/examples/reviewer (commit 77cde02121bb)

Base https://github.com/pandra-io/pandra/examples/reviewer
  inherited:
    instructions         followed by this project's 1 entry
    prompt
    skills               ponytail-review
    MCP servers          context7

MCP servers the base brings:
  context7 (new)
    Server:    io.github.upstash/context7 4.9.7
    Registry:  MCP Registry, registry.modelcontextprotocol.io
               the registry serves this entry (checked when fetched)
    URL:       https://mcp.context7.com/mcp
```

:::

## 2. Change what differs

Your `instructions.md` follows the base's instructions, so write the house rule there:

```sh
echo 'Flag every SQL query built with string formatting.' > instructions.md
```

To leave out the server, add `exclude-mcp-servers` to `[base]` in `pandra.toml`:

```toml
# pandra.toml
[base]
git = "https://github.com/pandra-io/pandra"
path = "examples/reviewer"
exclude-mcp-servers = ["context7"]

[[instructions]]
path = "instructions.md"
```

## 3. Check the result

`pandra agent inspect .` ends with what the base gives and what your project leaves out (shortened here):

```sh
pandra agent inspect .
```

```text
Base https://github.com/pandra-io/pandra/examples/reviewer (sha256:b183c2074e91)
  inherited:
    instructions         followed by this project's 1 entry
    prompt
    skills               ponytail-review
  left out:
    MCP server context7   exclude-mcp-servers (pandra.toml:9)
```

`pandra run .` now runs the reviewer with your rule. The base follows the default branch, so `pandra lock --upgrade --base` takes its newest commit.

[Learn more about building on another agent →](../build/base.md)
