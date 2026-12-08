---
name: pandra-develop
description: Use when changing Pandra - a few-line fix, a bug fix, or a feature - from settling its spec and planning it through implementing, verifying, reviewing, and integrating it to its pull request, by running the repository's guild's plan, develop, and docs quests with `pandra quest run`.
---

# Developing Pandra with its agents

The main session runs the work with the agents of the repository's guild (`pandra-guild.toml`, described in `agents/README.md`) and talks to the owner: the `plan` quest plans the work, the `develop` quest runs each workstream, small change, and close, and the `docs` quest runs a small change to documentation or instructions alone. Read answers only through `jq` and this skill's scripts, never a whole plan, diff, or findings file.

Before your first `pandra` command, and again after installing a newer `pandra`, install Pandra's own skill into the harness you run in with `pandra skill --harness NAME` (`claude-code`, `codex`, or `pi`), unless you run inside a Pandra run, which already has it and refuses the command. Follow it for every `pandra` command. Then run `pandra guild pull`.

- `W` is the work's directory, `~/pandra-work/<work>/`, and `WT` its worktree. Run every quest from the main checkout with `--workspace "$WT"`. A new session has neither `W` nor the work's quests, so the work's draft pull request holds its progress and the close's inputs.
- Write every prompt and request in English.
- Once `codex login status` says Codex is logged in, give every `quest run` `--profile cross-review`, which puts `second-reviewer`, the reviewer under a second name, on Codex. Without Codex, put `PANDRA_GUILD_PROFILE=` before the command instead.

## Running a quest

Run, wait for, resume, and read each quest as Pandra's own skill says. Keep each quest's files in `W` under one name, such as `plan`, `ws1` for the first workstream, or `close`:

