#!/usr/bin/env bash
# VM-side verification gate.
#
# Runs this repository's own gate on the machine it is invoked on — `tests/lint.sh`,
# `tests/run.sh`, `tests/cli.sh`, `tests/homebrew.sh` and `tests/secret-scan.sh` — then publishes
# the outcome as GitHub *commit statuses* on a commit's head SHA. Posting statuses is not GitHub
# Actions: it is one API call per check and consumes no hosted minutes, so a pull request can
# still be gated while Actions is unavailable.
#
# Honesty rules this script enforces:
#   * A check that did not run publishes `pending` with the missing prerequisite, never `success`.
#   * A failing check publishes `failure` — the red is produced by the tool, not by a reader.
#   * Without gh credentials nothing is published and the exit status is non-zero.
#   * A checkout that is not the commit being gated (wrong head, dirty worktree) is refused:
#     describing a different tree as that commit's verdict would be a lie.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PR=''
SHA_ARG=''
REPO_ARG=''
DRY=0

usage() {
  cat <<'USAGE'
usage: tests/verify.sh [--pr <n>] [--sha <sha>] [--repo <owner/name>] [--dry-run]

Runs this repository's gate on this machine and publishes the result as GitHub commit statuses
(contexts vm/lint, vm/tests, vm/cli, vm/homebrew, vm/secret-scan) on the gated commit.

  --pr <n>        gate the pull request's head commit (resolved with `gh pr view`)
  --sha <sha>     gate an explicit commit (default: HEAD)
  --repo <o/r>    repository to publish to (default: the GitHub path of `origin`)
  --dry-run       run every check, print what would be published, publish nothing

Exit status: 0 every check passed and was published; 1 a check failed; 2 nothing could be
published (no gh credentials, bad repo/sha, publishing error); 3 a check did not run because a
prerequisite was missing, or the checkout is not the commit, so nothing was called a success.
USAGE
}

while [ $# -gt 0 ]; do
  case $1 in
    --pr)
      [ $# -ge 2 ] || { echo "xx --pr needs a pull-request number" >&2; exit 2; }
      PR=$2; shift 2 ;;
    --sha)
      [ $# -ge 2 ] || { echo "xx --sha needs a commit" >&2; exit 2; }
      SHA_ARG=$2; shift 2 ;;
    --repo)
      [ $# -ge 2 ] || { echo "xx --repo needs owner/name" >&2; exit 2; }
      REPO_ARG=$2; shift 2 ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "xx unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

repo_from_origin() {
  local url
  url=$(git remote get-url origin 2>/dev/null) || return 1
  case $url in
    git@github.com:*) url=${url#git@github.com:} ;;
    ssh://git@github.com/*) url=${url#ssh://git@github.com/} ;;
    https://github.com/*) url=${url#https://github.com/} ;;
    *) return 1 ;;
  esac
  printf '%s' "${url%.git}"
}

REPO=${REPO_ARG:-}
if [ -z "$REPO" ]; then
  REPO=$(repo_from_origin || true)
  [ -n "$REPO" ] || {
    echo "xx cannot determine the repository: no GitHub 'origin' remote and no --repo" >&2
    exit 2
  }
fi

# Publishing is the point of the gate, so resolve credentials before spending minutes on checks.
need_gh=0
[ -n "$PR" ] && need_gh=1
[ "$DRY" = 0 ] && need_gh=1
if [ "$need_gh" = 1 ]; then
  command -v gh >/dev/null 2>&1 || {
    echo "xx gh is not on PATH — nothing can be published (use --dry-run for a local verdict)" >&2
    exit 2
  }
  if ! gh auth status >/dev/null 2>&1; then
    echo "xx gh is not authenticated — nothing was published" >&2
    echo "   (tests/verify.sh --dry-run runs the gate without publishing)" >&2
    exit 2
  fi
fi

PR_URL=''
if [ -n "$SHA_ARG" ]; then
  SHA=$SHA_ARG
elif [ -n "$PR" ]; then
  # Only fields `gh pr view` actually exposes: baseRepository is not one of them. REPO stays the
  # origin/--repo repository, which is the base for a same-repository PR.
  info=$(gh pr view "$PR" --json headRefOid,url 2>/dev/null) || {
    echo "xx cannot read pull request #$PR" >&2
    exit 2
  }
  SHA=$(printf '%s' "$info" | jq -r '.headRefOid // empty')
  PR_URL=$(printf '%s' "$info" | jq -r '.url // empty')
  [ -n "$SHA" ] || { echo "xx pull request #$PR has no head commit" >&2; exit 2; }
else
  SHA=$(git rev-parse HEAD)
fi
case $SHA in
  ''|*[!0-9a-f]*) echo "xx not a commit SHA: $SHA" >&2; exit 2 ;;
