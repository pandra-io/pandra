# Continue a conversation later

Ask the example agent `reviewer` for a review, fix what it found, and later ask it to review again in the same conversation, which still holds its first review. Each run creates a [session](../run/workspaces.md#sessions), one conversation with the harness, which stays until you remove it. In the `pandra ps -a` sample, your session IDs and times differ.

## 1. Name the session

Give the run a name, so you can find the session later without its ID. `--headless` prints the answer instead of opening Claude Code's interface:

```sh
pandra run github.com/pandra-io/pandra/examples/reviewer --headless \
    --name cart-review
```

## 2. Find it again

`pandra ps -a` lists every session (shortened here):

```sh
pandra ps -a
```

```text
SESSION       NAME         AGENT                                          HARNESS      STATUS  LAST RUN   UPDATED
af729a2da7dd  cart-review  github.com/pandra-io/pandra/examples/reviewer  claude-code  idle    completed  3 seconds ago
8a7f898cddb1  -            github.com/pandra-io/pandra/examples/reviewer  claude-code  idle    completed  13 seconds ago
```

## 3. Resume it

Resume the session by its name, a unique prefix of its ID such as `af72`, or `--last` for the latest one in the current directory:

```sh
pandra resume cart-review --headless --prompt "I fixed it. Review again."
```

The resumed session keeps its agent, harness, and workspace, and reads your configuration again. Without `--headless`, on a terminal, `pandra resume` opens the harness's interface on the conversation.

[Learn more about sessions →](../run/workspaces.md#sessions)
