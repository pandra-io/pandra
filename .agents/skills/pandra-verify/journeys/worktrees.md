# Worktree journeys

What a user sees from a local project in a linked Git worktree, which Pandra runs and configures under the identity of the same directory in the main worktree. The tests own the rules and these journeys do not repeat them: which paths map and which keep their own identity (`crates/pandra-git/tests/it/main_worktree.rs`), and the identity and directory each command uses (`crates/pandra-ops/tests/it/worktree_identity.rs`). These journeys show the human output of those commands in a real repository. The spec is the configuration specification's Local projects in worktrees section.

`P` is the new directory `$RUN/work/reviewer` after `pandra init` in it (`H cli ... --dir P -- init`), with a `pandra-guild.toml` of `[members.reviewer]` and `path = "."` beside its `pandra.toml`. `P` is then a repository with one commit (`git -c user.name=v -c user.email=v@example.com -c init.defaultBranch=main init -q`, `add -A`, `commit -qm first`), and `W` is its linked worktree `$RUN/work/reviewer-fix` (`git -C P worktree add -q -b fix ../reviewer-fix`). The harness's record is read for the last `start` record whose `argv` has `-p`.

## 1. A worktree takes the main worktree's settings

When the change touches how a local project's identity is worked out, or what a run, `agent inspect`, a `guild` command, or `build` shows for one.

1. In `P`, `pandra config set --agent . env.FROM main` prints `set agents."<P>".env.FROM = "main"`.
2. In `W`, `pandra run . --prompt hi --name wt` prints `VERIFY-PANDRA-OK` and `Session:  <12 hex> (reviewer)`. The start record has `cwd` `W`, `FROM` `main`, and `PANDRA_AGENT` `<P>`, and `pandra ps -a` shows `<P>` in the `AGENT` column.
3. `pandra agent inspect .` in `W` shows `Identities    <P> (built from <W>)`; in `P` it shows `Identities    <P>`, with nothing after it.
4. Write `Review the fix.` to `W/instructions.md`. `pandra run . --prompt hi --dry-run` in `W` shows `Agent       <P> (sha256:<12 hex>)`, `Workspace   <W>`, and `FROM  main  agent settings`; the same dry run in `P` shows another digest, since it builds `P`'s own files.
5. `pandra guild list` in `W` shows the member as `reviewer  <P>  Add your description here  ?  -`. `pandra guild pull`, `guild lock`, and `guild trust` in `W` each print `reviewer is a local project` and `  Path:  <W>`: the directory the member is built from, not its identity.
6. `pandra build` in `P` prints `Built reviewer 0.1.0`. `pandra build` in `W`, whose `instructions.md` step 4 changed, so that its package differs from `P`'s, then exits 1 with `error: the local name reviewer is in use: it names the stored package sha256:...; to keep it, store the package under another name with `pandra build --name OTHER``, then `  To store the package as reviewer, moving the name if it names another package:` and `    pandra build --name reviewer`: the worktree's directory is not the main worktree's and has no build yet, so the name is not free and does not move. `pandra agent list` is as before. `pandra build --name reviewer-fix` in `W` prints `Built reviewer-fix 0.1.0`, and `pandra agent list` shows two rows, whose `NAME` is `reviewer` and `reviewer-fix`. `pandra build` in `W` again prints `Built reviewer-fix 0.1.0 (unchanged)`: the directory keeps the name of its last build.
7. **A worktree another user's `.git` file marks.** This step and the next need root, which can give a file to another user; run as any other user, they are `manual`. `chown 65534 "$W/.git"` gives the worktree's `.git` file to the user 65534, and `git config --global --add safe.directory '*'` with `HOME=$RUN/home` lets `git` read it, so the build succeeds: `pandra agent inspect .` in `W` now shows `Identities    <W>`, with nothing after it, since Pandra counts a repository another user owns as none and reads no `safe.directory`. Remove the line again (`git config --global --unset-all safe.directory` with the same `HOME`), since the next step needs `git` to refuse.
8. **Git's refusal stays a refusal.** `F=$RUN/work/foreign` is a repository (`git init -q -b main`) with `F/agents/reviewer` after `pandra init` there, committed (`git add -A`, `git -c user.name=v -c user.email=v@example.com commit -qm foreign`), then `chown -R 65534 "$F/.git"`. It needs Git 2.35.2 or later, the first with the ownership check (`git --version`). `pandra build` with `--dir "$F/agents/reviewer"` exits 1 with Git's message, which contains `dubious ownership`, and `pandra agent list` is as before. `pandra run reviewer --worktree --dry-run --prompt hi` with `--dir "$F"` exits 0 with `Workspace   new Git worktree`, and its `Checked when the run starts:` line names `the worktree's repository and branch`, which the dry run leaves out when it finds no repository. `pandra run reviewer --worktree --prompt hi` with `--dir "$F"` exits 1 with Git's `dubious ownership` message, and `pandra ps -a` shows no new session.

## 2. A quest's own worktree

When the change touches the quest's workspace, `quest remove`, `quest run --detach`, or the removal of a quest's sessions. This is also the journey of a quest's hand-over to its detached owner, which the detached journey of `output.md` covers only for runs. The tests own the removal rules (`crates/pandra-ops/tests/it/quest/removal.rs` and `quest/remove.rs`); this journey shows the terminal and a real repository. The spec is the quest specification's sections The quest's workspace and Removing a quest.

