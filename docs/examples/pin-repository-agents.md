# Pin the agents your repository works with

::: warning Guilds, which this example uses, are [experimental](../reference/experimental.md).
:::

Declare the agents a repository works with in its guild file, pin each one, and commit both files. At the end, everyone who clones the repository `payments` fetches, approves, and runs the same three agents by short names, such as `pandra guild run reviewer`.

The example starts from the code-review agent that [Share a code-review agent with your team](share-a-team-agent.md) releases as `github.com/acme/reviewer@v1.2.0`. It adds two more agents: an implementer that `payments` keeps in `agents/implementer`, and the example agent [changelog](https://github.com/pandra-io/pandra/tree/main/examples/changelog), which writes the changelog entry for the commits since the last tag.

## 1. Declare the members

The agents a repository declares are its guild's members, each under a short name. In the checkout of `payments`, add each one with its name and its source, a path in the repository or a Git reference:

```sh
pandra guild add implementer agents/implementer
pandra guild add reviewer github.com/acme/reviewer@v1.2.0
pandra guild add changelog github.com/pandra-io/pandra/examples/changelog
```

`agents/implementer` is an agent project with its own `pandra.toml`, as [Build an agent](../build/README.md) makes one. The first `guild add` creates `pandra-guild.toml` at the root of the repository, and each `guild add` writes one member:

```toml
#:schema https://pandra.io/schemas/guild/v0.schema.json

[members.implementer]
path = "agents/implementer"

[members.reviewer]
git = "https://github.com/acme/reviewer"
tag = "v1.2.0"

[members.changelog]
git = "https://github.com/pandra-io/pandra"
path = "examples/changelog"
```

[Learn more about declaring members →](../guilds/members.md)

## 2. Pin them and commit

Each `guild add` of a member from a Git repository pins it in `pandra-guild.lock`, beside the guild file, to the commit its tag points at, or, for `changelog`, which names no tag, to the commit of the repository's default branch. It prints what each pinned agent contains, as here for the third `guild add` (output abridged). The samples on this page shorten commits and digests, and show the checkout as `/home/me/payments`:

```text
Added changelog to pandra-guild.toml
...

Pinned changelog
  Reference:             github.com/pandra-io/pandra/examples/changelog@3e5b7fe7e054...
  Digest:                sha256:37da7607a9e1...
  Description:           Writes the changelog entry for the commits since the last tag
  Runs on:               the host as you; --backend vm runs it in a VM

Needs approval:
  To approve:
    pandra agent trust github.com/pandra-io/pandra/examples/changelog@3e5b7fe7e054...
```

A `path` member such as `implementer` is not pinned: it runs as it is in each checkout.

Commit the guild file, its lockfile, and the implementer's project, and push them:

```sh
git add pandra-guild.toml pandra-guild.lock agents \
    && git commit -m "Declare the repository's agents"
git push
```

## 3. Fetch and approve on each teammate's machine

After a teammate clones `payments`, `pandra guild list` shows which members are ready to run:

```sh
pandra guild list
```

The remote members are not in their store yet:

```text
MEMBER       AGENT                                           HARNESS      MODEL      DESCRIPTION          READY  BLOCKERS
implementer  /home/me/payments/agents/implementer            claude-code  (harness)  Implements a change  ?      -
reviewer     github.com/acme/reviewer                        -            -          -                    no     agent_not_found
changelog    github.com/pandra-io/pandra/examples/changelog  -            -          -                    no     agent_not_found
?: a local project is built only when it runs; to check it now:
  pandra guild run NAME --dry-run
```

To fetch the packages the lockfile pins and approve them:

```sh
pandra guild pull
pandra guild trust
```

`guild trust` shows what each remote member contains, such as the reviewer's MCP server, and asks one question for all of them (output abridged):

```text
implementer is a local project, which needs no approval

reviewer needs approval
  Reference:             github.com/acme/reviewer@f2b606ddc4fb...
  Digest:                sha256:4d9d7a961609...
  Description:           Reviews pull requests for correctness and style
  Skills:                review, test-driven-development
  MCP servers:
    github
      Server:            io.github.github/github-mcp-server 1.4.0
      Registry:          MCP Registry, registry.modelcontextprotocol.io
...

changelog needs approval
  Reference:             github.com/pandra-io/pandra/examples/changelog@3e5b7fe7e054...
  Digest:                sha256:37da7607a9e1...
  Description:           Writes the changelog entry for the commits since the last tag
  Runs on:               the host as you; --backend vm runs it in a VM

Approving also covers later revisions of these sources that add no MCP server,
change none, pre-approve no new tool, add or change no hook, and change no
file their hooks run.
? Approve reviewer and changelog? [y/N]
```

A teammate who approved the reviewer's release before, as step 5 of the sharing example does, sees `reviewer is approved already` and is asked about `changelog` alone.

[Learn more about pinning and approving →](../guilds/pinning.md)

## 4. Run a member by name

In their checkout of `payments`, each teammate runs a member by its name; the review goes to stdout:

```sh
pandra guild run reviewer --prompt "Review my uncommitted changes." > review.md
```

Stderr starts with the commit the name stands for and the guild file it came from:

```text
reviewer: github.com/acme/reviewer@f2b606ddc4fb... (pandra-guild.toml)
Session:  f9b50f0dd031 (reviewer)
```

The commit is the one the lockfile pins, so everyone runs the same release. The harness and the model are each person's own choice for the agent `github.com/acme/reviewer` ([a member runs as its agent](../guilds/running.md#a-member-runs-as-its-agent)).

[Learn more about running members →](../guilds/running.md)

## 5. Move a member to a new release

When `github.com/acme/reviewer` releases `v1.3.0`, change the member's tag in `pandra-guild.toml`:

```toml
[members.reviewer]
git = "https://github.com/acme/reviewer"
tag = "v1.3.0"
```

Then pin it again, and commit and push the change:

```sh
pandra guild lock
git commit -am "Move reviewer to v1.3.0" && git push
```

`guild lock` pins the changed member again and keeps the other pins:

```text
implementer is a local project
  Path:  /home/me/payments/agents/implementer

Pinned reviewer
  Reference:             github.com/acme/reviewer@8b63c115febe...
  Digest:                sha256:47e86f8f89e0...
  Description:           Reviews pull requests for correctness and style
  Skills:                review, test-driven-development
...

Pinned changelog (unchanged)
  Reference:  github.com/pandra-io/pandra/examples/changelog@3e5b7fe7e054...
  Digest:     sha256:37da7607a9e1...
```

Once a teammate pulls that commit, their next `pandra guild run reviewer` fetches the new release and runs it. It asks for approval again only when the release adds or changes an MCP server or lets a skill run a new tool without asking. `v1.3.0` changes only the instructions, so the approval of step 3 covers it.

The members can also carry out work in turn, such as an implementation that the reviewer checks: [Agent workflows](../quests/README.md).
