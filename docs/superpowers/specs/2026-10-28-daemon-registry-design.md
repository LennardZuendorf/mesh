---
type: feature-design
feature: daemon-registry
parent: ../../spec/product.md
updated: 2026-11-01
---

# Local daemon and registry — Design

**Plan:** [daemon-registry implementation plan](../plans/2026-10-28-daemon-registry.md).

## Product intent

**Parent:** [../../spec/product.md](../../spec/product.md)  
**Architecture:** [#technical-design](#technical-design)  
**Plan:** [../plans/2026-10-28-daemon-registry.md](../plans/2026-10-28-daemon-registry.md)

Provide one local authority for enrollment, ordered sync destinations, pause/resume, sync requests and verified status. The daemon owns scheduling and per-repository serialization; the old runner remains active until the separately approved cutover.

## Scope

| | |
|---|---|
| **Owns** | `crates/meshed-protocol`, `crates/meshed-client`, `crates/meshed-daemon`, generalized target reconcile extension in `crates/meshed-core/src/targets.rs`, target tests, config examples, IPC/auth/registry tests, native admin credential boundary and runtime paths |
| **Does not own** | Checkpoint/daily-history policy, MCP stdio adapter and scoped client administration, Tauri UI, install/cutover, or live user configuration |

## Requirements

### Requirement: R1 — Exactly one scheduler MUST be active; after approved cutover the daemon owns it.

#### Scenario: Competing writers

- **GIVEN** daemon and legacy runner can access one canonical Git common directory.
- **WHEN** legacy is active before cutover or daemon is active after cutover.
- **THEN** only that active service schedules work; both share process-safe exclusion before state reads, and one FIFO queue serializes daemon operations. A stale/foreign lock remains intact and is reported.

### Requirement: R2 — The local API MUST authenticate callers and enforce bounded versioned framing.

#### Scenario: Authenticate and frame a request

- **GIVEN** a local client.
- **WHEN** it connects over the owner-only Unix socket.
- **THEN** the daemon verifies peer UID and protected credential before deriving authority; it accepts four-byte big-endian length-prefixed JSON frames up to 2 MiB, returns typed version/command errors, exposes no network listener and ignores caller-supplied grants.

### Requirement: R3 — Registry updates MUST use ordered target validation and revision-checked preview/apply.

#### Scenario: Preview and apply destinations

- **GIVEN** one or more enabled destinations.
- **WHEN** the operator previews and applies an update.
- **THEN** preview shows ordered URLs, branches, namespaces and validation; apply checks that preview/revision and validates identity, ancestry, transport and namespace for every target. Failure blocks activation; removal retains remote data.

### Requirement: R4 — The daemon MUST reconcile one or more targets in configured order with an all-fetch barrier.

#### Scenario: Synchronize ordered targets

- **GIVEN** a v2 target set with one or more enabled destinations.
- **WHEN** the engine reconciles it.
- **THEN** it fetches every destination before local sync commits/integration, validates captured tips, integrates in configured order and fast-forward pushes only. V1 imports retain origin-then-mirror order.

### Requirement: R5 — Enrollment and migration MUST be previewed and remain paused until explicit apply.

#### Scenario: Preview legacy enrollment

- **GIVEN** v1 `repos`, `groups`, identity/SSH settings, branch and exact URLs.
- **WHEN** migration is previewed.
- **THEN** it shows canonical roots, branch transitions, permissions and rollback without changing input or starting scheduling. Apply enrolls paused; legacy remains authoritative until approved cutover.

### Requirement: R6 — Status and operations MUST expose verified, revisioned state and replayable events.

#### Scenario: Observe synchronization and restart

- **GIVEN** a pause, operation, partial push, restart or blocked repository.
- **WHEN** a client requests status or subscribes after a sequence.
- **THEN** it receives a daemon-computed aggregate, expected/observed checkpoint and daily SHAs, per-target verification and monotonic events. Missing event ranges require snapshot resync; stale or absent evidence is unavailable, never synchronized.

### Requirement: R7 — Runtime paths and administrative credentials MUST remain private and test-isolated.

#### Scenario: Store daemon state

- **GIVEN** the daemon persists registry, runtime state or native authentication.
- **WHEN** files are created.
- **THEN** registry uses `~/.config/meshed/registry.json`, private state uses `~/.local/state/meshed`, logs use `~/Library/Logs/meshed`, and only the hash of the owner-only native credential file is in auth state. Tests use temporary HOME, never live paths.

## Technical design

**Parent:** [../../spec/tech.md](../../spec/tech.md)  
**Requirements:** [#product-intent](#product-intent)  
**Plan:** [../plans/2026-10-28-daemon-registry.md](../plans/2026-10-28-daemon-registry.md)  
**Related:** [2026-10-28-rust-parity-design.md#technical-design](2026-10-28-rust-parity-design.md#technical-design)

### Owned layout

| Path | Contract |
|---|---|
| `crates/meshed-protocol/Cargo.toml`, `src/lib.rs` | Wire DTOs, IDs, commands, results, errors, status/event types |
| `crates/meshed-client/Cargo.toml`, `src/lib.rs` | Shared async `DaemonClient` API and Unix transport used by CLI, MCP adapter and Tauri UI |
| `crates/meshed-daemon/Cargo.toml`, `src/main.rs` | Per-user daemon, socket lifecycle, auth and dispatch |
| `crates/meshed-daemon/src/{registry,ipc,actor,queue,status,migration}.rs` | Registry transactions, framing/auth, derived actor context, queue, status/events, migration preview |
| `crates/meshed-core/src/targets.rs` | V2 ordered multi-target reconcile API extending the v1 engine |
| `crates/meshed-core/tests/targets.rs` | Disposable one-target, many-target, barrier, failure and order tests |
| `crates/meshed-{protocol,client,daemon}/tests/*.rs` | Protocol, client, registry, auth, queue, recovery and migration tests |
| `config/examples/{registry-v2,migration-v1}.json` | Credential-free schema examples |

### Protocol and framing

Use an owner-only Unix domain socket in `~/.local/state/meshed/`; validate peer UID and a protected credential on every connection. Frame each UTF-8 JSON payload with a four-byte unsigned big-endian payload length. The prefix is excluded from length; accept lengths 1..=2,097,152 and reject zero/oversized frames before allocation. No TCP/HTTP listener.

- `RequestV1 { version: u16, request_id: RequestId, idempotency_key: Option<IdempotencyKey>, command: CommandV1 }` maps to `ResponseV1 { version: u16, request_id: RequestId, result: Result<CommandResultV1, ApiErrorV1> }`. `ClientFrameV1` is `Authenticate { version: u16, credential: SecretBytes }`, request, or `Subscribe { after_sequence: Option<u64> }`; `ServerFrameV1` is `Authenticated { client_id }`, response, event, or `ResyncRequired { oldest_sequence, latest_sequence }`.
- `StatusSnapshotV1 { sequence: u64, registry_revision, aggregate, paused, current_operation, repositories }` contains `AggregateStateV1`, computed only by daemon, serialized as lowercase `unavailable|blocked|running|paused|partial|pending|synchronized`. Precedence is exactly `Unavailable > Blocked > Running > Paused > Partial > Pending > Synchronized`; missing/stale verification is `Unavailable` before cached success. `StatusEventV1 { sequence: u64, registry_revision: Revision, repository_id: RepoId, operation_id: Option<OperationId>, status: StatusSnapshotV1 }` uses persistent monotonic sequence values; its nested snapshot has the same sequence. `RemoteStatus` separates expected/observed checkpoint and daily SHAs with verification times, state and error. Full success requires equality for every enabled target.
- Capture a snapshot and its sequence watermark in one actor turn; sequence zero denotes no events yet. Clients subscribe after that exact watermark. Under the same actor serialization, replay retained events strictly after it and register the live stream before releasing the handoff. An intervening event cannot disappear. An expired cursor returns `ResyncRequired`; a cursor ahead of the persisted sequence returns `InvalidCursor`. Clients clear prior success on disconnect/gap and reacquire a snapshot before replay.
- ID newtypes are `RootId`, `RepoId`, `Revision`, `ClientId`, `RequestId`, `IdempotencyKey`, `OperationId` and `TargetId`. `RelativePath` is `Utf8 { path } | UnixBytes { base64 }`; decode losslessly and reject NUL, absolute paths and dot components.
- `CommandV1` includes `Status`, `ListRepositories`, `Pause { repo_id }`, `Resume { repo_id }`, `SyncNow { repo_id }`, `PreviewTargets { repo_id, expected_revision, targets }`, `ApplyTargets { repo_id, preview_id, expected_revision }`, `PreviewEnrollment { config }`, `ApplyEnrollment { preview_id, expected_revision }`, and `GetOperation { operation_id }`. Results include `StatusSnapshotV1`, `StatusEventV1`, repository/control/target/enrollment results, `OperationSnapshot` or typed `ApiErrorV1`.
- Mutations require `idempotency_key`; persist an operation marker before side effects and its terminal result before reply. Same client/key/payload resumes or replays that operation; same key with another payload returns `IdempotencyConflict`. `request_id` only correlates frames; `GetOperation` returns current/terminal state.
- Unknown versions and command/result variants return typed `UnsupportedVersion`/`UnsupportedCommand` errors, never a default.
- `ActorContext { client_id: ClientId, grants: ClientGrants }` is an internal derived value, not a DTO. `dispatch(ctx: ActorContext, request: RequestV1) -> ResponseV1` receives context only after peer and credential authentication. Never deserialize grants or actor context from wire data.
- `async fn DaemonClient::connect(socket: &Path, credential: SecretBytes) -> Result<Self, ClientError>` authenticates; it exposes `async fn request(&self, request: RequestV1) -> Result<ResponseV1, ClientError>` and `async fn subscribe(&self, after_sequence: Option<u64>) -> Result<StatusStream, ClientError>`. CLI, MCP and Tauri share it. This feature owns Enrollment/`GetOperation`; daily-history adds History; MCP adds Files/scoped-client administration.

### Authentication and storage

- Daemon creates `~/.local/state/meshed/admin.credential` exclusively with mode `0600`; native CLI/UI read it from that protected file. Store only its hash in `auth.json` and compare without timing leaks. MCP later owns registered client credentials and root/operation grants; each connection uses one protected key file, never argv/logs. Ignore caller-provided grants.
- Registry v2 is strict-key JSON with `version: 2`, `revision: Revision`, repository entries keyed by `RepoId`, canonical source path, daily branch, `sync_mode` and ordered `targets`. `sync_mode` defaults to `legacy`; this feature accepts only that value. Daily-history later adds `daily_history`; unsupported modes fail closed. Each target contains id, exact URL, enabled flag, daily branch and checkpoint namespace. Secrets are excluded.
- Registry writes use exclusive temp files, fsync and atomic replacement guarded by expected revision. Preview captures canonical data/results; apply revalidates transport, identity, ancestry and namespace. Stale revisions fail; pause/removal retains remote data.
- Migration preview imports v1 `repos`, `groups`, identity/SSH, branch and exact URLs without changing input; it shows roots, branch effects, permissions and rollback. Apply remains paused; cutover is out of scope.
- Preview validates namespace syntax, exact configuration and read-only remote advertisements; it never creates or deletes probe refs in an enrolled destination. Report write/deletion capability as unverified until an explicitly authorized transport operation supplies evidence bound to that exact target configuration. Test ordinary checkpoint/metadata branch delivery and guarded deletion with disposable configured repositories. A provider rejecting ordinary branch publication blocks that delivery; rejected or unverified optional cleanup preserves checkpoints and reports retained refs. Cleanup capability alone cannot turn a successful synchronization into a failed data publication.

### Ordered target engine and daemon actor

- V1 `sync_repository` remains origin then mirror. `TargetSyncConfig { root: CanonicalRoot, branch: String, targets: Vec<TargetSpec> }`, where `TargetSpec { id: TargetId, url: String, daily_branch: String, checkpoint_namespace: String }` lists enabled targets, feeds `reconcile_targets(TargetSyncConfig) -> Result<TargetSyncReport, TargetSyncError>`. The report contains ordered `TargetOutcome { id, fetched_sha, integrated_sha, pushed_sha, state, error }` entries. It handles one or more targets in order; v1 imports by origin/mirror names, independent of JSON order.
- Target reconcile acquires exclusion before planning reads, attempts every fetch and prohibits local commits/integration if any fetch fails. It validates captured tips, integrates in order and only fast-forward pushes; reports each target independently, with failures partial and retryable.
- One actor owns scheduling/auth. A FIFO queue keyed by canonical Git common directory serializes sync and later MCP writes; its process lock interoperates with legacy exclusion. Persist sequenced event replay; return `ResyncRequired` for expired cursors. Restart verifies from refs, remote heads and operation markers, never cache alone.

### Dependencies and boundaries

Use serde/serde_json, Tokio, base64 and Unix IPC support after official docs review. Rust parity supplies process/Git primitives. Tests use disposable repositories and temporary HOME; never load or modify live paths or activate scheduling.