Setup: `P` is `$RUN/work/app` after `pandra init` in it, a repository with one commit as above, which holds this `pandra-guild.toml`:

```toml
[members.coder]
path = "."

[quests.nightly]
path = "quests/nightly"
```

and the quest file `quests/nightly/quest.toml`:

```toml
[[steps]]
name = "prepare"
run = "git log --oneline -1"
[[steps]]
name = "implement"
member = "coder"
prompt = "hi"
```

1. In `P`, under `--pty`, `pandra quest run nightly --worktree` exits 0. The terminal shows `nightly: 2 steps, 0 checks (pandra-guild.toml)`, the member list, `[prepare] $ git log --oneline -1`, `[prepare] <short commit> first`, `[implement]   Session:  <12 hex> (coder)`, `VERIFY-PANDRA-OK`, and last `Workspace:  <data>/workspaces/<12 hex>`. `git -C P worktree list` shows that directory on `[pandra/<12 hex>]`, the same 12 hex digits as the quest's ID in `pandra guild ps -a`, and the start record has that directory as its `cwd`. The same with `-q` shows no member list, no `Session:` field, and no `Workspace:` field.
2. In `P`, under `--pty`, `quest=$(pandra quest run nightly --worktree --detach)`: the terminal shows the lines before the hand-over and nothing after the ID. `pandra quest wait "$quest"` prints `VERIFY-PANDRA-OK`. `pandra quest remove "$quest"` prints `Removed quest <full ID> (nightly)` and exits 0; `git -C P worktree list` and `git -C P branch --list 'pandra/*'` no longer show it, and `pandra guild ps -a` lists none of its sessions.
3. In a new repository with no commit (`git init` only, after `pandra init` in it, with the same guild file and quest file), under `--pty`, `pandra quest run nightly --worktree --detach` exits 1 with the `--worktree needs a commit to start from` error on the terminal and prints no ID; `ls <data>/quests <data>/workspaces` shows nothing new.

## 3. A quest whose record is of an older form

When the change touches how quest records are read or how quests are removed or pruned.

This journey writes Pandra's record by hand, on purpose: an older Pandra wrote it. The tests own the warning, the errors, and their steps (`crates/pandra-ops/tests/it/quest/older_form.rs` and `crates/pandra-cli/tests/it/quest/remove.rs`), and for a session whose record is of an older form, with the step that drops its worktree from a data directory whose path has a space (`crates/pandra-ops/tests/it/remove_unreadable.rs` and `crates/pandra-cli/tests/it/sessions.rs` `an_older_session_s_worktree_drops_with_the_printed_step`); this journey shows that the user's repository keeps the quest's worktree and branch after `quest remove --force`, and that the session's own removal later takes both. The spec is the quest specification's Removing a quest section.

Setup: journey 2's, with `P=$RUN/work/app` holding its `pandra-guild.toml` and `quests/nightly/quest.toml`, and `D=$RUN/data/pandra`.

1. `H cli "$RUN" quest --dir "$P" --pty -- quest run nightly --worktree` exits 0. `H cli "$RUN" quests --dir "$P" -- quest list -a --json`; `Q=$(jq -r '.quests[0].quest_id' "$RUN"/evidence/*-quests/stdout)`, `SHORT=$(printf %s "$Q" | cut -c1-12)`, and `W=$D/workspaces/$SHORT`. `H cli "$RUN" ids --dir "$P" -- ps -a --json`; `S=$(jq -r '.sessions[0].session_id' "$RUN"/evidence/*-ids/stdout)`. `git -C "$P" worktree list` shows `$W` on `[pandra/$SHORT]`.
2. `R=$D/quests/$Q/quest.json`; `jq 'del(.definition)' "$R" > "$R.new" && mv "$R.new" "$R"`.
3. `H cli "$RUN" rm --dir "$P" -- quest remove --force "$Q"` prints `Removed quest $Q`. `find "$D/quests" "$D/locks" | sort` has no `$Q`. `git -C "$P" worktree list` still shows `$W` on `[pandra/$SHORT]`, and `git -C "$P" branch --list 'pandra/*'` prints `+ pandra/$SHORT`, the `+` marking a branch checked out in a linked worktree.
4. `H cli "$RUN" session --dir "$P" -- session remove "$S"` prints `Removed session $S`. `git -C "$P" worktree list` lists only `$P`, `git -C "$P" branch --list 'pandra/*'` prints nothing, and `find "$D/workspaces" -maxdepth 1` has no `$SHORT`.
5. Run step 1 again with the labels `quest2`, `quests2`, and `ids2`, which gives `Q2`, `SHORT2`, `W2`, and `S2`. `echo note > "$W2/notes.md"`, and `R2=$D/quests/$Q2/quest.json`; `jq 'del(.definition)' "$R2" > "$R2.new" && mv "$R2.new" "$R2"`. `H cli "$RUN" sp --dir "$P" -- session prune --yes` exits 0 and prints `skipped <first 12 hex of $S2>: its workspace may hold work`. `find "$D/quests" | sort` has no `$Q2`: prune removed the quest by its ID alone. `git -C "$P" worktree list` still shows `$W2` on `[pandra/$SHORT2]`, and `$W2/notes.md` exists. `H cli "$RUN" rm2 --dir "$P" -- session remove --force "$S2"` prints `Removed session $S2`, and `git -C "$P" worktree list` then lists only `$P`.
