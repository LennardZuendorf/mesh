#!/usr/bin/env bash
# Static checks: cargo fmt --check, node --check on both scripts, sh -n on the Homebrew renderer
# and its test, and (when installed) shellcheck over the tracked tests/*.sh. Invoked by
# `task lint` (Taskfile.yml) and tests/verify.sh (which publishes the result as the `vm/lint`
# commit status).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

fail=0
note() { printf '==> %s\n' "$*"; }
bad()  { printf 'xx %s\n' "$*" >&2; fail=1; }

note "cargo fmt --all -- --check"
cargo fmt --all -- --check || bad "cargo fmt found formatting drift"

note "node --check repo-sync.mjs repo-sync.test.mjs"
node --check repo-sync.mjs || bad "node --check failed: repo-sync.mjs"
node --check repo-sync.test.mjs || bad "node --check failed: repo-sync.test.mjs"

note "sh -n packaging/homebrew/render packaging/homebrew/render.test.sh"
sh -n packaging/homebrew/render || bad "sh -n failed: packaging/homebrew/render"
sh -n packaging/homebrew/render.test.sh || bad "sh -n failed: packaging/homebrew/render.test.sh"

if command -v shellcheck >/dev/null 2>&1; then
  note "shellcheck tracked tests/*.sh (severity=warning)"
  # Enumerate the git index, never the working tree: a gate that walks the tree judges the box.
  while IFS= read -r -d '' f; do
    [ -f "$f" ] || continue
    shellcheck --severity=warning "$f" || bad "shellcheck failed: $f"
  done < <(git ls-files -z -- tests | while IFS= read -r -d '' f; do
    case $f in *.sh) printf '%s\0' "$f" ;; esac
  done)
else
  note "shellcheck not on PATH — skipping (CI does not install it for this repo)"
fi

if [ "$fail" != 0 ]; then
  printf 'xx lint FAILED\n' >&2
  exit 1
fi
note "lint OK"
