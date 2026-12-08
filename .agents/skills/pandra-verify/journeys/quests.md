# Verification journeys of quests

Journeys through the quests of a guild, run on the sandbox of [the skill](../SKILL.md) with the stand-ins that `H servers` starts, as the journeys of [servers](servers.md) are. A journey holds what only the binary shows; a rule an automated test can own stays in the tests. Each journey ends with `H cleanup`, which stops the servers and keeps their request log as `evidence/requests.jsonl`.

After `H servers`, `source "$RUN/servers/servers.env"` sets the variables the steps use (`OCI_HOST`, ...). A step that names no directory runs in `$RUN/work`.

## 1. Quests

When the change touches `pandra-project`'s `guild/quest.rs`, `guild/quest/`, or `guild/template.rs`, `pandra-ops`'s `guild/quest/` module, `pandra quest run`, or the run code quests use (a workspace shared between sessions, a schema given as a value, the answer in the outcome) (the quest specification). The tests own the rules (the parser, the scope of templates, the matching of `next`, the preflight's problems, the loop, the checks, and the event stream; the stream's lines in order and the summed usage, in `crates/pandra-cli/tests/it/quest/stream.rs` `the_json_stream_gives_each_run_s_lines_in_order` and `crates/pandra-ops/tests/it/quest/checks.rs` `the_last_send_back_s_fix_is_checked_again`; and a `next` that ends the quest, in `crates/pandra-cli/tests/it/quest.rs` `a_next_says_where_the_quest_goes` and `crates/pandra-ops/tests/it/quest/steps.rs` `a_next_to_end_ends_with_the_step_s_output`); this journey shows only what a person sees through the binary. Servers: `H servers "$RUN" --oci anonymous`. `g` stands for `env -i PATH=/usr/bin:/bin HOME="$RUN/home" GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=Verification GIT_AUTHOR_EMAIL=verification@pandra.invalid GIT_COMMITTER_NAME=Verification GIT_COMMITTER_EMAIL=verification@pandra.invalid git`, so each repository is made outside the sandbox but with its isolation.

Setup:

