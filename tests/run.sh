#!/usr/bin/env bash
# Rust tests: the workspace suite CI runs on its ubuntu leg, plus this repo's tracked shell gate
# tests (tests/unit/*.sh). Invoked by `task test` (Taskfile.yml) and tests/verify.sh (which
# publishes the result as the `vm/tests` commit status).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

fail=0
note() { printf '==> %s\n' "$*"; }
bad()  { printf 'xx %s\n' "$*" >&2; fail=1; }

# --- shell gate tests (tracked only: an untracked test cannot gate a commit) -------------------
if ! git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  bad "tests FAILED: $ROOT is not a git work tree — cannot enumerate the tests this commit contains"
  exit 1
fi
unit=()
while IFS= read -r -d '' f; do
  case $f in
    tests/unit/*/*) continue ;;
    tests/unit/*.sh) unit+=("$f") ;;
  esac
done < <(git -C "$ROOT" ls-files -z -- tests/unit)
for t in "${unit[@]}"; do
  [ -f "$t" ] || { bad "tracked test file is missing from the working tree: $t"; continue; }
  note "gate test: $t"
  bash "$t" || bad "gate test failed: $t"
done

note "cargo test --workspace --all-targets --locked"
cargo test --workspace --all-targets --locked || bad "cargo test failed"

if [ "$fail" != 0 ]; then
  printf 'xx tests FAILED\n' >&2
  exit 1
fi
note "tests OK (gate tests, cargo test --workspace)"
