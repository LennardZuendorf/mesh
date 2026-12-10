---
type: feature-plan
feature: reviewed-cutover
sibling: ../specs/2026-10-28-reviewed-cutover-design.md
parent: ../../spec/plan.md
updated: 2026-11-01
---
# Reviewed cutover Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Provide a reviewable migration preview, an explicit checked cutover, and recoverable macOS scheduler ownership handoff.

**Architecture:** CLI migration preview uses read-only remote advertisements. Explicit apply fetches and compares every target before source writes, then calls core/daemon APIs. Git migration markers and live scheduler artifacts are authoritative; the local journal is a recovery cache only.

**Tech Stack:** The workspace's pinned supported Rust toolchain / edition `2024` / resolver `3`, `meshed-cli`, daemon control API, installed Git CLI, macOS `13+` per-user LaunchAgent packaging, disposable source repositories and scheduler fixtures. Revalidate packaging compatibility from official documentation before implementation.

**Spec:** [feature design](../specs/2026-10-28-reviewed-cutover-design.md).

## Global Constraints

- Existing installation remains active until an explicitly approved cutover.
- Migration apply requires explicit invocation and an unchanged reviewed plan digest.
- Exactly one scheduler owns a repository; do not enable Meshed until the old scheduler is confirmed inactive.
- Never clear Git locks, reset, rebase, stash, auto-abort, force-push, or choose conflict winners.
- No commits to the development repository, installation, live repository operation, or scheduler activation without separate explicit approval.
- Before any operational completion claim, verify installed binary hash, completed scheduler cycle exit, and actual remote branch heads.

## Review Focus

1. Stale preview after a remote or source advance; test `migration::apply_rejects_stale_plan_without_mutation` in `reviewed-cutover/2`.
2. Old scheduler process alive with unavailable or ambiguous lock; test `migration::ambiguous_legacy_owner_blocks_without_enabling_daemon_and_preserves_stale_lock` in `reviewed-cutover/2`.
3. Failure between stopping legacy and enabling Meshed; test `migration::crash_after_legacy_stop_remains_paused` in `reviewed-cutover/2`.
4. Rollback when source moved to checkpoint branch and has new edits; test `migration::rollback_preserves_moved_source_and_keeps_legacy_disabled` in `reviewed-cutover/3`.
5. A cached success with no completed installed cycle or changed remote heads; test `migration::verification_requires_hash_exit_and_fresh_remote_heads` in `reviewed-cutover/4`.

---

## Units

### reviewed-cutover/1

**Unit:** Deterministic migration preview

**Files:** Create `crates/meshed-cli/src/migration.rs`; extend `crates/meshed-cli/tests/migration.rs`.