- `H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-quest.json`, a fake Claude Code that answers by its prompt: `IMPLEMENT` gets `IMPLEMENTED-ONCE`; the send-back message (`These checks asked for changes`) gets `IMPLEMENTED-AGAIN`; `CODE-CHECK` approves with the finding `P3 CODE-NIT`; `STYLE-CHECK` asks for changes with `P1 STYLE-FINDING` until its prompt holds `IMPLEMENTED-AGAIN`, then approves; `NOTE` gets `RELEASE-NOTE-OK`; `REVIEW-CHECK` asks for changes in a schema of its own with `{"approved":false,"findings":[{"priority":1,"message":"REVIEW-FINDING","rule":"REVIEW-RULE","fix":"REVIEW-FIX"}],"feedback":["REVIEW-FEEDBACK"]}`; `ANSWER` gets the structured answer `{"status":"done","text":"PLANNED"}` and `ASK` gets `{"status":"questions","text":"QUESTION-ONE"}`, tried in that order after the words above, so a prompt that holds both is answered as done; `TRIAGE` gets the structured answer `{"done":true}`; `FIX` gets `FIXED`; anything else gets `VERIFY-PANDRA-OK`.
- `P` is `$RUN/work/reviewer` after `pandra init`, pushed with `pandra push $OCI_HOST/acme/reviewer` as in journey 12 of [servers](servers.md), and not approved.
- `W=$RUN/work/app` is a repository (`g init -q -b main "$W"`, with one commit) with `$W/agents/coder` and `$W/agents/checker`, each made with `mkdir -p` and then `pandra init` run in it (`--dir "$W/agents/coder"`), since `pandra init` takes no directory argument, and `$W/pandra-guild.toml`, which names a quest file for each quest:

  ```toml
  [members.coder]
  path = "agents/coder"

  [members.checker]
  path = "agents/checker"

  [members.reviewer]
  oci = "$OCI_HOST/acme/reviewer:0.1.0"

  [quests.change]
  path = "quests/change"

  [quests.triage]
  path = "quests/triage"

  [quests.review]
  path = "quests/review"

  [quests.strict]
  path = "quests/strict"

  [quests.ship]
  path = "quests/ship"

  [quests.ordered]
  path = "quests/ordered"

  [quests.gated]
  path = "quests/gated"

  [quests.reviewed]
  path = "quests/reviewed"

  [quests.resumed]
  path = "quests/resumed"

  [quests.input]
  path = "quests/input"

  [quests.asked]
  path = "quests/asked"
  ```

  Each quest's file is `$W/quests/<name>/quest.toml`, below. `$W/quests/triage/schemas/triage.json` and `$W/quests/input/schemas/triage.json` each hold `{"type":"object","additionalProperties":false,"required":["done"],"properties":{"done":{"type":"boolean"}}}`, `$W/quests/asked/schemas/report.json` holds `{"type":"object","additionalProperties":false,"required":["status","text"],"properties":{"status":{"type":"string"},"text":{"type":"string"}}}`, and `$W/quests/reviewed/schemas/review.json` holds the JSON example in the quest specification's Check schemas section, since a quest's `output-schema` is read from its own directory.

  `$W/quests/change/quest.toml`:

  ```toml
  description = "Implement a change and write its release note"

  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"

  [[steps.checks]]
  name = "code"
  member = "checker"
  prompt = "CODE-CHECK ${{ steps.implement.output }}"

  [[steps.checks]]
  name = "style"
  member = "checker"
  prompt = "STYLE-CHECK ${{ steps.implement.output }}"

  [[steps]]
  name = "release-note"
  member = "coder"
  prompt = "NOTE ${{ steps.implement.output }}"
  ```

  `$W/quests/triage/quest.toml`:

  ```toml
  [[steps]]
  name = "triage"
  member = "checker"
  output-schema = "schemas/triage.json"
  prompt = "TRIAGE ${{ quest.prompt }}"
  next = [{ when = { output.done = true }, to = "end" }]

  [[steps]]
  name = "fix"
  member = "coder"
  prompt = "FIX"
  ```

  `$W/quests/review/quest.toml`:

  ```toml
  [[steps]]
  name = "look"
  member = "reviewer"
  ```

  `$W/quests/strict/quest.toml`:

  ```toml
  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"
  max-retries = 0

  [[steps.checks]]
  name = "style"
  member = "checker"
  prompt = "STYLE-CHECK ${{ steps.implement.output }}"
  ```

  `$W/quests/ship/quest.toml`:

  ```toml
  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"

  [[steps.checks]]
  name = "tests"
  run = 'test -f approved || { echo "tests failed"; touch approved; exit 1; }'

  [[steps]]
  name = "labels"
  run = "echo true"
  next = [{ when = { output = "true" }, to = "pull-request" }]

  [[steps]]
  name = "note"
  member = "coder"
  prompt = "NOTE"

  [[steps]]
  name = "pull-request"
  run = "echo https://example.test/pull/1"
  ```

  `$W/quests/ordered/quest.toml`:

  ```toml
  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"

  [[steps.checks]]
  name = "tests"
  run = "echo tests ran"
  rerun = "always"

  [[steps.checks]]
  name = "style"
  member = "checker"
  needs = ["tests"]
  prompt = "STYLE-CHECK ${{ steps.implement.output }}"

  [[steps.checks]]
  name = "code"
  member = "checker"
  needs = ["style"]
  prompt = "CODE-CHECK ${{ steps.implement.output }}"
  ```

  `$W/quests/gated/quest.toml`:

  ```toml
  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"
  max-retries = 0

  [[steps.checks]]
  name = "tests"
  run = 'echo "tests failed"; exit 1'

  [[steps.checks]]
  name = "code"
  member = "checker"
  needs = ["tests"]
  prompt = "CODE-CHECK ${{ steps.implement.output }}"

  [[steps.checks]]
  name = "style"
  member = "checker"
  needs = ["tests"]
  prompt = "STYLE-CHECK ${{ steps.implement.output }}"
  ```

  `$W/quests/reviewed/quest.toml`:

  ```toml
  [[steps]]
  name = "implement"
  member = "coder"
  prompt = "IMPLEMENT ${{ quest.prompt }}"
  max-retries = 0

  [[steps.checks]]
  name = "review"
  member = "checker"
  output-schema = "schemas/review.json"
  prompt = "REVIEW-CHECK ${{ steps.implement.output }}"
  ```

  `$W/quests/resumed/quest.toml`:

  ```toml
  [[steps]]
  name = "first"
  member = "coder"
  prompt = "FIRST"

  [[steps]]
  name = "wait"
  run = "echo $$ > wait.pid; touch started; while [ ! -e resume-gate ]; do sleep 1; done"

  [[steps]]
  name = "note"
  member = "coder"
  prompt = "NOTE ${{ steps.first.output }}"
  ```

  `$W/quests/input/quest.toml`:

  ```toml
  [[steps]]
  name = "triage"
  member = "checker"
  output-schema = "schemas/triage.json"
  prompt = "TRIAGE ${{ quest.prompt }}"

  [[steps.checks]]
  name = "tests"
  run = '''
  jq -e '.steps.previous.output.done == true and .quest.prompt == "bug"' "$PANDRA_QUEST_INPUT_FILE"
  '''

  [[steps]]
  name = "where"
  run = '''
  printf '%s %s %s' "$PANDRA_QUEST_ID" "$PANDRA_QUEST_STEP" "$(jq -c .steps.triage.output "$PANDRA_QUEST_INPUT_FILE")"
  '''
  ```

  `$W/quests/asked/quest.toml`:

  ```toml
  [[steps]]
  name = "plan"
  member = "coder"
  output-schema = "schemas/report.json"
  prompt = "ASK ${{ quest.prompt }}"
  ask-user = [{ when = { output.status = "questions" } }]

  [[steps.checks]]
  name = "style"
  member = "checker"
  prompt = "STYLE-CHECK IMPLEMENTED-AGAIN ${{ steps.plan.output }}"

  [[steps]]
  name = "note"
  member = "coder"
  prompt = "NOTE ${{ quest.prompt }}"
  ```

  with `$OCI_HOST` written out, then `pandra guild lock` run once and everything committed (`g -C "$W" add -A && g -C "$W" commit -qm guild`), so `W` is clean for step 4's worktree. Every step runs in `W` (`--dir "$W"`) unless it names another directory.
