# Pulling agents

## Pulling an agent

`pandra pull` brings a remote agent into your store, from a Git repository or an OCI registry, and prints what it fetched with the approval summary that Pandra also shows before the agent first runs ([trusting agents](../run/trust.md)):

```text
$ pandra pull github.com/acme/reviewer@v1.2.0
Pulled reviewer 1.2.0
  Reference:             github.com/acme/reviewer@v1.2.0
  Digest:                sha256:4f2a9c1e7b3d...
  Description:           Reviews pull requests
  ...

Needs approval:
  To approve:
    pandra agent trust github.com/acme/reviewer@355646afef4f9d23761b74db16956f606a17ecb9
```

The last block says where the package stands, in one of three forms:

- The package is approved:

  ```text
  Approved (approved on 2026-11-02)
  ```

- The package is a new revision of an approved source that adds no MCP server, changes none, pre-approves no new tool, adds or changes no hook, and changes no file its hooks run, so the earlier approval covers it:

  ```text
  Covered by the approval of github.com/acme/reviewer (approved 4f2a9c1e7b3d on 2026-11-02)
  ```

- The package is not approved yet, or changed in a way that asks again. The block starts with `Needs approval:`, lists the changes, and ends with the command that approves, as in the sample above.

Pulling only fetches: it never asks a question and never approves, so pulling an agent to look at it is safe, and an AI agent can do it for you. `pandra agent inspect`, `pandra config setup`, `pandra run --dry-run`, and `pandra sync` work on a pulled package before you approve it.

## A run fetches only what your store lacks

You do not need to pull an agent before you run it: `pandra run` of a remote reference installs it, as `pandra pull` does ([running a pulled agent](#running-a-pulled-agent)). A run of the reference you installed fetches nothing, whether the reference names a branch, a tag, a commit, a digest, or no ref at all. To pick up new commits on a branch, or a tag that moved, pull the reference again. A [dry run](../run/starting.md#dry-runs) fetches no remote agent, so pull one that your store does not hold before you preview it.

## Running a pulled agent

`pandra pull` installs the agent: your store keeps one installed version of each agent, and a run finds it by the name `pull` printed, without fetching again:

```sh
pandra run reviewer --prompt "Review PR 12."
```

Pulling another tag, branch, or commit of the same agent replaces the installed one, a downgrade included, and the pull says what it replaced:

```text
$ pandra pull ghcr.io/acme/reviewer:2.0.0
Pulled reviewer 2.0.0
  Reference:             ghcr.io/acme/reviewer:2.0.0
  Digest:                sha256:e7b4d859fd71...
  Replaced:              ghcr.io/acme/reviewer:1.0.0 1.0.0
  ...
```

A local name that you gave with `pandra build` or `pandra agent load` comes first. A guild's members and a project's base are not installed: pull one to run it by its name. When a name runs no agent or several, run the agent by its full reference ([a name runs no agent, or several](../reference/troubleshooting.md#a-name-runs-no-agent-or-several)).

## Managing your store

```sh
# one row per installed agent or local name, with whether its package is ready to run
pandra agent list
# also the pins of guilds and projects, each with its lockfile
pandra agent list --all
# what it contains, and whether it is approved
pandra agent inspect github.com/acme/reviewer@v1.2.0
# approve it, and later revisions that add nothing
pandra agent trust github.com/acme/reviewer@v1.2.0
# withdraw the approval of the source
pandra agent untrust github.com/acme/reviewer
# remove the installed agent from the store
pandra agent remove github.com/acme/reviewer@v1.2.0
# unused environments, caches, and cached downloads
pandra system prune
```

The `BLOCKERS` column of `pandra agent list` names what stops a package from running, such as `package_not_approved` or `input_missing` ([what a run checks](../run/starting.md#what-a-run-checks)).

A package whose files fail Pandra's checks has the blocker `store_corrupt`, and one whose files Pandra cannot open fails with `io_error`. [A stored package cannot be read](../reference/troubleshooting.md#a-stored-package-cannot-be-read) gives the fix for each.

When Pandra cannot use one of its records of your agents, such as one an earlier version wrote, `pandra agent list` warns about it or shows the blocker `record_invalid`. [A store record cannot be used](../reference/troubleshooting.md#a-store-record-cannot-be-used) gives the fix.

Your store keeps a package while the installed reference, a local name, a lockfile's pin, or a session holds it. When a pull replaces the installed reference, or pulls a tag or branch that moved, Pandra deletes the old package unless something else holds it. To keep a revision beside the one you installed, add it to a guild with `pandra guild add` and run it with `pandra guild run`.

`pandra agent remove` removes an installed agent or a local name, as `docker image rm` removes a tag, and the package goes with the last thing that holds it. It never removes a guild's or a project's pin, except that `--force` removes the pins with the record of a remote agent that an earlier version of Pandra wrote in a form this version cannot use. Your agent settings stay, and the approval goes as [approving an agent](../run/trust.md#approving-an-agent) says. When the removal leaves nothing of the agent and your configuration file still holds its settings, the output names the commands that remove them, such as `pandra config unset agents.notes`.
