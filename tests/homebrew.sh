#!/usr/bin/env bash
# Homebrew render tests: `sh packaging/homebrew/render.test.sh`, the same check CI runs. Invoked
# by tests/verify.sh (which publishes the result as the `vm/homebrew` commit status).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

if sh packaging/homebrew/render.test.sh; then
  printf '==> homebrew OK (packaging/homebrew/render.test.sh)\n'
else
  printf 'xx homebrew FAILED (packaging/homebrew/render.test.sh)\n' >&2
  exit 1
fi