- `ln -s "$(command -v jq)" "$RUN/bin/"`, so the `input` quest's scripts find `jq` on the sandbox's `PATH`, which holds only `$RUN/bin`, `/usr/bin`, and `/bin`.
- `A=$RUN/work/slowapp-a-repository-whose-path-is-longer-than-the-guild-column`, a directory of its own, so step 1's `guild list` stays as it is, with `$A/pandra-guild.toml`:

  ```toml
  [quests.slow-quest-whose-name-is-long-enough-to-be-cut]
  path = "quests/slow-quest-whose-name-is-long-enough-to-be-cut"
  ```

  and `$A/quests/slow-quest-whose-name-is-long-enough-to-be-cut/quest.toml`:

  ```toml
  [[steps]]
  name = "wait-for-the-gate-a-step-whose-name-is-long-enough"
  run = "touch started; while [ ! -e gate ]; do sleep 1; done"
  ```

  Both names are long enough that an 80-column table must cut them. In `A`, `pandra quest run slow-quest-whose-name-is-long-enough-to-be-cut --detach --prompt hi` prints the quest's ID `Q`; wait until `$A/started` exists (poll for it, up to 30 seconds): the quest is then on its step.

1. **List.** `pandra guild list` prints the members' table and the note on `?`, then a second table with `QUEST`, `STEPS`, and `DESCRIPTION`: `change` with `implement, release-note` and its description, `triage` with `triage, fix`, `review` with `look`, `strict` with `implement`, `ship` with `implement, labels, note, pull-request`, `ordered` with `implement`, `gated` with `implement`, `reviewed` with `implement`, `resumed` with `first, wait, note`, `input` with `triage, where`, and `asked` with `plan, note`. `pandra guild list -q` prints the three member names only.
2. **A quest with two checks.** `pandra quest run change --prompt hi` exits 0 and prints `RELEASE-NOTE-OK` alone on stdout. Stderr starts with `change: 2 steps, 2 checks (pandra-guild.toml)`, then the members once each in aligned columns, `  coder    claude-code  (harness)  agents/coder` and `  checker  claude-code  (harness)  agents/checker`, and an empty line; then `[implement] Session:  <12 hex digits> (coder)`; then the two checks' lines, each starting `[implement / code] ` or `[implement / style] `, in either order, each run's first line `Session:  <12 hex digits> (checker)` after its label; `[implement / code] approved` with `  P3 CODE-NIT` under it; `[implement / style] changes requested` with `  P1 STYLE-FINDING`; `[implement] sent back (1 of 3)`; the style check's second run; `[implement / style] approved`; and the `[release-note] ` lines. No line names a member's directory or harness after the list. Run again under `--pty`, the preflight's build lines are settled before the list, so no unlabeled line falls between the list's empty line and the first run's lines (its labeled `Built` and `Prepared` lines can come before `[implement]   Session:  ... (coder)`, two spaces in under them); every run's progress line starts with its label, as `[implement] ✓ Ran coder · 0.0s`; the list and every run's lines stay above the progress line, and a replay of its `terminal` shows no line drawn over another. No step's answer (`IMPLEMENTED-ONCE`) is on stderr or stdout, and a progress line never mixes two runs' text. `H invocations "$RUN"` shows six processes: `implement` with `--session-id`, the two checks, `implement` again with `--resume` and the message that starts `These checks asked for changes.` with a `## style` block holding the style check's output as one line of JSON and no `## code` block, `style` again with `--resume` and `STYLE-CHECK IMPLEMENTED-AGAIN`, and `release-note` with `NOTE IMPLEMENTED-AGAIN`; every one with `cwd` `$W`. `pandra ps -a` lists four sessions, all `idle`. `pandra guild ps -a` lists the same four with one `<ID>`: `coder  change <ID>  implement`, `checker  change <ID>  implement / code`, `checker  change <ID>  implement / style`, and `coder  change <ID>  release-note`, newest first, where rows updated within the same second fall back to the session ID, descending, as in `pandra ps`, so their order among such rows is not checked. `pandra session inspect` of the style check's session shows `Guild        $W/pandra-guild.toml, member checker` and `Quest        change <ID>, attempt 1, check style of implement`, and its two runs' `Quest` lines end with `, turn 1` and `, turn 2`.
3. **A session of a quest resumes.** `pandra resume <the implement session's ID> --prompt hi` prints `VERIFY-PANDRA-OK`: a quest's session is an ordinary session. Then `pandra session inspect` of the implement session shows the session's `Guild` and `Quest` lines unchanged and the new run without them, and `pandra guild ps -a` still lists the session under `change <ID>  implement`.
4. **One directory for every run, removed with the last session.** `pandra quest run change --prompt hi --workspace new` exits 0 and `pandra ps -a --json` shows its four sessions with one generated workspace path (the fake writes no file, and the line naming a generated workspace is printed only for one with content, as for `pandra run`), and `H invocations` shows every process of the quest with that `cwd`. `pandra session remove <the implement session's ID>` exits 0 and the directory is still there; `pandra session remove` with the other three IDs removes it. Then `pandra quest run change --prompt hi --worktree --rm` exits 0, every process of it has one `cwd` under `$RUN/data`, and afterwards `pandra ps -a -q` prints nothing new, that directory is gone, and `g -C "$W" worktree list` and `g -C "$W" branch` show nothing it added.
5. **Approval on a terminal, and without one.** `pandra quest run review --prompt hi` exits 1 with `error: quest review cannot start: 1 problem`, the issue `  reviewer: <reference>@<digest> has not been approved`, and a step `pandra guild trust --yes reviewer` that runs as printed (do not run it yet); `pandra ps -a -q` lists nothing new. With `L=approve-$(date +%s%N)` and the `ask` function of [typing into a terminal](../references/terminal.md), `(ask 'Approve reviewer?' && printf n; sleep 5) | H cli "$RUN" "$L" --pty --dir "$W" -- quest run review --prompt hi` shows `reviewer needs approval` with its summary and `? Approve reviewer? [y/N] `, which `n` answers without Enter (a replay shows `✓ Approve reviewer? No`), then exits 130 with `error: nothing was approved`, and nothing new is in `pandra ps -a -q`; the same with `printf y` and a new label approves `reviewer` (`✓ Approve reviewer? Yes`) and goes on to the quest, which prints `VERIFY-PANDRA-OK`.
6. **Ctrl-C.** `H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-wait-interrupt.json`, then `H cli "$RUN" LABEL --dir "$W" -- quest run change --prompt hi &`, with the PID of its `pandra` process kept as journey 2 of [output](output.md) keeps it. Once `pandra ps -q` prints one ID, SIGINT to the kept PID: the quest exits 130, stderr has the implement step's `interrupted` line labeled `[implement] ` and ends with ``The work stays in $W, and `pandra quest resume <ID>` carries the quest on from where it stopped; `pandra guild ps -a` lists its sessions as change <ID>.``, `pandra ps -a` shows that one session `idle`, `pandra guild ps -a` lists it, and no check started.
7. **A quest that fails.** `H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-quest.json` (step 6 changed the scenario), then `pandra quest run strict --prompt hi` exits 1 with nothing on stdout. Stderr has `[implement / style] changes requested` with `  P1 STYLE-FINDING` under it, no `sent back` line, and then one `error:` line for `quest_checks_failed` that names the `style` check, followed by what that check's last output asked for, `P1 STYLE-FINDING`, readable without `--json`, and stderr ends with the same work line naming `strict <ID>`; a person learns from it which check refused and why, where the work is, and how to find the sessions. `pandra ps -a` shows the quest's two new sessions `idle`, and `pandra guild ps -a` lists them under `strict <ID>`.
8. **Where a failed quest's work stays.** `pandra quest run strict --prompt hi --workspace new` exits 1, and its last line names the generated directory in full, under `$RUN/data`, which exists, with no `workspace` line before it. `pandra quest run strict --prompt hi --rm` exits 1 with no such line, and `pandra guild ps -a -q` lists nothing new. `pandra quest run strict --prompt hi -q` still ends with the line.
9. **Commands on a terminal.** `H cli "$RUN" LABEL --pty --dir "$W" -- quest run ship --prompt hi` exits 0 and prints `https://example.test/pull/1` on stdout. What a terminal adds is the members' progress between a command's lines, so look only at whether each of these stands whole on a line of its own, in this order: `[implement / tests] $ test -f approved || { echo "tests failed"; touch approved; exit 1; }`, `[implement / tests] tests failed`, `[implement / tests] changes requested (exit status 1)`, `[implement] sent back (1 of 3)`, `[implement / tests] approved`, `[labels] $ echo true`, `[labels] true`, and `[labels] next pull-request`; what each line says, `-q`, and a failing command step are the CLI tests' (`pandra-cli`'s `tests/it/quest.rs`). `rm "$W/approved"` afterwards.
10. **Detached after an approval.** `pandra agent untrust $OCI_HOST/acme/reviewer`, then, with `L=detach-$(date +%s%N)` and the `ask` of step 5, `(ask 'Approve reviewer?' && printf y; sleep 3) | H cli "$RUN" "$L" --pty --dir "$W" -- quest run review --detach --prompt hi` shows the quest's first line and its member as step 2 shows them, `reviewer needs approval` and `? Approve reviewer? [y/N] `, which `y` answers without Enter (a replay shows `✓ Approve reviewer? Yes`), and last, alone on its line, the quest's full ID `QUEST`. It exits 0, and a replay of its `terminal` shows no run's line and nothing drawn after the ID. Then `pandra quest wait QUEST` cleans up.
11. **Checks in order.** Under the setup's scenario, `pandra quest run ordered --prompt hi` exits 0 and prints `IMPLEMENTED-AGAIN` on stdout. Stderr has, in this order: `[implement / tests] $ echo tests ran`, `[implement / tests] approved`, the `[implement / style]` `Session:` field, `[implement / style] changes requested` with `  P1 STYLE-FINDING`, `[implement] sent back (1 of 3)`, `[implement / tests] approved` again, `[implement / style] approved`, the `[implement / code]` `Session:` field, and `[implement / code] approved` with `  P3 CODE-NIT`; no `[implement / code]` line comes before `sent back`.
12. **A check that never starts.** `pandra quest run gated --prompt hi` exits 1 with nothing on stdout. Stderr has `[implement / tests] $ echo "tests failed"; exit 1`, `[implement / tests] tests failed`, and `[implement / tests] changes requested (exit status 1)`, with no `[implement / code]` or `[implement / style]` line and no `sent back` line; then `error: the checks of step implement did not approve: tests; code, style never started`, followed by `  tests asked for:` with its `P1` line; and stderr ends with the work line naming `gated <ID>`. `pandra guild ps -a` lists only the implement session under `gated <ID>`.
13. **A check's own schema, on a terminal.** `H cli "$RUN" reviewed --pty --dir "$W" -- quest run reviewed --prompt hi` exits 1. The terminal shows `[implement / review] changes requested`, then `  P1 REVIEW-FINDING`; then `error: the checks of step implement did not approve: review`, `  review asked for:`, and `    P1 REVIEW-FINDING`; and ends with the work line naming `reviewed <ID>`, with no progress line left over (replayed as the skill's terminal section says). The terminal holds none of `REVIEW-RULE`, `REVIEW-FIX`, and `REVIEW-FEEDBACK`.
14. **Every answer afterwards.** With `<ID>` from step 13's work line, `pandra quest logs --json <ID> | jq -c 'select(.type == "answer" and .step != null) | {step, data}'` exits 0 and prints two lines, in this order: `{"step":"implement","data":null}`, then `{"step":"review","data":{...}}` with the whole structured output of `REVIEW-CHECK`, `rule`, `fix`, and `feedback` included. `pandra quest logs --json <ID> | jq -c 'select(.type == "answer" and .step == "review") | .data.feedback'` prints `["REVIEW-FEEDBACK"]`.
15. **The table on a narrow terminal.** From `$RUN`, `H cli "$RUN" LABEL --pty --cols 80 --dir "$RUN" -- quest ls --all-guilds` shows the header and `Q`'s row within 80 columns, with `running` whole and the `NAME`, `STEP`, and `GUILD` cells shortened, each ending in `...` and none narrower than its heading. Then `pandra quest stop Q` ends the quest. Only a real terminal's width shows how the table is cut; what the listing holds, `-q`, the empty messages, and a worktree's quests are the CLI tests' (`pandra-cli`'s `tests/it/quest/list.rs`).
16. **A quest with a profile on a terminal.** Add to `$W/pandra-guild.toml` `[profiles.deep.members.checker]` with `harness = "claude-code"`: the setup's scenario answers no effort request, so the profile keeps the harness the member has. `H cli "$RUN" quest-profiled --pty --dir "$W" -- quest run change --profile deep --prompt X` exits 0, and its `terminal` keeps `change: 2 steps, 2 checks (pandra-guild.toml, profile deep)` first, then the member list with `checker  claude-code`, above the runs' labeled lines once every progress line is gone.
17. **The quest's input in a detached quest.** Under the setup's scenario, `H cli "$RUN" input-detach --dir "$W" -- quest run input --detach --prompt bug` exits 0; its `stdout` holds the quest's full ID alone on a line, `C` below, and its `stderr` starts with `input: 2 steps, 1 check (pandra-guild.toml`, which ends in `)` without step 16's profile and in `, no profile)` with it. `H cli "$RUN" input-wait --dir "$W" -- quest wait "$C"` exits 0; its `stdout` is `C where {"done":true}` and one newline, and its `stderr` holds no `error:` line. `H cli "$RUN" input-logs --dir "$W" -- quest logs --full "$C"` exits 0, and its `stdout` holds, in this order, `[triage / tests] true`, `[triage / tests] approved`, `[where] $ printf ...` with the script's first command, and the quest's output last. `find "$RUN/data/pandra/quests/$C" -name 'input-*.json'` prints nothing: no input file of the quest outlives its script. Only the built binary shows that the detached owner, which `pandra quest run --detach` starts as a process of its own, gives its scripts the ID the command printed, and that `jq` reads the file as written; what the file holds and every variable's value are the tests' (`pandra-ops`' `tests/it/quest/input.rs`).
18. **A quest whose process died goes on, with its profile.** This shows on a terminal what the tests show through the operations. `quest=$(H cli "$RUN" LABEL --dir "$W" -- quest run resumed --profile deep --detach --prompt hi)`; once `$W/started` exists (poll for it, up to 30 seconds), SIGKILL the quest's owner, `owner_pid` in `$RUN/data/pandra/quests/<full ID>/quest.json`, and the script, by the process ID it wrote (`kill -KILL "$(cat "$W/wait.pid")"`), so no other verification run's script is touched. `H cli "$RUN" LABEL --dir "$W" -- quest wait "$quest"` exits 130, and its stderr ends with ``The work stays in $W, and `pandra quest resume <short ID>` carries the quest on from where it stopped; `pandra guild ps -a` lists its sessions as resumed <short ID>.``. `touch "$W/resume-gate"`, then `H cli "$RUN" LABEL --pty --dir "$W" --env PANDRA_GUILD_PROFILE=gone -- quest resume --detach "$quest"` shows `resumed: 3 steps, 0 checks (pandra-guild.toml, profile deep)`, the profile of step 16 that the quest started with, not the one the variable names, the member list, `[wait] attempt 2 continues here`, and last, alone on its line, the quest's full ID; it exits 0, and a replay of its `terminal` shows no run's line. `H cli "$RUN" LABEL --dir "$W" -- quest wait "$quest"` prints `RELEASE-NOTE-OK`. `H cli "$RUN" LABEL --dir "$W" -- quest logs "$quest"` prints `[wait] $ echo $$ > wait.pid; touch started; while [ ! -e resume-gate ]; do sleep 1; done` twice, once in each attempt, each attempt's lines headed by `resumed: 3 steps, 0 checks (pandra-guild.toml, profile deep)`, and `[first] Session:  <12 hex> (coder)` once. Remove `wait.pid`, `started`, and `resume-gate` afterwards.
19. **A detached quest whose check writes 5,000 lines.** Under the setup's scenario, append `[quests.noisy]` with `path = "quests/noisy"` to `$W/pandra-guild.toml`, and write `$W/quests/noisy/quest.toml`:

    ```toml
    [[steps]]
    name = "implement"
    member = "coder"
    prompt = "IMPLEMENT ${{ quest.prompt }}"

    [[steps.checks]]
    name = "tests"
    run = "test -f noisy-ok || { seq 1 5000; : > noisy-ok; exit 1; }"
    ```

    `H cli "$RUN" noisy-detach --dir "$W" -- quest run noisy --detach --prompt hi` exits 0 and prints the quest's full ID, `Q` below. `H cli "$RUN" noisy-wait --dir "$W" -- quest wait "$Q"` exits 0 and prints `IMPLEMENTED-AGAIN`. `H cli "$RUN" noisy-logs --dir "$W" -- quest logs "$Q"` exits 0, and its `stdout` has fewer than 20 lines: among them `[implement / tests] $ test -f noisy-ok || { seq 1 5000; : > noisy-ok; exit 1; }`, then `[implement / tests] changes requested (exit status 1)` followed at once by `  4998`, `  4999`, and `  5000`, `[implement] sent back (1 of 3)`, `[implement / tests] approved`, and `IMPLEMENTED-AGAIN` last; no line is `[implement / tests] 1`. `H cli "$RUN" noisy-full --dir "$W" -- quest logs --full "$Q"` exits 0, and its `stdout` has more than 5,000 lines, `[implement / tests] 1` and `[implement / tests] 5000` among them, and no line `  5000`. `rm "$W/noisy-ok"` afterwards. Only the built binary shows the detached owner, a process of its own, writing a check's 5,000 lines that another process reads back as the rounds; which lines a verdict ends with, following a running quest, and `--full` with `--json` are the tests' (`pandra-cli`'s `src/quest/human/lines_file.rs` and `tests/it/quest.rs`, `pandra-ops`' `tests/it/quest/detached.rs`).

20. **A quest file that is wrong.** Before each command below, take the `find` listing of `$RUN/config`, `$RUN/data`, `$RUN/state`, `$RUN/cache`, and `$W`, `pandra ps -a -q`, and `H invocations "$RUN"`, and take them again after it: nothing differs.
    - Add `harness = "codex"` to the first step's table of `$W/quests/change/quest.toml`, under its `name` line. `H cli "$RUN" quest-file-invalid --dir "$W" -- guild run coder --prompt hi` exits 1. Its stderr has one `error:` line, which names `$W/quests/change/quest.toml`, and an issue line that starts `quest.toml:5:` and names `steps[0].harness`. Restore the file.
    - Add `[quests.old]` and `[[quests.old.steps]]` with `name = "a"` and `run = "true"` to `$W/pandra-guild.toml`. `H cli "$RUN" inline-quest --dir "$W" -- guild list` exits 1 with nothing on stdout. Its stderr has an issue line that starts `pandra-guild.toml:`, names `quests.old.steps`, and says to move it into `quests/old/quest.toml` and to name that directory with `path = "quests/old"`, and an issue line for the missing `quests.old.path`. Remove the table.
21. **A quest that asks, on a terminal.** Under the setup's scenario, `H cli "$RUN" asked-run --pty --dir "$W" -- quest run asked --prompt hi` exits 0. Its `terminal` shows the quest's first line, `asked: 2 steps, 1 check (pandra-guild.toml`, which ends in `, no profile)` after step 16, the member list, `[plan]   Session:  <12 hex> (coder)`, `[plan] asks the user`, no `[plan / style]` line, the output `{"status":"questions","text":"QUESTION-ONE"}`, and last, alone on its line, ``The quest waits for the user: `pandra quest resume <short ID> --prompt TEXT` answers step plan.``; a replay of the `terminal` shows no progress line left over and no line drawn over another. `H cli "$RUN" asked-ls --pty --cols 80 --dir "$W" -- quest ls` shows the quest's row with `input_required` whole in `STATUS`.
22. **The answer, detached.** `printf 'ANSWER-ONE' | H cli "$RUN" asked-answer --dir "$W" -- quest resume --detach --prompt - <short ID>` exits 0, its `stdout` the quest's full ID `Q` and its `stderr` the quest's first line, the member list, and `[plan] attempt 1 continues here`. `H cli "$RUN" asked-wait --dir "$W" -- quest wait "$Q"` exits 0, its `stdout` `RELEASE-NOTE-OK`. `H cli "$RUN" asked-logs --dir "$W" -- quest logs "$Q"` exits 0, and its `stdout` holds, in order, the first attempt's lines with `[plan] asks the user` and the waiting line, a second first line, `[plan] attempt 1 continues here`, `[plan] Session:  <12 hex> (coder)` with the session of step 21, `[plan / style] approved`, and `RELEASE-NOTE-OK` last. `H invocations "$RUN"` shows the answer's process with `--resume=` and the UUID of the `--session-id` that the process given `ASK hi` started with, and the message `ANSWER-ONE`. Only the built binary shows the owner, a process of its own, reading the answer from the command's standard input and carrying it on after the command exited.
23. **A completed quest with a message, on a terminal.** `H cli "$RUN" asked-again --pty --dir "$W" -- quest resume "$Q" --prompt ANSWER-TWO` exits 0, and its `terminal` shows the quest's first line, the member list, `[plan] attempt 2 continues here`, the labeled `Session:` fields of `plan`, `plan / style`, and `note`, each with the session it had in step 22, `[plan / style] approved`, and `RELEASE-NOTE-OK`, with no progress line left over in a replay. `H invocations "$RUN"` shows each of the attempt's three processes with `--resume=`.
24. **A failed quest with a message, on a terminal.** Step 16 adds the profile `deep` to the guild file, so a run of this step alone first adds the profile as step 16 does. Under the setup's scenario, `H cli "$RUN" strict-again-run --dir "$W" -- quest run strict --prompt hi` exits 1, and its stderr ends with the work line that names `strict <short ID>`. Then `H cli "$RUN" strict-again --pty --dir "$W" -- quest resume <short ID> --prompt OWNER-RULING` exits 0. Its `terminal` shows, in this order: the quest's first line `strict: 1 step, 1 check (pandra-guild.toml, no profile)`, the member list, `[implement] attempt 2 continues here`, `[implement] sent back (from before the resume, not counted)`, `[implement]   Session:  <12 hex> (coder)` with the session of the failed run, `[implement / style]   Session:  <12 hex> (checker)` with the session of the failed run, and `[implement / style] approved`. `IMPLEMENTED-AGAIN` comes last, on its own line, and a replay shows no progress line left over. `H invocations "$RUN"` shows the send-back's message starting with `OWNER-RULING`, an empty line, and `These checks asked for changes.` `H cli "$RUN" strict-again-wait --dir "$W" -- quest wait <short ID>` exits 0 and prints `IMPLEMENTED-AGAIN`.
25. **Every answer of every attempt.** After step 23, `H cli "$RUN" asked-history --dir "$W" -- quest wait --json --history "$Q"` exits 0, and its `stdout` read with `jq -c '.history[] | [.attempt, .step, .check_of, .turn, (.started_at | test("^[0-9-]{10}T[0-9:]{8}Z$")), (.ended_at >= .started_at)]'` prints, in this order, `[1,"plan",null,1,true,true]`, `[1,"plan",null,2,true,true]`, `[1,"style","plan",1,true,true]`, `[1,"note",null,1,true,true]`, `[2,"plan",null,1,true,true]`, `[2,"style","plan",1,true,true]`, and `[2,"note",null,1,true,true]`: the answer of step 22 stays in the attempt it answered, and step 23's message starts attempt 2. `.history[0].answer.data` is `{"status":"questions","text":"QUESTION-ONE"}`, the answer that asked. `H cli "$RUN" asked-history-human --dir "$W" -- quest wait --history "$Q"` exits 2 with `error: the argument '--history' requires '--json'` and nothing on `stdout`.
26. **One quest, inspected.** Take the `find` listing of `$RUN/config`, `$RUN/data`, `$RUN/state`, and `$RUN/cache`, the output of `H cli "$RUN" ps-before --dir "$W" -- ps -a -q`, and `H invocations "$RUN"`. `H cli "$RUN" asked-inspect --dir "$W" -- quest inspect "$Q"` exits 0, and its `stdout` is eight rows, each a label padded to 13 columns and its value: `Quest` with the full ID `$Q`, `Name` `asked`, `Guild` `$W/pandra-guild.toml`, `Profile` `none`, `Started` with a time such as `2026-11-28T06:12:03Z`, `Workspace` `$W`, `Status` `completed`, and `Step` `note`. Taken again, the listings, `ps -a -q`, and the invocations are the same. `H cli "$RUN" asked-inspect-history --dir "$W" -- quest inspect --json --history "$Q"` exits 0 with the same `.history` as step 25's document. `H cli "$RUN" asked-name --dir "$W" -- quest inspect asked` exits 1, and its `stderr` is `error: asked is the name of a quest of $W/pandra-guild.toml, not a quest ID`, `  To show the quest's definition:`, and `    pandra guild list --json`; `H cli "$RUN" asked-name-step --dir "$W" -- guild list --json` exits 0.
