#!/usr/bin/env bash
# Writes a quest's ledger, QUEST.csv on the branch ledger (quests/README.md#the-ledgers), QUEST being mutants or tidy.
# Each write commits the fetched ledger's tree with only QUEST.csv replaced and pushes it. When another run, of either
# quest, pushed first, the push is refused, and the write starts again, five times at most.
#
#   quests/ledger.sh QUEST claim
#     In a quest's workspace with PANDRA_QUEST_ID set, claims the commits of main's first-parent history after the
#     file's first row that have no row, oldest first, with the status running: a mutants run the first one, a tidy
#     run the first one and those right after it that have no row either, up to 5. When the file already has rows of
#     this run, it claims nothing and takes them. It moves the workspace's branch to the commit of main it read, and
#     prints the commit before the first, the last, and that commit of main as range.json's JSON. It refuses before it
#     changes anything unless HEAD is the quest's own branch and the worktree is clean, and keeps the commit it started
#     at in refs/worktree/quest-start, from which the quest's range step reads this script.
#     It also stops, before it pushes a row or moves HEAD, when a commit that decides the range names no commit of
#     main's first-parent history: for a new claim the file's first row, and for the rows it takes the first and the
#     last, which give the range's base and end. So the ledger can choose only a range of main's commits to build.
#   quests/ledger.sh QUEST record RUN STATUS [REPORT]
#     Sets the status (clean, changed, blocked, or failed), the report (#N), and the end time of RUN's rows.
#   quests/ledger.sh QUEST release RUN
#     Removes RUN's rows, so the next claim takes those commits again.
set -euo pipefail

# Commits the ledger on stdin as $file in the tree of the commit $1, with the message $2, and pushes it; fails when the
# push is refused. $1 is the commit fetched, not origin/ledger, which another run's push in this repository moves.
push() {
  local blob tree commit
  blob=$(git hash-object -w --stdin) &&
    tree=$({ git ls-tree "$1" | awk -F '\t' -v file="$file" '$2 != file'; printf '100644 blob %s\t%s\n' "$blob" "$file"; } | git mktree) &&
    commit=$(git commit-tree "$tree" -p "$1" -m "$2") &&
    git push --quiet origin "$commit:refs/heads/ledger"
}

# Fetches the ledger, or with "main" also main, each into its remote-tracking ref, so a single-branch clone gets both.
fetch() {
  git fetch --quiet origin +refs/heads/ledger:refs/remotes/origin/ledger ${1:++refs/heads/main:refs/remotes/origin/main}
}

# Prints the full commit of the ledger's commit field $1, and stops unless it names a commit of main's first-parent
# history ($mainline): the ledger has writers of its own, and the quest checks out and builds the range its rows give.
commit_of() {
  local full
  if [[ $1 =~ ^[0-9a-f]{12}$ ]] && full=$(git rev-parse --verify --quiet "$1^{commit}") && grep -qxF "$full" <<< "$mainline"; then
    echo "$full"
  else
    echo "The ledger's commit $1 is not on main's first-parent history." >&2
    exit 1
  fi
}

# Moves the workspace's branch to the commit of main $2 and prints the commit before the first of the rows $1, the last,
# and $2.
take() {
  local base end
  base=$(commit_of "$(head -n 1 <<< "$1" | cut -d, -f2)")
  base=$(git rev-parse --verify "$base^")
  end=$(commit_of "$(tail -n 1 <<< "$1" | cut -d, -f2)")
  git reset --quiet --hard "$2"
  printf '{"base":"%s","end":"%s","main":"%s"}\n' "$base" "$end" "$2"
}