**Interfaces:** Implement `async fn preview(config_path: &Path, now: DateTime<Utc>, runner: &impl GitRunner) -> Result<MigrationPlan, MigrationError>` and canonical digest calculation from the [feature design](../specs/2026-10-28-reviewed-cutover-design.md#owned-files-and-public-interface).

**Requirements:** reviewed-cutover:R1  
**Dependencies:** —

- [ ] Add `preview_is_read_only_and_lists_exact_actions`, `preview_uses_ls_remote_without_fetch_or_repo_write`, `preview_digest_is_stable`, `later_apply_time_does_not_invalidate_unchanged_preview`, and `preview_blocks_unsupported_layout_or_owner`; assert config bytes, refs, worktrees, scheduler state, and remote state unchanged.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; require new tests to fail before implementation.
- [ ] Implement canonical root/remote/source inspection with `git ls-remote` only, migration action list, rollback and permission summary, and deterministic digest without fetch or repository writes.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; require all preview assertions pass.

### reviewed-cutover/2

**Unit:** Explicit apply and recoverable repository transition

**Files:** Modify `crates/meshed-cli/src/migration.rs`; extend `crates/meshed-cli/tests/migration.rs`.

**Interfaces:** Implement `async fn apply(plan: &MigrationPlan, approved_digest: Sha256Digest, ctx: &MigrationContext) -> Result<MigrationReport, MigrationError>` and `async fn inspect_recovery(operation_id: OperationId, ctx: &MigrationContext) -> Result<RecoveryReport, MigrationError>`.

**Requirements:** reviewed-cutover:R1, reviewed-cutover:R2, reviewed-cutover:R3  
**Dependencies:** reviewed-cutover/1

- [ ] Add `apply_requires_explicit_matching_digest`, `apply_fetches_all_targets_to_private_refs_before_branch_writes`, `apply_rejects_stale_plan_without_mutation`, `apply_journals_each_transition`, `ambiguous_legacy_owner_blocks_without_enabling_daemon_and_preserves_stale_lock`, `crash_after_legacy_stop_remains_paused`, `own_scheduler_transition_is_not_stale_preview`, `shared_locks_precede_planning_reads`, `paused_daemon_receives_mode_transition_after_migration_lock_release`, `mode_handoff_rechecks_external_edit_and_stays_paused`, `locks_released_before_daemon_cycle_wait`, and the corresponding Review Focus cases.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; require failures before behavior is added.
- [ ] Implement Git-marker-first checked actions with a journal cache, daemon queue exclusion, repeated state checks, legacy scheduler stop-before-daemon-enable sequencing, and inspect-only recovery for ambiguous states. Start the paused control daemon, verify its endpoint and release migration-owned locks before sending `HistoryCommand::CommitModeTransition { repo_id, expected_revision, expected_source_head }`; consume `HistoryModeTransitionV1` with paused history mode before resume. An interrupted or unmatched handoff stays paused and cannot dispatch the wrong engine.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; verify crash injection at every action boundary and unchanged source/index on blocked cases.

### reviewed-cutover/3

**Unit:** Safe rollback and macOS packaging

**Files:** Modify `crates/meshed-cli/src/migration.rs`; create `packaging/macos/launchd/com.meshed.daemon.plist`, `packaging/macos/install.sh`, `packaging/macos/README.md`, and `docs/operators/cutover.md`; extend `crates/meshed-cli/tests/migration.rs`.

**Interfaces:** Implement `async fn rollback(plan: &MigrationPlan, ctx: &MigrationContext) -> Result<RollbackReport, MigrationError>`; package layout exposes a versioned daemon binary and disabled per-user LaunchAgent plist until explicit activation. Tauri v2 is a per-user `LSUIElement` client; do not add Tauri autostart or `SMAppService` helper registration in this cutover.

**Requirements:** reviewed-cutover:R2, reviewed-cutover:R3  
**Dependencies:** reviewed-cutover/2

- [ ] Add `rollback_safe_only_when_legacy_layout_still_compatible`, `rollback_preserves_moved_source_and_keeps_legacy_disabled`, `packaged_job_is_disabled_by_default`, and `operator_guide_lists_recovery_evidence`.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; require the moved-source regression and safe rollback cases to fail before implementation.
- [ ] Implement read-only rollback assessment, blocked state for moved source/later edits/remote advances, exact disabled-by-default package identity, and operator steps for inspect/pause/recover.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; confirm rollback does not discard files, refs, branches, or index state.

### reviewed-cutover/4

**Unit:** Cutover evidence and acceptance rehearsal

**Files:** Complete `crates/meshed-cli/src/migration.rs`, `packaging/macos/launchd/com.meshed.daemon.plist`, `packaging/macos/install.sh`, `packaging/macos/README.md`, and `docs/operators/cutover.md`; extend `crates/meshed-cli/tests/migration.rs`.

**Interfaces:** Verify report state `verified` only when installed SHA-256, completed scheduler exit/time, and fresh actual per-target branch heads are present. No new automatic activation entry point is added.

**Requirements:** reviewed-cutover:R3  
**Dependencies:** reviewed-cutover/1, reviewed-cutover/2, reviewed-cutover/3

- [ ] Add `verification_requires_hash_exit_and_fresh_remote_heads`, full apply/rollback crash matrix rehearsal, and a test proving preview/apply do not execute in CLI default/status commands.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; verify the evidence and one-scheduler invariants fail before wiring the completed report.
- [ ] Implement final evidence assembly and operator report; preserve stdout and stderr from scheduler and Git children.
- [ ] Run `cargo fmt --all -- --check`; require exit 0.
- [ ] Run `cargo clippy -p meshed-cli --all-targets -- -D warnings`; require exit 0 and no warnings.
- [ ] Run `cargo test -p meshed-cli --test migration -- --nocapture`; require all migration tests pass.
- [ ] Evidence: archive test output, plan digest, fixture Git refs/tree/index snapshots before and after each injected crash, scheduler fixture transitions, installed-hash fixture, and independently fetched bare-remote heads. Do not activate a live scheduler or touch live remotes.

## Feature gate

Per the root feature sequence, `reviewed-cutover` starts only after `tauri-application` is DONE. This feature does not implement desktop UI behavior.

## Spec vs implementation

This is greenfield Rust/packaging work; no Rust workspace or Meshed launchd package currently exists. The legacy Node.js runner and its scheduler remain separate until a separately approved ship operation.

## Requirements Trace

| Requirement | Units | Evidence |
|---|---|---|
| reviewed-cutover:R1 | reviewed-cutover/1, reviewed-cutover/2 | read-only preview, stable digest, stale-plan and unsupported-layout tests |
| reviewed-cutover:R2 | reviewed-cutover/2, reviewed-cutover/3 | action journal, injected failures, recovery and moved-source rollback tests |
| reviewed-cutover:R3 | reviewed-cutover/2, reviewed-cutover/4 | mutual scheduler exclusion, binary hash, completed exit and live-head evidence contract |

## Verification

Run `cargo fmt --all -- --check`, `cargo clippy -p meshed-cli --all-targets -- -D warnings`, and `cargo test -p meshed-cli --test migration -- --nocapture` as separate commands. Passing evidence includes exact exit output, unchanged source/index/remotes on blocked paths, and one scheduler owner in every fixture. The later ship gate requires approved release, explicit cutover approval, installed hash, completed scheduler cycle, and actual remote branch heads.
