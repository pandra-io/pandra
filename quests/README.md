# The mutants and tidy quests

Two quests that [`pandra-guild.toml`](../pandra-guild.toml) names work through the pull requests `main` merged, so they need no request:

- [`mutants`](mutants/README.md) runs cargo-mutants on one pull request a run and writes tests for the mutants no test catches.
- [`tidy`](tidy/README.md) merges duplicates, deletes dead code, and fixes stale pages, up to 5 pull requests a run.

Each run claims the next pull requests that its quest's ledger has no row for, so runs can overlap. A scheduled session runs each quest as [Run a quest](#run-a-quest) says.

## The ledgers

Each quest has a ledger on the branch `ledger`: [`mutants.csv`](https://github.com/pandra-io/pandra/blob/ledger/mutants.csv) and [`tidy.csv`](https://github.com/pandra-io/pandra/blob/ledger/tidy.csv), which GitHub shows as tables. A ledger has a row for each commit of `main` that a run claimed, after a `skipped` first row.

| Column | Holds |
|---|---|
| `pr` | The pull request's number, or nothing for a commit pushed without one. |
| `commit` | The commit on `main`, by its first 12 characters. |
| `status` | `running` while a run works on it, then the run's `clean`, `changed`, `blocked`, or `failed`. A `skipped` row is a commit no run claims, such as the first row, after which the quest starts. |
| `run` | The run's quest, by the first 12 characters of its ID, as `pandra quest logs` takes it. |
| `report` | The run's pull request or issue, as `#N`. |
| `started`, `finished` | When the run claimed the row and when it recorded its status, in UTC. |

[`ledger.sh`](ledger.sh) writes both ledgers:

- The quest's `range` step runs `quests/ledger.sh QUEST claim`, QUEST being `mutants` or `tidy`. It claims the oldest commits of `main` after the first row that have no row, one for `mutants` and up to 5 in a row for `tidy`, pushes them as `running`, and moves the quest's workspace to the commit of `main` it read.
- The session records the run's outcome with `quests/ledger.sh QUEST record RUN STATUS [#N]` when the run ends.
- A row stays `running` while its run's quest runs, or is interrupted on the machine that ran it, since the session carries the quest on. Once the session that ran it is gone, and the quest with it, the owner runs `quests/ledger.sh QUEST release RUN`, which removes the run's rows, so the next run claims those commits again.
- A `blocked` or `failed` row is never claimed again, so its pull requests wait until the owner fixes the cause and releases the run.

## Run a quest

A scheduled session runs QUEST, `mutants` or `tidy`, every few hours. It gives every issue it opens a type and labels as the root [`AGENTS.md`](../AGENTS.md#issues) says. Each run has its own directory `W` for its files:

1. Build and install pandra from the checkout, without signing in to Codex. For either quest, when `cargo mutants --version` fails, install cargo-mutants with `cargo install --locked cargo-mutants`, and check that `python3 -c 'import tomllib'` succeeds: each quest's `fence` check parses `.cargo/mutants.toml` with Python 3.11 or later, and the tidier lists mutants to show that an `exclude_re` entry matches none.
2. Create `W` with `mkdir -p ~/pandra-work && mktemp -d ~/pandra-work/QUEST-XXXXXX`, which prints its path, and use that path as `W` in each later command. For `tidy`, write the open `flaky` issues to `$W/flaky.md`, or "No open flaky issue." when there are none.
3. From the main checkout on `origin/main`, so the checks are `main`'s, start the quest in a new worktree, then wait for it in the background. Run the wait again while `running` in `$W/quest.json` is `true`, and when the harness stopped it, as at a worker restart. The worktree's branch is `pandra/` followed by the first 12 characters of the quest's ID. For `mutants`:

   ```bash
   pandra quest run mutants --worktree --detach > "$W/quest-id"
   pandra quest wait --json --history --timeout 110m "$(cat "$W/quest-id")" > "$W/quest.json"
   ```

   For `tidy`, start it with the flaky issues as its request:

   ```bash
   pandra quest run tidy --worktree --detach --prompt - < "$W/flaky.md" > "$W/quest-id"
   ```

4. With RUN as `$(cut -c1-12 "$W/quest-id")` and BRANCH as `pandra/RUN`, act on the quest's `outcome` in `$W/quest.json`, as the cases below say. BASE and END are the range the run claimed, and MAIN the commit of `main` its branch starts at, which the `range` step answered:

   ```bash
   jq -r '[.history[] | select(.step == "range" and .answer != null)] | last | .answer.data | "\(.base) \(.end) \(.main)"' "$W/quest.json"
   ```

   - `interrupted`, as when its process died at a worker restart: carry it on under the same ID from the main checkout, where step 3 started it, wait for it, and act on the new `$W/quest.json` as this step says, each time it is interrupted:

     ```bash
     pandra quest resume --detach --json RUN > "$W/resume.json"
     pandra quest wait --json --history --timeout 110m RUN > "$W/quest.json"
     ```

     When `quest resume` fails, it changed nothing, and `jq -r .error.code "$W/resume.json"` names why. For `quest_busy` or `quest_completed`, another process carries the quest or carried it to its end: wait for it as above. For any other code, open an issue labelled QUEST with the error, RUN, and the command `quests/ledger.sh QUEST release RUN` that frees its rows, or comment on the open one, and stop.
   - `failed` in the `range` step with "main has no commit the ledger has no row for.": other runs claimed every new commit first. Remove the quest with `pandra quest remove RUN`, and stop.
   - `failed`, and the ledger has no row of RUN (`git fetch origin ledger && git show FETCH_HEAD:QUEST.csv`): open an issue labelled QUEST with the error, or comment on the open one, and record nothing.
   - `failed`, with rows of RUN: the report is the quest's `error`, its `code` and `message` in `$W/quest.json`. When the member answered before the quest failed, add the `summary` and `issues` of its last answer, which this command prints, or `null` when it never answered:

     ```bash
     jq '[.history[] | select((.step == "write" or .step == "tidy") and .answer != null)] | last | .answer.data' "$W/quest.json"
     ```

     When the `range` step never answered, as when the claim pushed its rows and then failed, BASE, END, and MAIN print `null null null`: open an issue labelled QUEST with the report instead of a pull request. Otherwise, when BRANCH has commits after MAIN, push it as `QUEST/RUN` (`git push origin BRANCH:refs/heads/QUEST/RUN`) and open a draft pull request into `main` with the report. Otherwise, open an issue labelled QUEST with it, or comment on the open one. End either with `quests/ledger.sh QUEST release RUN`, which the owner runs once the cause is fixed, and record `failed` with its number.
   - `input_required`: the mutation tester or the tidier answered `blocked`, which stops the quest before its checks. The report is that answer, `answer.data` in `$W/quest.json`. When BRANCH has commits after MAIN, push it as `QUEST/RUN` (`git push origin BRANCH:refs/heads/QUEST/RUN`) and open a draft pull request into `main` with the report's `summary`. Otherwise, open an issue labelled QUEST with it, or comment on the open one. End either with `quests/ledger.sh QUEST release RUN`, which the owner runs once the cause is fixed, and record `blocked` with its number. The quest keeps waiting for an answer, and `pandra session prune` leaves it and its sessions, so after recording the row, remove it with `pandra quest remove RUN`. When that fails with `workspace_protected`, because the quest's worktree holds work, such as an uncommitted change or a commit that no other branch or remote-tracking ref has, leave the quest as it is and say so, with the worktree's path, in a comment on the pull request or the issue.
   - `completed`, for `mutants` with `answer.text` `None.`: no mutant was missed. Record it `clean`, and start the next run at once, from step 2.
   - `completed`, otherwise: act on `answer.data.outcome`, the report's, whose fields this step and step 5 name:
     - `clean`: record it.
     - `changed`: first run `git fetch origin main` and merge `origin/main` into BRANCH in the quest's worktree, because `main` has moved since MAIN. Resolve a conflict by keeping both sides' intent, fitting the run's commits to what `main` changed. Then run `cargo xtask check` on BRANCH, and `python3 quests/exclude-order.py < .cargo/mutants.toml`, which prints nothing when the merge left the `exclude_re` list of `.cargo/mutants.toml` in order and otherwise the moves that put it back. Fix what either names, and run both again after each fix. Push BRANCH as `QUEST/RUN`, open a draft pull request into `main` with the report's `summary` and `rulings` and the list of the run's commits, without the merge's (`git log --first-parent --no-merges --format='- %h %s' MAIN..BRANCH`), and record it with the pull request's number. Title it `test(mutants): the mutants LAST missed` for `mutants`, and `chore(tidy): main from FIRST to LAST` for `tidy`, or `chore(tidy): main at LAST` when the range holds one commit. LAST stands for END as `#N`, N being the pull request's number at the end of END's subject, which `git log -1 --format=%s END | sed -nE 's/.*\(#([0-9]+)\)$/\1/p'` prints, or as END's first 12 characters when it prints nothing. FIRST stands the same way for the range's first commit, which `git rev-list --reverse --first-parent BASE..END | head -n 1` prints. Merge it only when the scheduled task's prompt says so, the check passes on BRANCH, and the script exits 0 and prints nothing, squashed and without waiting for CI. Right before the merge, run `git fetch origin main`. When `git merge-base --is-ancestor origin/main BRANCH` then fails, `main` moved since you merged it: merge `origin/main` again, run both again, push BRANCH, and fetch and test again, until the test passes right before the merge. When either still fails, say why in the pull request's description and leave it open.
5. File each of the report's `issues`, unless an open issue says the same, with the type and label its `label` stands for: `flaky` is a `Bug` labelled `flaky`, `bug` a `Bug`, and `reflect` a `Task` labelled `reflect`. End its body with the range. For `tidy`, also file each `priority` 2 finding of the `verify` check's last answer, unless an open issue says the same: a journey step that fails without the run's commits, which the check lets through. This command prints them:

   ```bash
   jq '[.history[] | select(.step == "verify" and .answer != null)] | last | .answer.data.findings[]? | select(.priority == 2)' "$W/quest.json"
   ```

   File a finding whose journey's text is stale as a `Task`, and one whose binary contradicts its spec as a `Bug`, each labelled `priority: medium` and `tidy`, and end each body with the range. Put the report's `feedback`, and what got in your own way, in the pull request's description, or, with no pull request, in one issue labelled `reflect`.
