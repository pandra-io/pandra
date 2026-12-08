# Get the new version of an agent you run

You run the example agent `reviewer` from its repository's default branch, and a change its author pushes reaches you only when you pull again ([a run fetches only what your store lacks](../share/pulling.md#a-run-fetches-only-what-your-store-lacks)).

## 1. Pull again

```sh
pandra pull github.com/pandra-io/pandra/examples/reviewer
```

When the branch has not moved and the copy in your store passes Pandra's checks, the first line says `(unchanged)`:

```text
Pulled reviewer 0.1.0 (unchanged)
  Reference:             github.com/pandra-io/pandra/examples/reviewer
  Digest:                sha256:b183c2074e911b2f5494184924dc41b72a45916693569d1c2a0cb14256f95b0a
  ...

Approved (approved on 2026-12-07)
```

If the copy in your store fails Pandra's checks, the pull builds the agent again instead, even when the branch has not moved. If Pandra cannot open the copy's files and the branch has not moved, the pull fails with `io_error` ([a stored package cannot be read](../reference/troubleshooting.md#a-stored-package-cannot-be-read)).

## 2. See whether your approval still holds

When the branch has moved, the pull shows the new revision's contents, and its last block says whether your approval still holds:

- `Covered by the approval of ...`: the new revision adds no MCP server, changes none, pre-approves no new tool, adds or changes no hook, and changes no file its hooks run, so it runs without asking.
- `Needs approval:` followed by the changes and the `pandra agent trust` command: the next run asks you again, so check what changed before you approve it.

The next `pandra run reviewer`, or `pandra run github.com/pandra-io/pandra/examples/reviewer`, runs the new revision.

## 3. Stay on one revision instead

To stay on a revision until you choose to move, pull the agent by a tag or a full commit, such as `github.com/pandra-io/pandra/examples/reviewer@<full-commit>`. The pull replaces the default branch as the installed version, so `pandra run reviewer` runs that revision until you pull or run another reference of the agent, such as the one without `@`.

[Learn more about pulling agents →](../share/pulling.md)
