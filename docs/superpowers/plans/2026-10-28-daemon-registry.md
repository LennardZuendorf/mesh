---
type: feature-plan
feature: daemon-registry
sibling: ../specs/2026-10-28-daemon-registry-design.md
parent: ../../spec/plan.md
updated: 2026-11-01
units:
  - {id: "daemon-registry/1", title: "Protocol, framing and shared client", status: planned, requires: []}
  - {id: "daemon-registry/2", title: "Registry and ordered target engine", status: planned, requires: ["daemon-registry/1"]}
  - {id: "daemon-registry/3", title: "Authenticated Unix IPC", status: planned, requires: ["daemon-registry/1"]}
  - {id: "daemon-registry/4", title: "Queue, status, events and operation replay", status: planned, requires: ["daemon-registry/2", "daemon-registry/3"]}
  - {id: "daemon-registry/5", title: "Enrollment preview and recovery acceptance", status: planned, requires: ["daemon-registry/4"]}
---
# Local Daemon and Registry Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver the daemon, shared client, registry, ordered target engine and verified operation API.  
**Architecture:** Authenticated framed IPC feeds one actor and per-repo queues over core target engine.  
**Tech Stack:** Rust, serde/serde_json, Tokio, base64, Unix sockets, `meshed-core`.  
**Spec:** [feature design](../specs/2026-10-28-daemon-registry-design.md).

## Global Constraints

- Use explicit canonical roots/URLs; share process-safe exclusion and fetch all targets before commits/integration.
- Use authenticated four-byte big-endian JSON frames capped at 2 MiB; no TCP/HTTP. Derive grants after UID and credential checks; ignore caller claims.
- Registry: `~/.config/meshed/registry.json`; private state: `~/.local/state/meshed`; logs: `~/Library/Logs/meshed`. Test only with temporary HOME and disposable repos; never activate scheduling.

## Review Focus

1. One failed target blocks local integration and remains visible — `any_fetch_failure_blocks_integration` in `crates/meshed-core/tests/targets.rs`.
2. Legacy origin/mirror mapping preserves order regardless of input order — `v1_targets_keep_origin_then_mirror` in `crates/meshed-core/tests/targets.rs`.
3. A stale revision cannot apply a preview — `apply_targets_rejects_stale_revision` in `crates/meshed-daemon/tests/registry.rs`.
4. Wrong credentials and caller-claimed grants cannot authorize work — `ipc_rejects_wrong_credential_and_ignores_claimed_grants` in `crates/meshed-daemon/tests/ipc.rs`.
5. A subscription cursor outside retained events demands a fresh snapshot — `subscription_reports_resync_required_for_expired_cursor` in `crates/meshed-daemon/tests/events.rs`.

## Units

### daemon-registry/1 — Protocol, framing and shared client

**Requirements:** R2, R6. **Dependencies:** —.