esac
TARGET_URL=${PR_URL:-https://github.com/$REPO/commit/$SHA}

printf '==> verifying %s at %s\n' "$REPO" "$SHA"

results_fail=0
results_pending=0
publish_fail=0
post_count=0

post_status() { # <state> <context> <description>
  local state=$1 ctx=$2 desc=$3
  desc=${desc:0:140}
  if [ "$DRY" = 1 ]; then
    printf 'would post %s: %s — %s\n' "$ctx" "$state" "$desc"
    return 0
  fi
  local args=(--method POST "repos/$REPO/statuses/$SHA"
              -f "state=$state" -f "context=$ctx" -f "description=$desc")
  if [ -n "$TARGET_URL" ]; then args+=(-f "target_url=$TARGET_URL"); fi
  if gh api "${args[@]}" >/dev/null 2>&1; then
    post_count=$((post_count + 1))
  else
    publish_fail=1
    printf 'xx could not publish the %s status\n' "$ctx" >&2
  fi
}

emit() { # <context> <state> <description>
  local ctx=$1 state=$2 desc=$3
  post_status "$state" "$ctx" "$desc"
  printf '%-16s %-8s %s\n' "$ctx" "$state" "$desc"
  case $state in
    success) ;;
    failure) results_fail=1 ;;
    *) results_pending=1 ;;
  esac
}

# The last summary line a check printed: `==> ...` on success, `xx ...` on failure. One line,
# at most 140 characters — GitHub's limit for a status description.
summary_of() { # <log file>
  local line
  line=$(grep -E '^(==>|xx) ' "$1" 2>/dev/null | tail -n 1 || true)
  line=${line#==> }
  line=${line#xx }
  line=${line//$'\r'/}
  [ -n "$line" ] || line='no summary line in the output'
  printf '%s' "${line:0:140}"
}

RUN_STATE=''
RUN_DESC=''
run_check() { # <script> [args...]
  local script=$1; shift
  local log st=0
  log=$(mktemp "${TMPDIR:-/tmp}/meshed-verify.XXXXXX")
  bash "$script" "$@" 2>&1 | tee "$log" || st=${PIPESTATUS[0]}
  RUN_DESC=$(summary_of "$log")
  if [ "$st" = 0 ]; then RUN_STATE=success; else RUN_STATE=failure; fi
  rm -f "$log"
}

# A prerequisite the arm cannot start without. Posting `pending` here — instead of running a
# half-check or claiming a pass — is the rule that keeps a skipped arm out of the merge gate.
require() { # <context> <tool>...
  local ctx=$1 t
  shift
  for t in "$@"; do
    if ! command -v "$t" >/dev/null 2>&1; then
      emit "$ctx" pending "skipped: $t not on PATH — this check did not run"
      return 1
    fi
  done
  return 0
}

refuse() { # <reason>
  local reason=$1
  emit vm/lint error "$reason"
  emit vm/tests error "$reason"
  emit vm/cli error "$reason"
  emit vm/homebrew error "$reason"
  emit vm/secret-scan error "$reason"
  exit 3
}

# The checkout must be the commit being judged. Both of these are refusals, not verdicts.
if [ -n "$PR" ] && [ -z "$SHA_ARG" ]; then
  head=$(git rev-parse HEAD)
  if [ "$head" != "$SHA" ]; then
    refuse "checkout $head is not the PR head; nothing was judged"
  fi
fi
if [ "$DRY" = 0 ] && [ -n "$(git status --porcelain -uno)" ]; then
  refuse "dirty worktree: the gate would not describe commit $SHA"
fi
# A `--sha` must name the tree that is actually checked out: running the suites here and posting
# the verdict on another commit's SHA would describe a tree nobody ran.
sha_tree=$(git rev-parse --verify --quiet "$SHA^{tree}" || true)
head_tree=$(git rev-parse --verify --quiet 'HEAD^{tree}' || true)
if [ "$DRY" = 0 ] && { [ -z "$sha_tree" ] || [ "$sha_tree" != "$head_tree" ]; }; then
  refuse "the checked-out tree is not commit $SHA (not present locally, or a different tree)"
fi

# --- the five arms a pull request is gated on ------------------------------------------------
if require vm/lint bash cargo node; then
  run_check ./tests/lint.sh
  emit vm/lint "$RUN_STATE" "$RUN_DESC"
fi

if require vm/tests bash cargo; then
  run_check ./tests/run.sh
  emit vm/tests "$RUN_STATE" "$RUN_DESC"
fi

if require vm/cli bash node; then
  run_check ./tests/cli.sh
  emit vm/cli "$RUN_STATE" "$RUN_DESC"
fi

if require vm/homebrew bash sh; then
  run_check ./tests/homebrew.sh
  emit vm/homebrew "$RUN_STATE" "$RUN_DESC"
fi

if require vm/secret-scan git; then
  run_check ./tests/secret-scan.sh --rev "$SHA"
  emit vm/secret-scan "$RUN_STATE" "$RUN_DESC"
fi

if [ "$DRY" = 1 ]; then
  printf '\n==> dry run: 5 status(es) would be published on %s, nothing was sent\n' "$SHA"
  if [ "$results_fail" = 1 ]; then exit 1; fi
  if [ "$results_pending" = 1 ]; then exit 3; fi
  exit 0
fi

if [ "$publish_fail" = 1 ]; then
  printf 'xx published %s status(es) and failed on at least one — the commit is not fully gated\n' \
    "$post_count" >&2
  exit 2
fi
if [ "$results_fail" = 1 ]; then exit 1; fi
if [ "$results_pending" = 1 ]; then exit 3; fi
exit 0
