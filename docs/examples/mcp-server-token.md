# Give an MCP server a token

The example agent `spec-checker` has an MCP server, `notion`, that needs a Notion token in its required input `token`. Keep your token in the OS keychain and give it to that server only. The token stays out of your configuration file and your shell history. The agent must be in your store, so if you have not run it yet, fetch it with `pandra pull github.com/pandra-io/pandra/examples/spec-checker`.

You need the API token of a Notion connection that can read your spec pages, and an `npx` that starts the server: the [spec-checker example](https://github.com/pandra-io/pandra/tree/main/examples#spec-checker) says how to create the connection and check `npx`.

## 1. Store the token

Register a [logical secret](../secrets/README.md), a name for where the token lives, and type the token when Pandra asks; the input is hidden:

```sh
pandra config secret set notion-token --keychain
```

On Linux, the keychain needs GNOME Keyring or KWallet. To read the token from 1Password, a file, or a command instead, register it with another source flag of `pandra config secret set`, such as `--1password` or `--file`; [secret stores](../secrets/stores.md) lists them.

## 2. Give it to the server

Assign the secret to the server's input. The command also allows the server to receive it:

```sh
pandra config mcp set notion \
    --agent github.com/pandra-io/pandra/examples/spec-checker \
    --server notion --secret token=notion-token
```

```text
Allowed MCP server "notion" of github.com/pandra-io/pandra/examples/spec-checker to receive its inputs
  Server:   npm package @notionhq/notion-mcp-server 2.6.1
  Command:  npx
  Args:     -y @notionhq/notion-mcp-server@2.6.1
  Inputs:   token  <- secret notion-token (keychain pandra/notion-token)
```

A server that wants a whole header, such as GitHub's `Bearer <token>` in `Authorization`, also takes `--format Authorization='Bearer {}'`. Your configuration file now says where the token is, never the token:

```toml
# ~/.config/pandra/config.toml (excerpt)
[secrets.notion-token]
keychain = { service = "pandra", account = "notion-token" }

[mcp.notion]
inputs.token = { secret = "notion-token" }

[agents."github.com/pandra-io/pandra/examples/spec-checker"]
mcp.notion = "notion"
```

The next run of the agent gives the token to `notion` in the environment variable `NOTION_TOKEN`, and `pandra config show --agent github.com/pandra-io/pandra/examples/spec-checker` shows where each input of its servers comes from.

[Learn more about allowing servers →](../mcp-servers/allowing.md)
