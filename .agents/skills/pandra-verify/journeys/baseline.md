# Verification baseline

One journey through the commands every user starts with, from a fresh sandbox of [the skill](../SKILL.md) with its own scenario. `P` is `$RUN/work/reviewer`, an empty directory at the start; every command runs in `P`. The other journeys of a command's area hold what this one leaves out, and the tests own the rest.

## 1. A session from start to end

1. `pandra init` exits 0 and prints `Created pandra.toml for agent reviewer (name derived from the directory name; use --name to choose another)` on stderr; `pandra.toml` and `instructions.md` exist.
2. `pandra run . --prompt "Say OK." --name first` prints exactly `VERIFY-PANDRA-OK` on stdout and `Session:  <12 hex digits> (reviewer)` on stderr; `ID` is those 12 hex digits. `pandra ps -a --json` has one session with `name` `first`, `harness` `claude-code`, `state` `idle`, and `last_run_outcome` `completed`, and `pandra session inspect first` shows `State idle`, `Runs 1`, and a `Harness home` under `$RUN/data/pandra/environments/homes`.
3. `pandra resume first --prompt "Again."` prints `VERIFY-PANDRA-OK` and `ID` in its `Session:` field; the newest `start` record has `--resume=<the session's ID as a UUID>`, where the first run's has `--session-id`, and `pandra session inspect first` shows `Runs 2` and `Last run completed`.
4. `pandra session remove first` prints `Removed session <full ID> (first)`; `pandra ps -a -q` prints nothing, the harness home of step 2 is gone, and `P` keeps its files.
