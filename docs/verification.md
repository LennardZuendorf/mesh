# Verification gate

`tests/verify.sh` runs this repository's gate **on the machine it is invoked on** and publishes
each outcome as a GitHub **commit status** on a commit SHA. It exists so a pull request can still
be gated while GitHub Actions is unavailable (or, on a private repo, out of hosted minutes):
posting a status is one API call, not a workflow run, and consumes no hosted minutes.

```sh
task verify -- --pr 42            # gate the PR's head commit and publish five statuses
task verify -- --sha <sha>        # gate an explicit commit (default: HEAD)
task verify -- --dry-run          # run the gate, print what would be published, publish nothing
./tests/verify.sh --pr 42         # the same, without go-task
```

## Status contexts

| context | script | maps to CI (`.github/workflows/ci.yml`) |
|---|---|---|
| `vm/lint` | `tests/lint.sh` | *Format* (`cargo fmt --all -- --check`), plus `node --check` on `repo-sync.mjs` and `repo-sync.test.mjs`, `sh -n` on `packaging/homebrew/render` and `render.test.sh`, and shellcheck over the tracked `tests/*.sh` when it is installed |
| `vm/tests` | `tests/run.sh` | *Rust tests* (`cargo test --workspace --all-targets --locked`) and the tracked shell gate tests in `tests/unit/*.sh` |
| `vm/cli` | `tests/cli.sh` | *Node CLI tests* (`node --test repo-sync.test.mjs`) |
| `vm/homebrew` | `tests/homebrew.sh` | *Homebrew render* (`sh packaging/homebrew/render.test.sh`) |
| `vm/secret-scan` | `tests/secret-scan.sh` | Not in CI's current workflow: a commit-scoped tracked-path invariant plus a high-signal token scan of the commit at the gated SHA (`git grep <sha>`), sharing `.gitleaks.toml`'s path allowlist with CI when that file exists |

## Prerequisites

`vm/lint` needs `bash`, `cargo` (with the `rustfmt` component) and `node`; `vm/tests` needs
`bash` and `cargo`; `vm/cli` needs `bash` and `node`; `vm/homebrew` needs `bash` and `sh` (the
`render.test.sh` suite uses `sha256sum` or `shasum`, one of which every Unix has); `vm/secret-scan`
needs `git`. The gate also needs `gh` and `jq` to publish, and `jq` to resolve `--pr`. An arm
whose prerequisite is missing on the machine publishes `pending` naming the gap; it never falls
back to a partial run or a `success`.

## Rules the script enforces, and why

- **Nothing is published as `success` that did not actually run.** An arm whose prerequisite is
  missing posts `pending` with the reason; a failing arm posts `failure`, produced by the tool.
  `tests/verify.sh` exits `3` when anything was skipped and `1` when anything failed, so a green
  local terminal is not a green commit.
- **No credentials means no publication.** `gh auth status` is checked before any check runs;
  without it the script exits `2` and posts nothing. `--dry-run` is the way to get a local verdict
  without publishing.
- **It only vouches for the commit it judged.** A worktree that is not the PR head, that has
  uncommitted tracked changes, or a `--sha` whose tree is not the one checked out, posts `error`
  for every arm rather than describing a different tree as that commit's verdict. The secret scan
  reads the commit (`git grep <sha>`), not the working tree.
- **It is read-only.** The gate never writes to the repository: the suites are invoked as they
  are, with no autofix and no rewrite, and the only side effect is the status post.

`gh pr checks <n>` lists these contexts next to any Actions checks. Merging still requires the
usual approval; `task verify` publishes *static* evidence (build, lint, tests on this machine),
never a live scheduler cycle, a release, or a tag. `tests/unit/verify-gate.sh` pins the rules
above against a throwaway repo with a stubbed `gh`.