**Files:** workspace `Cargo.toml`; `crates/meshed-protocol/Cargo.toml`, `src/lib.rs`, `tests/envelopes.rs`; `crates/meshed-client/Cargo.toml`, `src/lib.rs`, `tests/transport.rs`. **Interfaces:** V1 frames/status/events, typed IDs, async `DaemonClient::connect`/`request`/`subscribe` from the [feature design](../specs/2026-10-28-daemon-registry-design.md#protocol-and-framing).

- [ ] Add envelope cases for byte-exact length framing, 2 MiB bounds, typed unknown-version/command errors, serialization of replay/conflict result DTOs, `aggregate_state_v1_roundtrips`, and `status_snapshot_sequence_roundtrips`; actual operation deduplication is implemented in daemon-registry/4.
- [ ] Run `cargo test -p meshed-protocol --test envelopes`; expect new contract cases to fail before DTO/framing implementation.
- [ ] Add client transport cases for request correlation, subscription cursor forwarding and aggregate serialization.
- [ ] Run `cargo test -p meshed-client --test transport`; expect new cases to fail before client implementation.
- [ ] Implement shared DTOs, frame codec and `DaemonClient`; keep `ActorContext` internal and non-serializable.
- [ ] Run `cargo test -p meshed-protocol --test envelopes`; expect framing and typed error cases to pass.
- [ ] Run `cargo test -p meshed-client --test transport`; expect request/subscribe cases to pass.

### daemon-registry/2 — Registry and ordered target engine

**Requirements:** R3, R4. **Dependencies:** daemon-registry/1.

**Files:** `crates/meshed-daemon/Cargo.toml`, `src/registry.rs`, `tests/registry.rs`; `crates/meshed-core/src/targets.rs`; `crates/meshed-core/tests/targets.rs`; `config/examples/{registry-v2,migration-v1}.json`. **Interfaces:** `reconcile_targets(TargetSyncConfig) -> Result<TargetSyncReport, TargetSyncError>`; revisioned `preview_targets` and `apply_targets`.

- [ ] Add registry tests for strict keys, ordered targets, stale revision, exact preview, validation failure and remote data retention; require `sync_mode` default/explicit `legacy` and refusal of unsupported modes before activation.
- [ ] Run `cargo test -p meshed-daemon --test registry`; expect new registry cases to fail before implementation.
- [ ] Add core tests for one target, N-target order, v1 origin/mirror mapping, all-fetch barrier, failed target, and per-target push result.
- [ ] Run `cargo test -p meshed-core --test targets`; expect new target cases to fail before implementation.
- [ ] Implement registry preview/apply and generalized ordered target engine while preserving `sync_repository` v1 origin-then-mirror compatibility.
- [ ] Run `cargo test -p meshed-daemon --test registry`; expect registry revision and preservation cases to pass.
- [ ] Run `cargo test -p meshed-core --test targets`; expect one-target and arbitrary-target order/barrier assertions to pass.

### daemon-registry/3 — Authenticated Unix IPC

**Requirements:** R1, R2, R7. **Dependencies:** daemon-registry/1.

**Files:** `crates/meshed-daemon/src/{ipc,actor}.rs`; `crates/meshed-daemon/src/main.rs`; `crates/meshed-daemon/tests/ipc.rs`. **Interfaces:** Listener validates peer UID and credential, derives internal `ActorContext`, and dispatches requests with correlated responses.

- [ ] Add tests for owner-only socket/directory modes, peer UID, native admin credential hash comparison, missing/wrong credentials, caller-grant rejection, oversized frames and no network listener.
- [ ] Run `cargo test -p meshed-daemon --test ipc`; expect authorization and framing cases to fail before implementation.
- [ ] Implement owner-only Unix socket and native credential files with exclusive creation; persist only the credential hash in auth state.
- [ ] Run `cargo test -p meshed-daemon --test ipc`; expect authorized requests to round-trip and unauthorized peers to cause no operation.

### daemon-registry/4 — Queue, status, events and operation replay

**Requirements:** R1, R6. **Dependencies:** daemon-registry/2, daemon-registry/3.

**Files:** `crates/meshed-daemon/src/{queue,status,actor}.rs`; `crates/meshed-daemon/tests/{queue,events,operations}.rs`. **Interfaces:** FIFO queue permit per canonical common directory; `StatusSnapshotV1.aggregate`, `StatusEventV1`, `GetOperation` and persisted idempotency records.

- [ ] Add `status_aggregate_obeys_precedence` and `stale_verification_evidence_is_unavailable_before_cached_sync` in `tests/queue.rs`, plus expected/observed SHA, operation query and client/key/payload idempotency cases. Add `snapshot_subscription_replays_intervening_event`, `snapshot_watermark_matches_actor_state`, `future_cursor_is_rejected` and expired-cursor tests in `tests/events.rs`; assert replay-to-live registration cannot lose a status transition.
- [ ] Run `cargo test -p meshed-daemon --test queue`; expect serialization and exclusion cases to fail.
- [ ] Run `cargo test -p meshed-daemon --test events`; expect sequence replay and resync cases to fail.
- [ ] Run `cargo test -p meshed-daemon --test operations`; expect idempotency and operation-query cases to fail.
- [ ] Implement actor queue, atomic snapshot watermark, serialized replay/live subscription handoff, persistent status/event cursor and operation marker recovery from Git state. Treat `request_id` only as correlation; persistent mutation replay uses authenticated client, idempotency key and payload.
- [ ] Run `cargo test -p meshed-daemon --test queue`; expect one writer and verified status assertions to pass.
- [ ] Run `cargo test -p meshed-daemon --test events`; expect replay and resync behavior to pass.
- [ ] Run `cargo test -p meshed-daemon --test operations`; expect replayed result and conflict behavior to pass.

### daemon-registry/5 — Enrollment preview and recovery acceptance

**Requirements:** R5, R7. **Dependencies:** daemon-registry/4.

**Files:** `crates/meshed-daemon/src/migration.rs`; `crates/meshed-daemon/tests/migration.rs`; `crates/meshed-daemon/tests/recovery.rs`. **Interfaces:** `PreviewEnrollment`/`ApplyEnrollment` and `GetOperation`; apply creates paused enrollment without scheduler activation.

- [ ] Add tests for importing v1 `repos`, `groups`, identity/SSH, branch and exact URLs; canonical path/effects/rollback preview; paused apply; and restart status rebuilt from Git refs/markers/remote heads. Add `preview_never_creates_or_deletes_probe_refs` and `capability_evidence_matches_exact_target_configuration` in `tests/migration.rs`; unverified writes remain explicit and apply stays paused. Ordinary namespace delivery and expired-ref deletion tests belong to daily-history after its full safety preconditions exist.
- [ ] Run `cargo test -p meshed-daemon --test migration`; expect preview/import cases to fail before implementation.
- [ ] Run `cargo test -p meshed-daemon --test recovery`; expect paused apply and restart recovery cases to fail before implementation.
- [ ] Implement read-only migration preview and explicit paused enrollment apply. Distinguish syntactically valid/readable destinations from verified write capability; never use preview as authority for remote probes or optional cleanup.
- [ ] Run `cargo test -p meshed-daemon --test migration`; expect import and preview assertions to pass.
- [ ] Run `cargo test -p meshed-daemon --test recovery`; expect state reconstruction to pass without activating the scheduler.
- [ ] Run `cargo fmt --all -- --check`; expect exit 0.
- [ ] Run `cargo clippy -p meshed-core -p meshed-protocol -p meshed-client -p meshed-daemon --all-targets -- -D warnings`; expect exit 0.

## Feature gate

The whole `daemon-registry` feature starts only after `rust-parity` is DONE, per the root feature sequence. The daily-history feature owns later additive `History` commands; MCP owns additive `Files` and scoped-client administration commands.

## Spec vs implementation

There is no Rust protocol, client, daemon, registry or generalized v2 target engine in the current source.

## Requirements Trace

| Requirement | Units | Evidence |
|---|---|---|
| R1 | daemon-registry/3, daemon-registry/4 | Actor ownership and queue/exclusion assertions |
| R2 | daemon-registry/1, daemon-registry/3 | Framing, auth, typed errors and unauthorized-request tests |
| R3 | daemon-registry/2 | Ordered preview/apply and revision checks |
| R4 | daemon-registry/2 | One-target/N-target order, all-fetch barrier, v1 mapping |
| R5 | daemon-registry/5 | Read-only preview, effects/rollback and paused enrollment |
| R6 | daemon-registry/1, daemon-registry/4 | Aggregate precedence, stale-evidence unavailable, per-target status, sequenced events and replay recovery |
| R7 | daemon-registry/3, daemon-registry/5 | Owner-only credential/path tests with temporary HOME |
