#!/usr/bin/env bash
# Secret scan for a commit: a tracked-path invariant plus a high-signal token pattern scan over
# the files at a git revision.
#
# The patterns are a narrow, high-signal subset of gitleaks' default set, so the scan needs no
# binary and no network. Paths allowlisted in .gitleaks.toml, when present, are skipped.
#
# Judging the commit, not the working tree: files are read from <rev> (default HEAD) with
# `git grep <rev>`, so an untracked or modified file cannot hide a leak and cannot invent one.
# With --worktree it judges the working tree instead: tracked and new files, not ignored ones.
#
# A finding names the path and line, never the match: CI logs keep what is printed.
#
# Usage: bash scripts/secret-scan.sh [--rev <rev> | --worktree]
# Exit: 0 clean, 1 findings, 2 cannot scan (not a git checkout, bad rev, nothing to scan).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

REV=HEAD
WORKTREE=
while [ $# -gt 0 ]; do
  case $1 in
    --rev) [ $# -ge 2 ] || { echo "xx secret scan: --rev needs a revision" >&2; exit 2; }; REV=$2; shift 2 ;;
    --worktree) WORKTREE=1; shift ;;
    -h|--help) echo "usage: bash scripts/secret-scan.sh [--rev <rev> | --worktree]"; exit 0 ;;
    *) echo "xx secret scan: unknown argument: $1" >&2; exit 2 ;;
  esac
done

git rev-parse --git-dir >/dev/null 2>&1 || { echo "xx secret scan: $ROOT is not a git checkout" >&2; exit 2; }
git rev-parse --verify --quiet "$REV^{commit}" >/dev/null || { echo "xx secret scan: no such revision: $REV" >&2; exit 2; }
full=$(git rev-parse --verify "$REV^{commit}")

# High-signal credential shapes. Deliberately narrow: a false positive makes the check red on a
# clean commit, which is how a check stops being trusted. Long random-looking values that are not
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
allowlist() { # the .gitleaks.toml that belongs to what is scanned
  if [ -n "$WORKTREE" ]; then cat .gitleaks.toml 2>/dev/null || true
  else git show "$full:.gitleaks.toml" 2>/dev/null || true; fi
}
ALLOW=()
while IFS= read -r pat; do
  [ -n "$pat" ] && ALLOW+=("$pat")
done < <(allowlist | sed -n '/^[[:space:]]*paths[[:space:]]*=[[:space:]]*\[/,/^[[:space:]]*\]/p' \
         | sed -n "s/^[[:space:]]*'''\(.*\)''',\{0,1\}[[:space:]]*$/\1/p")

allowlisted() { # <repo-relative path>
  local f=$1 p
  for p in "${ALLOW[@]+"${ALLOW[@]}"}"; do
    grep -qE -- "$p" <<< "$f" && return 0
  done
  return 1
}

findings=0
report() { printf 'xx secret scan: %s\n' "$1"; findings=$((findings + 1)); }

# Listings and hits go through a file: they are NUL-separated, so git never quotes a name, and a
# failing git command is seen instead of looking like an empty result.
out=$(mktemp)
errors=$(mktemp)
trap 'rm -f "$out" "$errors"' EXIT

# --- files that must never be tracked, whatever they contain --------------------------------
if [ -n "$WORKTREE" ]; then git ls-files -z --cached --others --exclude-standard >"$out"
else git ls-tree -r -z --name-only "$full" >"$out"; fi || { echo "xx secret scan: cannot list files" >&2; exit 2; }
files=0
while IFS= read -r -d '' f; do
  files=$((files + 1))
  case /$f in
    */.env.example) ;;
    */secrets/*|*/.env|*/.env.*|*/repos.local.json|*.pem|*.p12|*/id_rsa|*/id_ed25519)
      report "tracked path must be git-ignored: $f" ;;
  esac
done <"$out"
[ "$files" != 0 ] || { echo "xx secret scan: nothing to scan" >&2; exit 2; }

# --- credential-shaped content ----------------------------------------------------------------
args=()
for p in "${PATTERNS[@]}"; do args+=(-e "$p"); done
search() { # <git grep arguments...>: matches into $out
  local status=0
  git -c core.quotePath=false grep -z -n -I -E "${args[@]}" "$@" -- . >"$out" 2>"$errors" || status=$?
  cat "$errors" >&2
  # 1 is "no match"; anything higher means the scan did not happen. A file git cannot read is only
  # reported on stderr and still exits 0 or 1.
  if [ "$status" -gt 1 ] || grep -qE '^(error|fatal):' "$errors"; then
    echo "xx secret scan: git grep could not read everything (status $status)" >&2
    exit 2
  fi
}
seen=$'\n'
judge() { # report the matches in $out, each place once
  local path line
  while IFS= read -r -d '' path && IFS= read -r -d '' line && IFS= read -r _; do
    [ -n "$WORKTREE" ] || path=${path#"$full:"}
    case $seen in *$'\n'"$path:$line"$'\n'*) continue ;; esac
    seen+="$path:$line"$'\n'
    allowlisted "$path" && continue
    report "credential-shaped text at $path:$line"
  done <"$out"
}
if [ -n "$WORKTREE" ]; then
  search; judge            # tracked files as they are now, ignored ones included
  search --cached; judge   # what is staged
  search --untracked; judge # new files
else
  search "$full"; judge
fi

what=$full
[ -z "$WORKTREE" ] || what="the working tree"
if [ "$findings" != 0 ]; then
  printf 'xx secret scan FAILED (%d finding(s) in %s)\n' "$findings" "$what" >&2
  exit 1
fi
printf '==> secret scan OK (%s files, %d patterns, %d allowlisted paths)\n' \
  "$files" "${#PATTERNS[@]}" "${#ALLOW[@]}"
