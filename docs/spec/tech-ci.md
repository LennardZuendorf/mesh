---
type: tech-topic
parent: tech.md
scope: ci
covers: checks, change rules, test placement
updated: 2026-12-27
---

# Mesh — CI and tests

`ci.yml` runs on pull requests and `main`; `release.yml` runs on tags. The
[technical root](tech.md) defines the engine contract these checks protect.

| Job | Command | Holds |
|---|---|---|
| `changes` | `scripts/secret-scan.sh`, `scripts/changes.mjs` | secret scan; which jobs run, and which parts inside them |
| `spec` | `task spec` | the spec tree |
| `lint` | `task lint` | format, clippy, Node and shell syntax, workflows, secret scan |
| `test (macos)` | `task test` | Rust, shared tests, CLI and daemon integration, panel, renderer; macOS only, clippy included |
| `e2e (macos)` | `task e2e` | the packaged Mesh.app |


## Rules

- A pull request runs one workflow. `ci` is the only check a ruleset requires; it fails unless
  every check succeeded or was skipped on purpose.
- The change rules name what may be skipped. No rule, an empty or failed comparison and a manual
  run select everything, so a forgotten path costs time, never safety.
- The secret scan is never skipped. `task check` also scans uncommitted files.
- Check names and `task` commands are the same in all of the owner's repositories.
- A newer push cancels the pull request's older run. Runs on `main` are never cancelled.
- `scripts/changes.mjs` holds the rules for CI and `task check`; `scripts/check.mjs` holds the
  commands.

## Tests

- Behaviour both engines share is in `repo-sync.test.mjs`. Rust tests are in
  `crates/<crate>/tests/`.
- A test covers product behaviour. Docs wording, source text and the shape of CI are not tested;
  the change rules are, because a wrong rule skips a real check.
