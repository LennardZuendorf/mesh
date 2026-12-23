#!/usr/bin/env bash
# Node CLI tests: the `node --test repo-sync.test.mjs` suite CI runs. Invoked by tests/verify.sh
# (which publishes the result as the `vm/cli` commit status).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

if node --test repo-sync.test.mjs; then
  printf '==> cli OK (node --test repo-sync.test.mjs)\n'
else
  printf 'xx cli FAILED (node --test repo-sync.test.mjs)\n' >&2
  exit 1
fi