- `<name>.md`: the request, as [The request](#the-request) says.
- `<name>.quest`: the quest's ID, `Q` below. A quest carried out again with `quest run`, because its resume was refused, gets `<name>-2.quest`, and on, so its findings' ids get a prefix of their own.
- `<name>-answers-N.md`: the owner's answers of round N.
- `<name>.log`: what the commands print on stderr.
- `feedback.jsonl`: what got in your own way, such as a step an agent skips or a quest you had to run again, as a member's feedback entry with `call` set to `main` and `quest` to the quest's name.

Leave a quest's workspace alone, as Pandra's skill says, also while it waits for the owner. Change the main checkout, a pull of `main` included, only between quests: a quest reads its guild file and members from it, and `quest resume` refuses a quest whose quest file or schema files changed.

By how the quest ended:

- `completed`: give the owner the `confirm` items whose ids you have not given yet, `pandra quest inspect --json --history Q | jq -c '.history[] | select(.check_of == null) | .answer.data | objects | .confirm[]?'`.
- `input_required`: give the owner the report's `questions`, `confirm`, and `decided` when its `status` is `questions`, or its `summary` when it is `blocked`.
- `quest_checks_failed`: give the owner the open findings, `pandra quest inspect --json Q | jq -c '.error.details.checks[] | .name as $c | .output.findings[]? | {id: "\($c):\(.id)", where, message}'`. When a review's `new_fix_now` in `bash .agents/skills/pandra-develop/scripts/rounds "$W/<name>.quest"` did not fall in its last round, the reviews find new things instead of checking fixes: recommend that the member defers the open findings and records their lines.
- `interrupted`, such as by a container restart, or another error: resume the quest, or run it again, as Pandra's skill says, once for the same failure, then tell the owner. A resume's text reaches every step and check, read-only ones included, so word it for any role, such as `go on from what the workspace holds`, never as one member's own edits. After a container restart, check every quest whose ID `W` holds.

Pass the owner's answers on under `## The owner's answers`, by the id of each item they answer, each after that item's title and background copied from the answer that asked it, since a quest that is run again starts new sessions. Write them with `cat` under `set -e` into `<name>-answers-N.md`, N counting from 1, and resume the quest with that file as its prompt.

Once the work moves past a quest, check that `git -C "$WT" status --short --branch | head -n 3` shows `## <branch>...origin/<branch>` and nothing more. For each test the developer answered `kept` as flaky, open a `Bug` labelled `flaky`, as the root `AGENTS.md` says, with its name and failing output from `pandra quest logs`, unless one is open.

### The request

Every step and check reads the request, written with `cat` under `set -e`:

```text
Work: <work>, <what it is, in one line>. Branch: feat/<work>, checked out in your workspace.
BASE: <commit>. The range is BASE..HEAD.
Plan: <the plan's path>. Workstream: <name>.
Task: <what this quest does>.
The owner reads <language>: write `questions`, `confirm`, and `decided` in it.

<what the main session passes on, each part under a heading>
```

BASE is the branch's head when the quest's work starts, and stays when the quest is run again. Pass the rulings you made on the work under `## The main session's rulings` in each later request and resume. The `plan` quest and a small change have no Plan line.

## Branches and pull requests

Follow the root `AGENTS.md`, and for a piece of work:

- Create its branch, `feat/<work>`, or `fix/<topic>` for a small change, from `main`, push it, and add its worktree. While the previous work's pull request is open, branch from its branch instead, and merge `main` once it lands.
- A piece of work has one branch, worktree, and pull request; work that should run in parallel is split into pieces of work. Its first commits are the settled `docs(spec)` and `docs(design)` changes and the `docs(plan)`.
- The develop quest's `test`, and the docs quest's `build`, stand in for CI on each head.
- Once the pull request is merged, delete the worktree's `target` directory, and leave the work's quests and worktree in place: their sessions keep the transcripts a later look at the work reads.

## A small change

A change of a few lines whose fix is clear, such as a wrong message, skips the plan, the workstreams, and the close:

1. Run `develop` on `fix/<topic>` with a request whose task is the change, with its reproduction when users see it and the spec sections it touches; a change to documentation or instructions alone runs `docs` instead.
2. When its quest ends, merge `origin/main` into the branch as [3. Close](#3-close) step 2 says, open its draft pull request into `main` from `.github/pull_request_template.md`, and go on as [3. Close](#3-close) step 3 says.

## 1. Plan

1. Run `plan` on `feat/<work>` with a request whose task is to settle the spec and write the plan, with BASE the branch's head and the owner's notes in English under a heading. When the scope widens, pass it on as the owner's answers once the quest has stopped.
2. When it completes, the owner approves the plan, whose path the report's `summary` gives. Pass the changes the owner asks for as the owner's answers, under `## The owner's changes` instead, numbered `C1` and on across rounds: the quest is carried out again in the same sessions.
3. When it fails with `quest_checks_failed` and the owner lets the plan go on, each open finding goes, under its prefixed id (`plan-review:R3`) and with the owner's answer, to the `develop` quest of the workstream its `where` concerns, or else of the first. Say how many go on, without listing them.
4. Once the owner approves the plan or lets it go on, open the work's draft pull request into `main` from `.github/pull_request_template.md`, with a Progress section (the work's BASE, the workstreams done with their last commits, what runs, and the next step) and Tasks listing the workstreams and the close, and post the plan quest's comment as [2. Workstreams](#2-workstreams) step 4 says.

## 2. Workstreams

Run the plan's workstreams in the order of its Workstreams table, each after the previous one's quest has ended; a plan without that table is one workstream, named after the work. For each:

1. Run `develop` with a request whose task is the workstream, with BASE the branch's head and the plan review's open findings that concern it under a heading, as `jq -c` lines, followed by the sentence "The developer answers each by its prefixed id in `handled`.", which names the developer because every check reads the request. A workstream of five tasks or more runs as two `develop` quests, each with half of its tasks, since one turn of several hours can end on an expired login.
2. When the quest waits for the owner or fails with `quest_checks_failed`, pass the owner's answers on as [Running a quest](#running-a-quest) says, instead of running a new `develop`.
3. When the verifier marked a `real harness` step `manual`, run it with the login that `.agents/skills/pandra-verify/journeys/real-harness.md` gives, for each harness signed in here.
4. Once the quest has ended, post on the pull request what `bash .agents/skills/pandra-develop/scripts/report comment "$W/<name>.quest"` prints, for each quest file, and update its Progress and Tasks.

## 3. Close

1. Run `develop` with a request whose task is to close the work, with BASE the branch's head, its files named `close`, and as its parts what `bash .agents/skills/pandra-develop/scripts/report close "$W"/*.quest` prints. When the quests are gone, as in a new session, take the parts from the pull request's `Close inputs` comments, adding up each rule's counts.
2. Merge `origin/main` into `feat/<work>`, run the check on the merge, and push.
3. Fill the pull request's Decisions with the branch's own `Ruling:` lines, oldest first, `git -C "$WT" log --first-parent --reverse --format=%B BASE..HEAD | grep '^Ruling: '` with the work's BASE, leaving out each ruling that a later one restates, revises, or reverses. With the owner's approval, run CI as the root `AGENTS.md` says, have a `develop` quest fix failures, and squash-merge with the owner's approval once CI passes on the last commit.

## The owner

The owner is asked only: the questions of the members and of `ask the owner` findings, the plan's approval, the findings still open when a quest's checks gave up, a blocked member, dispatching CI, and the merge into `main`. Everything else is a ruling an agent records.

When a piece of work or a small change ends, tell the owner, in the owner's language and without waiting for an answer, what `bash .agents/skills/pandra-develop/scripts/report owner "$W"/*.quest` prints, each disputed finding in one line and each finding for the close one at a time, and after a piece of work each rule the close added and each count or entry it left out, from the `summary` of the close's report.
