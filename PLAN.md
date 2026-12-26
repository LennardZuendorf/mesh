# Central Repo Sync Implementation Plan

This is the historical implementation plan from 2026-10-22. The [root delivery state](docs/spec/plan.md) now owns the delivered source-project and reconciliation surfaces; the [development guide](README.md#contributing) records their current location.

> Use superpowers:executing-plans inline, test-driven-development, and one independent final review.

**Goal:** Build one reusable local Git sync tool and provide Brain configuration plus Agents integration instructions.
**Spec:** [SPEC.md](SPEC.md).
**Stack:** Node.js standard libraries, installed Apple Git, launchd.

## Files

- `repo-sync.mjs`: validated CLI, locking, Git cycle, grouped commits, independent pushes, plist renderer.
- `repo-sync.test.mjs`: real Git integration fixtures and command/config/timeout tests.
- `repos.brain.json`: example Brain configuration, not an activation.
- `repos.agents.example.json`: Agents configuration with per-agent groups, disabled until explicitly integrated.
- `README.md`: usage, Brain enablement, Agents registration, scheduler setup, logs and failure recovery.
- `docs/spec/lessons.md`: verified findings from this implementation.
- `AGENTS.md`: small active-rules digest for this central tool.

## repo-sync/1 — Runner (R1–R4)

- [x] Write behavior tests and observe assertion failures before production code exists.
- [x] Implement config validation, preflight, locks, snapshots, per-group commits, and independent pushes.
- [x] Run the complete integration suite against temporary Git repos.

## repo-sync/2 — Host integration (R5–R7)

- [x] Test then implement CLI selection/check/dry-run/plist rendering and command timeout.
- [x] Prepare Brain config and Agents example/instructions without changing Agents.
- [x] Run syntax, suite, plist, and read-only real Brain checks.
- [x] Obtain independent review. Fix important findings with regression tests.
- [x] Install central files and prepared Brain config without starting a scheduler or running real commit/push.
- [x] Present actual verification output and Agents instructions. Keep activation behind the ship gate.

Review focus: preserved staged changes across scopes, partial push failure/clean retry, unexpected gitlinks, ignored/Unicode/newline paths, stale lock ownership, noninteractive signing, timeout descendants, configuration/output symlinks.
