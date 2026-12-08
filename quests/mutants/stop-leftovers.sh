#!/usr/bin/env bash
# Runs a cargo-mutants scan and stops the processes its tests leave running, for the mutants quest's missed step
# and mutants check, and exits with the scan's status.
#
#   quests/mutants/stop-leftovers.sh cargo mutants ... --timeout 300
#     Run from the workspace's root. cargo-mutants builds and tests each mutant in a scratch tree, a copy of the
#     workspace at $TMPDIR/cargo-mutants-NAME-XXXXXX.tmp, NAME being the workspace directory's name, and ends a test
#     run that runs past --timeout by signalling its process group. A detached owner a test starts moves to a session
#     of its own, out of that group, and a mutant that makes it loop keeps it running for hours. The script stops every
#     process started from such a tree before the scan starts, since no scan of the workspace runs then, and every
#     minute while the scan runs each one that has run longer than twice the --timeout of the scan, which no test of a
#     live mutant reaches. When the scan ends, it stops every such process. When the script is stopped, it stops them
#     every second until the scan has ended, or until the quest kills the script, so one a test starts in its last
#     second runs on until the next scan of the workspace starts.
#     NAME keeps the scans of other quests on the same machine out, since each quest's worktree has a name of its own.
set -euo pipefail

# The traps come first, so a signal while the script starts is no exit without a sweep; the end of the script says why.
stopped=
trap 'stopped=129' HUP
trap 'stopped=130' INT
trap 'stopped=143' TERM

timeout=
previous=
for arg in "$@"; do
  if [ "$previous" = --timeout ]; then timeout=$arg; fi
  previous=$arg
done
if ! [[ $timeout =~ ^[0-9]+$ ]]; then
  echo "stop-leftovers.sh runs a cargo-mutants scan that passes --timeout SECONDS." >&2
  exit 1
fi
dir=$(pwd -P)
name=${dir##*/}
tmp=${TMPDIR:-/tmp}
tmp=${tmp%/}
# A process started through a link to the temporary directory, as /var to /private/var on macOS, names the other path.
physical=$(cd "$tmp" && pwd -P)

# Stops each process started from a scratch tree of this workspace's scans that has run longer than $1 seconds. A
# process gone before the kill is no error. ps prints etime as [[dd-]hh:]mm:ss, procps and BSD alike; -ww keeps args
# whole, and the tree's random part is alphanumeric, so a scan of a workspace named NAME-OTHER does not match. A ps
# or an awk that fails is reported and stops nothing, so the scan goes on and keeps its status. The prefixes reach awk
# through its environment, which keeps a backslash in them as it is. A report names each process by its PID and its
# program, never its arguments, which can hold what a test passed to it, such as a prompt or a token.
sweep() {
  local processes pid program
  if ! processes=$(ps -A -ww -o pid=,etime=,args=); then
    echo "stop-leftovers.sh could not list the processes, so it stopped none." >&2
    return 0
  fi
  first="$tmp/cargo-mutants-$name-" second="$physical/cargo-mutants-$name-" awk -v age="$1" '
    BEGIN { first = ENVIRON["first"]; second = ENVIRON["second"] }
    {
      args = $0
      sub(/^ *[0-9]+ +[0-9:-]+ /, "", args)
      if (index(args, first) == 1) rest = substr(args, length(first) + 1)
      else if (index(args, second) == 1) rest = substr(args, length(second) + 1)
      else next
      if (rest !~ /^[A-Za-z0-9]+\.tmp\//) next
      n = split($2, part, /[-:]/)
      seconds = part[n] + 60 * part[n - 1] + (n > 2 ? 3600 * part[n - 2] : 0) + (n > 3 ? 86400 * part[1] : 0)
      if (seconds > age) print $1, $3
    }' <<< "$processes" | while read -r pid program; do
    if ! kill -s KILL "$pid" 2> /dev/null && ps -p "$pid" > /dev/null; then
      echo "Could not stop the leftover process $pid: $program" >&2
    else
      echo "Stopped the leftover process $pid: $program" >&2
    fi
  done || echo "stop-leftovers.sh could not read the processes, so it stopped none." >&2
}

# A stopped quest signals the script's whole group, and kills it a few seconds later, while cargo-mutants may still be
# stopping its tests, which can start an owner on their way out. So the script waits for the scan by checking every
# second whether it was signalled, which also catches a signal that came before the wait, and then stops the scan and
# sweeps every second until it has ended, then once more. bash reaps the scan when it ends, which kill -0 then reports,
# and wait then gives its status.
# The signal also ends the sleep it interrupts, which then fails, so a sleep's failure is accepted and the loop goes on
# to check the flag.
sweep -1
if [ -n "$stopped" ]; then
  sweep -1
  exit "$stopped"
fi
"$@" &
scan=$!
seconds=0
while [ -z "$stopped" ] && kill -0 "$scan" 2> /dev/null; do
  sleep 1 || true
  seconds=$((seconds + 1))
  if [ $((seconds % 60)) = 0 ]; then sweep $((2 * timeout)); fi
done
status=0
if [ -n "$stopped" ]; then
  status=$stopped
  kill -s TERM "$scan" 2> /dev/null || true
  while kill -0 "$scan" 2> /dev/null; do
    sweep -1
    sleep 1 || true
  done
else
  wait "$scan" || status=$?
fi
sweep -1
exit "$status"
