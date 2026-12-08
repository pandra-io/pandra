# Carrying out a repository's quests

A quest is work that a repository's guild declares and its members carry out in turn: each step is a member's run or a script, and a step's checks send it back until they approve. Carry out a quest only when the user, or the task you were given, names it: every step and check spends the user's budget. In a repository the user does not trust, read the quest's `quest.toml` first, in the directory that the guild file's `[quests.NAME]` names with `path`: its scripts run with the user's permissions.

## Find a quest

`"${PANDRA_BIN:-pandra}" guild list --json` lists the guild's `quests`, each with its `description` and its `steps`.

## Carry out a quest

Outside a run that Pandra started, start the quest with `--detach`, which prints its ID, then wait for it in a command of its own:

```sh
"${PANDRA_BIN:-pandra}" quest run NAME --prompt "Add a --json option to the list command." --detach
"${PANDRA_BIN:-pandra}" quest wait --json --timeout 25m QUEST_ID
```

- Write the whole request into the prompt: the members see none of your conversation.
- Run it from the directory of the guild file or one below it, and give `--workspace DIR` when the quest is to work in another checkout, such as a worktree.
- Give `--profile` only when the user names one of the guild's `profiles`.
- Until the quest ends, leave its workspace alone: its steps change the files there.
- Run the wait as [running.md](running.md#a-child-that-runs-long) says for `session wait`, in the background on Claude Code, and again while it prints `"running": true` or when your harness cut it off: the quest goes on meanwhile.
- On Codex, a command the sandbox refuses needs escalated permissions, as [running.md](running.md#run-several-agents-at-once) says.

Inside a run that Pandra started, `quest run` and `quest resume` fail with `--detach`. Run `quest run NAME --prompt "..." --json > FILE` without it, and wait for the command as [running.md](running.md#run-several-agents-at-once) says, since a stopped command interrupts the quest. The file's `quest` line gives the quest's `id`, and once the command has ended, `quest wait --json ID` prints the document below.

When `quest run` or `quest resume` prints no ID and no `quest` line, the quest did not start: follow the error's `remediation` instead of waiting.

## Read how the quest ended

Read the end from the `outcome` that `quest wait --json` prints, never from the exit code, which is 0 also for a quest that waits for the user. Run `quest resume` from the directory of the guild file or one below it, and wait for the quest again after it.

- `completed`: `answer` holds the last step's output, as `text`, or as `data` when the step has a schema. To pass on changes the user asks for, `quest resume --prompt "..." --detach QUEST_ID` carries the quest out again from its first step with the message.
- `input_required`: `answer` holds what a step asks the user. Put the questions to the user, and give the quest their answer with `quest resume --prompt "..." --detach QUEST_ID`.
- `failed` with `error.code` `quest_checks_failed`: the checks still asked for changes after the step's last retry, `error.details.checks` holds their findings, and the work stays in the workspace. Tell the user, or send the step back for another round with `quest resume --detach QUEST_ID`, whose `--prompt` adds guidance.
- `interrupted`, or `failed` with another error: once the cause is fixed, `quest resume --detach QUEST_ID` carries the quest on from where it stopped. When it fails with `quest_changed`, carry the quest out again with `quest run` and the whole request: the first prompt and the text of every `quest resume --prompt`, in order.

## Read every step's answer

`"${PANDRA_BIN:-pandra}" quest wait --json --history QUEST_ID` adds `history` to the document: every turn of every step and check, of every attempt, in the order the turns started. For a quest that has ended, `quest inspect --json --history QUEST_ID` gives the same `history` without waiting. Each entry holds:

- `attempt`, `step`, and `turn`: which attempt, step or check, and turn of it, counted from 1 in each attempt.
- `check_of`: the step a check checks, or `null` for a step.
- `answer`: the turn's output, as `text`, or as `data` when it has a schema; a check's findings are in its `answer.data`, those of a check that approved included.
- `result.session_id`: the member's session, whose log `logs SESSION_ID` shows; `null` for a command.

To list the findings of every check that approved:

```sh
"${PANDRA_BIN:-pandra}" quest wait --json --history QUEST_ID | jq -c '.history[] | select(.check_of != null and .answer.data.approved) | .answer.data.findings[]'
```

## Message a running step

In `"${PANDRA_BIN:-pandra}" guild ps --json`, the step's session is the entry whose `quest.id` is the quest's ID, `quest.step` the name of the step or check, and `state` `active`. Send to it with `session send`, as [running.md](running.md#a-child-that-runs-long) says.

## Find or remove a quest later

`quest list -a --json` lists the repository's quests, ended ones included, with each one's `quest_id` and `outcome`. `quest inspect QUEST_ID` shows one quest's record and how it ended, from any directory; it takes the quest's ID, not its name.

`quest remove` deletes the quest's sessions, so it can no longer be resumed, and the workspace the quest created, with its files: copy out first what is still needed.