claim() {
  local id=${PANDRA_QUEST_ID:-} run branch status shallow main ledger csv own first held commits commit rows n now pr
  run=${id:0:12}
  [ -n "$run" ] || { echo "PANDRA_QUEST_ID is not set: run claim as a quest's step." >&2; exit 1; }
  # claim moves HEAD with git reset --hard, so it refuses on any branch but the quest's own, in a worktree with changes,
  # and when git status fails. A detached HEAD fails symbolic-ref, which refuses too. Untracked files are listed whatever
  # status.showUntrackedFiles says, since the reset overwrites one at a path the new commit tracks.
  if ! status=$(git status --porcelain --untracked-files=normal) || [ -n "$status" ] || ! branch=$(git symbolic-ref --quiet HEAD) ||
    [ "$branch" != "refs/heads/pandra/$run" ]; then
    echo "Run the quest with --worktree: claim moves its workspace's branch, which must be the quest's own and clean." >&2
    exit 1
  fi
  git rev-parse --quiet --verify refs/worktree/quest-start > /dev/null || git update-ref refs/worktree/quest-start HEAD
  # A shallow clone lacks the commits before its cut, which the claim lists and take's ^ reads.
  shallow=$(git rev-parse --is-shallow-repository)
  if [ "$shallow" = true ]; then
    git fetch --quiet --unshallow origin +refs/heads/main:refs/remotes/origin/main
  fi
  for _ in 1 2 3 4 5; do
    fetch main
    # One commit of main for the check and the claim, since another run's fetch in this repository moves the ref.
    main=$(git rev-parse refs/remotes/origin/main)
    mainline=$(git rev-list --first-parent "$main")
    ledger=$(git rev-parse refs/remotes/origin/ledger)
    csv=$(git show "$ledger:$file")
    # A rerun of the step, as a resume runs it, takes the rows this run already pushed.
    own=$(awk -F, -v run="$run" 'NR > 1 && $4 == run' <<< "$csv")
    if [ -n "$own" ]; then take "$own" "$main"; return; fi
    first=$(commit_of "$(sed -n 2p <<< "$csv" | cut -d, -f2)")
    held=$(cut -d, -f2 <<< "$csv")
    commits=$(git rev-list --first-parent --reverse "$first..$main")
    now=$(date -u +%FT%RZ)
    rows='' n=0
    for commit in $commits; do
      if grep -qxF "${commit:0:12}" <<< "$held"; then
        if [ -n "$rows" ]; then break; fi
        continue
      fi
      pr=$(git log -1 --format=%s "$commit" | sed -nE 's/.*\(#([0-9]+)\)$/\1/p')
      rows+=$'\n'"$pr,${commit:0:12},running,$run,,$now,"
      n=$((n + 1))
      if [ "$n" -ge "$most" ]; then break; fi
    done
    [ -n "$rows" ] || { echo "main has no commit the ledger has no row for." >&2; exit 1; }
    rows=${rows#$'\n'}
    if push "$ledger" "$quest $run: claim $(cut -d, -f2 <<< "$rows" | paste -sd ' ')" <<< "$csv"$'\n'"$rows"; then take "$rows" "$main"; return; fi
  done
  echo "Other runs pushed to the ledger first five times." >&2
  exit 1
}

# Sets the status $2, the report $3, and the end time of the rows of the run $1, or removes them when $2 is empty, and
# pushes the ledger.
write() {
  local run=$1 status=$2 report=$3 ledger rows
  for _ in 1 2 3 4 5; do
    fetch
    ledger=$(git rev-parse refs/remotes/origin/ledger)
    rows=$(git show "$ledger:$file" | awk -F, -v OFS=, -v run="$run" -v status="$status" -v report="$report" -v at="$(date -u +%FT%RZ)" \
      'NR > 1 && $4 == run { found = 1; if (status == "") next; $3 = status; $5 = report; $7 = at } 1; END { exit !found }') ||
      { echo "The ledger has no row of the run $run." >&2; exit 1; }
    push "$ledger" "$quest $run: ${status:-release}" <<< "$rows" && return
  done
  echo "Other runs pushed to the ledger first five times." >&2
  exit 1
}

usage() {
  echo "Usage: quests/ledger.sh QUEST claim, quests/ledger.sh QUEST record RUN STATUS [REPORT], or quests/ledger.sh QUEST release RUN, where QUEST is mutants or tidy and STATUS is clean, changed, blocked, or failed" >&2
  exit 2
}

quest=${1:-}
case $quest in mutants) most=1 ;; tidy) most=5 ;; *) usage ;; esac
file=$quest.csv
case "${2:-} $#" in
  "claim 2") claim ;;
  "record 4" | "record 5")
    case $4 in clean | changed | blocked | failed) ;; *) usage ;; esac
    [ -n "$3" ] || usage
    write "$3" "$4" "${5:-}" ;;
  "release 3")
    [ -n "$3" ] || usage
    write "$3" "" "" ;;
  *) usage ;;
esac
