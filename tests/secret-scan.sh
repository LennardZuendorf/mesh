#!/usr/bin/env bash
# Secret scan for a commit: a tracked-path invariant plus a high-signal token pattern scan over
# the files at a git revision.
#
# Why not gitleaks: gitleaks is what CI's secret-scan job runs, but this gate has to work on a
# box with no gitleaks binary and no network, and it must be able to go red. The patterns below
# are the high-signal subset of gitleaks' default set, and the path allowlist is read from
# .gitleaks.toml so the two scanners agree on what is a template rather than a secret.
#
# Judging the commit, not the working tree: files are read from <rev> (default HEAD) with
# `git grep <rev>`, so an untracked or modified file cannot hide a leak and cannot invent one.
#
# Usage: bash tests/secret-scan.sh [--rev <rev>]
# Exit: 0 clean, 1 findings, 2 cannot scan (not a git checkout, bad rev, nothing to scan).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

REV=HEAD
while [ $# -gt 0 ]; do
  case $1 in
    --rev) [ $# -ge 2 ] || { echo "xx secret scan: --rev needs a revision" >&2; exit 2; }; REV=$2; shift 2 ;;
    -h|--help) echo "usage: bash tests/secret-scan.sh [--rev <rev>]"; exit 0 ;;
    *) echo "xx secret scan: unknown argument: $1" >&2; exit 2 ;;
  esac
done

git rev-parse --git-dir >/dev/null 2>&1 || { echo "xx secret scan: $ROOT is not a git checkout" >&2; exit 2; }
git rev-parse --verify --quiet "$REV^{commit}" >/dev/null || { echo "xx secret scan: no such revision: $REV" >&2; exit 2; }
full=$(git rev-parse --verify "$REV^{commit}")

# High-signal credential shapes. Deliberately narrow: a false positive makes the gate red on a
# clean commit, which is how a gate stops being trusted. Long random-looking values that are not
# tied to a known credential shape belong to a human review, not this check.
PATTERNS=(
  '-----BEGIN [A-Z ]*PRIVATE KEY-----'
  'gh[pousr]_[A-Za-z0-9]{36}'
  'github_pat_[A-Za-z0-9_]{22,}'
  'AKIA[0-9A-Z]{16}'
  'xox[baprs]-[0-9A-Za-z-]{10,}'
  'sk-[A-Za-z0-9]{32,}'
  'sk-(proj|ant)-[A-Za-z0-9_-]{20,}'
  'AIza[0-9A-Za-z_-]{35}'
  'eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{10,}'
)

# Path allowlist from .gitleaks.toml's [[allowlists]] paths = [ '''regex''', ... ] blocks.
# Missing file or no block means no allowlist: stricter, never looser.
ALLOW=()
if [ -f .gitleaks.toml ]; then
  while IFS= read -r pat; do
    [ -n "$pat" ] && ALLOW+=("$pat")
  done < <(sed -n '/^[[:space:]]*paths[[:space:]]*=[[:space:]]*\[/,/^[[:space:]]*\]/p' .gitleaks.toml \
           | sed -n "s/^[[:space:]]*'''\(.*\)''',\{0,1\}[[:space:]]*$/\1/p")
fi

allowlisted() { # <repo-relative path>
  local f=$1 p
  for p in "${ALLOW[@]+"${ALLOW[@]}"}"; do
    printf '%s\n' "$f" | grep -qE -- "$p" && return 0
  done
  return 1
}

findings=0
report() { printf 'xx secret scan: %s\n' "$1"; findings=$((findings + 1)); }

# --- files that must never be tracked, whatever they contain --------------------------------
tracked=$(git ls-tree -r --name-only "$full")
[ -n "$tracked" ] || { echo "xx secret scan: commit $full has no files to scan" >&2; exit 2; }
while IFS= read -r f; do
  [ -n "$f" ] || continue
  case $f in
    secrets/*|.env|.env.*|repos.local.json|*.pem|*.p12|id_rsa|id_ed25519) report "tracked path must be git-ignored: $f" ;;
  esac
done <<< "$tracked"
files=$(printf '%s\n' "$tracked" | grep -c . || true)

# --- credential-shaped content ----------------------------------------------------------------
args=()
for p in "${PATTERNS[@]}"; do args+=(-e "$p"); done
hits=$(git grep -n -I -E "${args[@]}" "$full" -- . || true)
if [ -n "$hits" ]; then
  while IFS= read -r hit; do
    [ -n "$hit" ] || continue
    rest=${hit#"$full:"}
    path=${rest%%:*}
    allowlisted "$path" && continue
    report "${rest}"
  done <<< "$hits"
fi

if [ "$findings" != 0 ]; then
  printf 'xx secret scan FAILED (%d finding(s) in %s)\n' "$findings" "$full" >&2
  exit 1
fi
printf '==> secret scan OK (%s tracked files, %d patterns, %d allowlisted paths)\n' \
  "$files" "${#PATTERNS[@]}" "${#ALLOW[@]}"
