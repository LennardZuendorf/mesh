---
type: feature-plan
feature: daily-history
sibling: ../specs/2026-10-28-daily-history-design.md
parent: ../../spec/plan.md
updated: 2026-11-01
---
# Daily history Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver recoverable checkpoints, idempotent daily delta publication, safe checkpoint-epoch rollover, and verified retention.

**Architecture:** The daemon acquires and holds the per-repository queue permit while it invokes the core engine. The core engine uses the core-owned async `GitRunner` and never depends on daemon types. Append-only signed Git marker refs and daily-commit trailers make retries derive state from Git history, while test repositories and bare destinations prove every boundary.

**Tech Stack:** The workspace's pinned supported Rust toolchain / edition `2024` / resolver `3`; `meshed-core`, shared protocol/client and daemon; installed Git CLI; disposable repositories and bare remotes; injected UTC clock and `Europe/Stockholm` timezone.

**Spec:** [feature design](../specs/2026-10-28-daily-history-design.md).

## Global Constraints

- One Meshed writer device owns each repository and destination set.
- Full checkpoint or daily publication requires fresh confirmation from every enabled destination.
- Use normal Git commits, hooks, signing, fast-forward pushes, sanitized Git children, private candidate index/object storage, and command-scoped `rerere.enabled=false` for merges.
- Never force-push, reset, rebase, autostash, auto-abort, choose conflict winners, clear Git locks, or broadly prune refs.
- No commits to the development repository, installation, live repository operation, or scheduler activation without separate explicit approval.
- The user explicitly approved the deletion-only expected-tip lease policy in the [root retention contract](../../spec/tech.md#planned-application-architecture) on 2026-10-28. Runtime deletion remains disabled by default. After implementation-plan approval, test both the disabled transport and guarded authorized deletion; live use still requires the separate ship approval. Every other no-force restriction remains active.

## Review Focus

1. Marker vs daily-commit range mismatch, including duplicate same-day commits; pin in `history::publication_marker_conflict_blocks_without_mutation`.
2. DST boundary and UTC elapsed retention age; pin in `history::stockholm_day_and_elapsed_24h_are_distinct` in `daily-history/3`.
3. Marker push succeeds while daily push fails (and the inverse); pin in `history::partial_target_push_reuses_same_publication_commit` in `daily-history/3`.
4. Hook/signing failure after candidate preparation; pin in `history::failed_hook_preserves_source_and_records_phase` in `daily-history/2`.
5. Crash around branch switch with external source change; pin in `history::rollover_recheck_blocks_changed_source` in `daily-history/4`.

---

## Units

### daily-history/1

**Unit:** Marker formats and discovery

**Files:** Create `crates/meshed-core/src/history/mod.rs`, `crates/meshed-core/src/history/markers.rs`, and `crates/meshed-core/tests/history.rs`.

**Interfaces:** `PublicationId::stable_id() -> OperationId`; `PublicationMarker::encode() -> Result<Vec<u8>, MarkerError>`; `PublicationMarker::decode(bytes: &[u8]) -> Result<Self, MarkerError>`; `find_publication(ctx: &HistoryRepoContext, id: &PublicationId, runner: &impl GitRunner, operation: &OperationContext) -> Result<MarkerDiscovery, HistoryError>`. Use field schemas and ref paths from the [feature design](../specs/2026-10-28-daily-history-design.md#persistent-marker-and-ref-contract).

**Requirements:** daily-history:R3  
**Dependencies:** —

- [ ] Add tests `marker_round_trip_is_canonical`, `unknown_schema_key_blocks`, `broken_marker_parent_chain_blocks`, and `publication_marker_conflict_blocks_without_mutation`, `remote_marker_refs_map_only_to_standard_heads_namespace`; assert exact stable IDs, serialized bytes, no ref updates on invalid state and ordinary `refs/heads/meshed/metadata/...` push mappings.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; expect the named marker tests to fail before implementation and pass after.
- [ ] Implement typed marker records, deterministic encoding, path validation, parent-chain checking, daily trailer parsing, and collision detection.
- [ ] Run `cargo fmt --all -- --check`; require exit 0.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require all marker cases pass.

### daily-history/2

**Unit:** Checkpoint capture and delivery

**Files:** Create `crates/meshed-core/src/history/checkpoint.rs`; extend `crates/meshed-core/tests/history.rs`.

**Interfaces:** `async fn checkpoint::capture(ctx: &HistoryRepoContext, now: DateTime<Utc>, operation: &OperationContext, runner: &impl GitRunner) -> Result<CheckpointResult, HistoryError>`; `async fn checkpoint::deliver(ctx: &HistoryRepoContext, checkpoint: &CheckpointResult, operation: &OperationContext, runner: &impl GitRunner) -> Result<Vec<TargetOutcome>, HistoryError>`.

**Requirements:** daily-history:R1, daily-history:R3  
**Dependencies:** daily-history/1

- [ ] Add tests `checkpoint_requires_all_fetches_before_writes`, `checkpoint_commits_and_pushes_owned_ref`, `partial_checkpoint_push_reuses_same_sha`, `failed_hook_preserves_source_and_records_phase`, and `provider_rejecting_owned_branch_blocks_delivery`; assert HEAD/index/source preservation, standard `refs/heads/` mappings and per-target observed SHAs.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; verify the new cases fail for missing behavior.
- [ ] Implement fetch barrier, complete candidate validation, staged/unstaged overlap and gitlink rejection, normal commit, exact owned ref creation, and per-target retry.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require all named tests pass against temporary repos and bare remotes.

### daily-history/3

**Unit:** Captured-range daily publication

**Files:** Create `crates/meshed-core/src/history/publish.rs`; extend `crates/meshed-core/tests/history.rs`.

**Interfaces:** `async fn publish::capture_range(ctx: &HistoryRepoContext, day: NaiveDate, operation: &OperationContext, runner: &impl GitRunner) -> Result<PublicationMarker, HistoryError>`; `async fn publish::apply(ctx: &HistoryRepoContext, marker: &PublicationMarker, operation: &OperationContext, runner: &impl GitRunner) -> Result<PublicationResult, HistoryError>`; `async fn publish::verify_all(ctx: &HistoryRepoContext, marker: &PublicationMarker, operation: &OperationContext, runner: &impl GitRunner) -> Result<PublicationMarker, HistoryError>`.

**Requirements:** daily-history:R2, daily-history:R3  
**Dependencies:** daily-history/1, daily-history/2

- [ ] Add tests `daily_delta_preserves_independent_remote_history`, `daily_publication_creates_one_content_commit_per_day`, `empty_range_has_no_content_commit`, `later_source_edit_is_outside_captured_range`, `daily_conflict_preserves_merge_state`, `partial_target_push_reuses_same_publication_commit`, `stockholm_day_and_elapsed_24h_are_distinct`, and `two_day_offline_catchup_preserves_remote_only_content`, plus the three publication-related Review Focus cases.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; prove these tests fail before implementing publication.
- [ ] Implement immutable captured ranges, ordered destination reconciliation, three-way delta application, unique trailer discovery, single content commit, append-only marker updates, per-target retry, and fresh-fetch all-target verification.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require graph/tree assertions and exact one-commit/day assertions to pass.

### daily-history/4

**Unit:** Source integration and epoch rollover

**Files:** Create `crates/meshed-core/src/history/rollover.rs`; extend `crates/meshed-core/tests/history.rs`.

**Interfaces:** `async fn rollover::integrate_daily(ctx: &HistoryRepoContext, verified: &PublicationMarker, operation: &OperationContext, runner: &impl GitRunner) -> Result<Oid, HistoryError>`; `async fn rollover::prepare_and_switch(ctx: &HistoryRepoContext, verified: &PublicationMarker, operation: &OperationContext, runner: &impl GitRunner) -> Result<RolloverResult, HistoryError>`.

**Requirements:** daily-history:R4  
**Dependencies:** daily-history/3

- [ ] Add tests `rollover_candidate_tree_equals_captured_source`, `rollover_excludes_old_checkpoint_ancestry`, `rollover_defers_dirty_conflicted_or_unmarked_manual_source_but_accepts_signed_service_integration`, `rollover_rechecks_expected_tip_before_switch`, `rollover_recheck_blocks_changed_source`, `rollover_recovers_after_switch_before_marker`, `rollover_publishes_new_epoch_and_boundary_before_retention`, `partial_new_epoch_delivery_preserves_all_old_refs`, and the Review Focus source-change case.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; verify failures identify missing rollover safeguards.
- [ ] Implement verified daily integration, isolated candidate creation, expected-old marker transitions, tree/ancestry comparison, final source/index/HEAD checks, safe equivalent-tree switch, and all-target new-epoch/boundary delivery with fresh verification before retirement.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require tree identity, ancestry exclusion, and crash-recovery assertions to pass.

### daily-history/5

**Unit:** Guarded checkpoint retention

**Files:** Create `crates/meshed-core/src/history/retention.rs`; extend `crates/meshed-core/tests/history.rs`.

**Interfaces:** `async fn retention::eligible_refs(ctx: &HistoryRepoContext, now: DateTime<Utc>, operation: &OperationContext, runner: &impl GitRunner) -> Result<Vec<RetirementCandidate>, HistoryError>`; `async fn retention::retire(ctx: &HistoryRepoContext, candidate: &RetirementCandidate, operation: &OperationContext, runner: &impl GitRunner) -> Result<RetirementReport, HistoryError>`.

**Requirements:** daily-history:R5  
**Dependencies:** daily-history/4

- [ ] Add tests `retention_requires_elapsed_24h_and_all_target_coverage`, `retention_keeps_pending_or_manual_ranges`, `retirement_marker_precedes_exact_ref_delete`, `retirement_tip_mismatch_preserves_ref`, `retirement_never_deletes_foreign_refs`, `remote_pruning_disabled_without_policy_permission_preserves_all_refs`, `retirement_deletes_exact_epoch_and_candidate_refs`, `retirement_rev_list_all_has_no_old_epoch_ancestors`, `retirement_remote_delete_uses_exact_expected_tip_lease`, `retirement_marker_does_not_parent_checkpoint_objects`, and `provider_rejecting_deletion_retains_refs_without_rewriting_history`. Every deletion fixture first establishes aged owned checkpoints, daily coverage and replacement delivery; no unguarded probe deletion.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; verify each test fails before behavior exists.
- [ ] Implement exact expected-tip deletion of the aged epoch branch, checkpoint refs, candidate refs and clean service-owned candidate worktree; prove durable coverage; preserve unexpected commits and marker ancestry; verify `git rev-list --all` cannot reach retired epoch commits; retry exact partial deletions only.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require no broad ref deletion and all retention boundary assertions pass.

### daily-history/6

**Unit:** Tick integration and acceptance

**Files:** Complete `crates/meshed-core/src/history/mod.rs`; extend `crates/meshed-core/tests/history.rs`; create `crates/meshed-protocol/src/history.rs`, `crates/meshed-daemon/src/history.rs`, `crates/meshed-daemon/tests/history.rs`; extend protocol module/result variants, shared client tests and daemon registry/dispatch/status/scheduled invocation.

**Interfaces:** `HistoryEngine::new(&HistoryRepoContext, &R).tick(now, &OperationContext).await -> Result<HistoryReport, HistoryError>` from the [feature design](../specs/2026-10-28-daily-history-design.md#public-interfaces); `R: GitRunner` is core-owned. Deliver `CommandV1::History`, `HistoryPageV1`, read-only `HistoryRecoveryPreviewV1`, and admin `CommitModeTransition`/`HistoryModeTransitionV1` from its [daemon surface](../specs/2026-10-28-daily-history-design.md#daemon-history-surface). The daemon owns queue/exclusion throughout context construction, tick and status mapping.

**Requirements:** daily-history:R1, daily-history:R3  
**Dependencies:** daily-history/1, daily-history/2, daily-history/3, daily-history/4, daily-history/5

- [ ] Add `tick_resumes_each_crash_state_from_markers`, `tick_never_reports_full_success_from_cached_or_partial_state`, and full acceptance graph fixtures covering both targets, signed/hooked commits, conflict, empty day, and two-day offline catch-up with remote-only content.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; verify missing phase coordination fails.
- [ ] Add `scheduled_and_sync_now_share_history_engine`, `history_mutation_waits_for_repository_queue`, `history_list_is_bounded_and_cursor_rejects_changed_refs`, `history_recovery_preview_is_read_only_and_revision_bound`, `history_mode_requires_completed_branch_transition`, `mode_transition_requires_paused_and_matching_git_evidence`, and `partial_history_survives_daemon_restart` in daemon `tests/history.rs`; add shared client roundtrips for the typed History commands. Assert explicit `sync_mode` dispatch, preserved legacy default, private endpoint, no second scheduler, no direct client Git writes, no recovery-apply authority, distinct expected/observed daily/checkpoint SHAs and stale previews refusing before effects. Exercise mode-transition replay with one registry revision increment and no scheduling activation.
- [ ] Run `cargo test -p meshed-daemon --test history` and `cargo test -p meshed-client`; verify new integration cases fail before wiring.
- [ ] Implement ordered phase orchestration, operation-ID status collection, terminal error mapping, typed read-only history queries, checked mode-transition dispatch through the daemon-owned registry, and queue-held invocation/status mapping through the existing scheduler and `SyncNow`. Keep legacy-mode routing unchanged and avoid an alternate scheduler or registry writer.
- [ ] Run `cargo fmt --all -- --check`; require exit 0.
- [ ] Run `cargo clippy -p meshed-core -p meshed-protocol -p meshed-client -p meshed-daemon --all-targets -- -D warnings`; require exit 0 and no warnings.
- [ ] Run `cargo test -p meshed-core --test history -- --nocapture`; require all history tests pass.
- [ ] Run `cargo test -p meshed-daemon --test history` and `cargo test -p meshed-client -p meshed-protocol`; require query/dispatch/reconnect tests to pass against the isolated daemon.
- [ ] Evidence: capture command output, resulting commit graphs, tree IDs, target heads, marker contents, and preserved refs for each crash-state fixture. No live repository checks are allowed.

## Feature gate

Per the root feature sequence, `daily-history` starts only after `daemon-registry` is DONE. This feature connects history ticks to the existing scheduler and command path; it does not create a scheduler or take registry ownership.

## Spec vs implementation

This is a greenfield Rust feature. The repository currently has no Rust workspace; workspace creation belongs to `rust-parity`, before this feature starts. Tests use the core-owned `GitRunner`, `OperationContext`, and `HistoryRepoContext`; the daemon owns queue acquisition and invocation.

## Requirements Trace

| Requirement | Units | Evidence |
|---|---|---|
| daily-history:R1 | daily-history/2, daily-history/6 | checkpoint fetch/push barrier, hook, partial-target, queue-held daemon tick and query tests |
| daily-history:R2 | daily-history/3 | captured-delta graph/tree, one/day, empty-day, concurrent edit and conflict tests |
| daily-history:R3 | daily-history/1, daily-history/3, daily-history/4, daily-history/6 | marker schema, retry phases, crash-state fixtures, duplicate prevention |
| daily-history:R4 | daily-history/4 | tree equality, ancestry exclusion, safe switch and interruption tests |
| daily-history:R5 | daily-history/5 | age, coverage, manual commit, exact ownership/tip and deletion-order tests |

## Verification

Run the per-unit commands above, then `cargo fmt --all -- --check`, `cargo clippy -p meshed-core -p meshed-protocol -p meshed-client -p meshed-daemon --all-targets -- -D warnings`, `cargo test -p meshed-core --test history -- --nocapture`, and `cargo test -p meshed-daemon --test history`. Passing evidence includes exit 0, full named-test counts, remote branch SHAs, source/candidate tree equality, daemon/client roundtrips and unchanged state on all blocked cases.
