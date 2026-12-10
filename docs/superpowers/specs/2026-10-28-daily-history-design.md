---
type: feature-design
feature: daily-history
parent: ../../spec/product.md
updated: 2026-11-01
---

# Daily history — Design

**Plan:** [daily-history implementation plan](../plans/2026-10-28-daily-history.md).

## Product intent

**Parent:** [../../spec/product.md](../../spec/product.md)  
**Architecture:** [#technical-design](#technical-design)

## Outcome

Keep a recoverable 15-minute checkpoint history on the enrolled source branch, publish each changed Stockholm calendar day as at most one content commit on the configured daily branch, and retire fine-grained history only after verified coverage.

## Requirements

### Requirement: R1 — Checkpoint capture and delivery

Meshed MUST capture eligible source changes on a 15-minute cadence while awake and safe. Each checkpoint uses a normal signed Git commit and hooks. Full checkpoint success requires every enabled destination to confirm the exact checkpoint SHA. A destination failure leaves the checkpoint and operation retryable and status partial.

#### Scenario: eligible source changes and all enabled destinations fetched and validated
- **GIVEN** eligible source changes and all enabled destinations fetched and validated
- **WHEN** `HistoryEngine::tick` runs at a due checkpoint
- **THEN** one checkpoint commit is created and pushed to every destination before the report marks checkpoint synchronization complete.

#### Scenario: two enabled destinations and one push rejection
- **GIVEN** two enabled destinations and one push rejection
- **WHEN** the tick ends
- **THEN** the local checkpoint and successful destination remain recorded, the failed destination is reported, and the range remains retained for retry.

#### Scenario: a hook or signing failure
- **GIVEN** a hook or signing failure
- **WHEN** checkpoint creation fails
- **THEN** HEAD, index, and source content remain intact and the operation reports the exact failed phase.


### Requirement: R2 — One daily content commit

Each checkpoint is assigned to the `Europe/Stockholm` calendar date at its capture time. Publication seals one immutable range ending at the latest completed checkpoint assigned to that local date; nothing written after sealing can change that range. Later changes belong to the next unsealed range. The delta baseline is the previous covered checkpoint boundary commit and tree, while the reconciled daily parent is recorded separately. Apply that three-way delta onto the daily parent so independent remote content absent from the source checkpoint tree is retained. Publication MUST create no more than one Meshed content commit per changed repository and local calendar day and MUST preserve independent remote authors and merge commits. Empty ranges create no content commit. If the host misses midnight, Meshed uses only checkpoint capture dates actually recorded; it MUST NOT invent a prior-day range or timestamp.

#### Scenario: one or more checkpoints for a changed local day
- **GIVEN** one or more checkpoints for a changed local day
- **WHEN** daily publication succeeds
- **THEN** the daily branch has exactly one Meshed content commit for that day and its tree includes the captured delta plus reconciled independent daily-branch work.

#### Scenario: no eligible change in the captured range
- **GIVEN** no eligible change in the captured range
- **WHEN** the day seals
- **THEN** no daily content commit is created and the range is recorded as empty.

#### Scenario: a source edit after capture
- **GIVEN** a source edit after capture
- **WHEN** publication completes
- **THEN** that edit is absent from the published range and remains eligible for a later checkpoint.

#### Scenario: a host that was offline across midnight
- **GIVEN** a host that was offline across midnight
- **WHEN** it resumes
- **THEN** it seals only the local dates represented by completed checkpoint capture records and does not synthesize a missing previous-day checkpoint.

#### Scenario: two-day offline catch-up preserves remote-only content
- **GIVEN** checkpoint ranges for two actual local dates and an independent remote commit absent from both source checkpoint trees
- **WHEN** Meshed catches up both dates in order
- **THEN** it applies each date's delta exactly once over the current daily tree and retains the independent remote content without reapplying the first range or deleting that content.

#### Scenario: independent remote commit survives reconciliation
- **GIVEN** a nonconflicting independent remote commit or merge commit on the daily branch
- **WHEN** fetched and validated
- **THEN** reconciliation preserves that history before applying the captured delta.

#### Scenario: overlapping edits that cannot be merged
- **GIVEN** overlapping edits that cannot be merged
- **WHEN** publication runs
- **THEN** the conflict state and both sides remain available, pushes stop, and the operation is blocked for review.


### Requirement: R3 — Crash recovery and idempotency

Recovery MUST derive completed work from Git history, service-owned refs, and immutable operation markers. Every publication ID is the stable tuple `(device_id, repository_id, local_day, baseline_sha, checkpoint_tip_sha)`. Retrying any interrupted phase MUST reuse its existing publication commit or descendant and MUST NOT create a second content commit for that sealed range. A marker disagreement or same-day commit with a different range blocks publication.

#### Scenario: a crash after local daily commit creation
- **GIVEN** a crash after local daily commit creation
- **WHEN** the next tick resumes
- **THEN** it finds the commit by publication trailer/marker and pushes that same commit without another content commit.

#### Scenario: the daily branch reached one destination but the second push failed
- **GIVEN** the daily branch reached one destination but the second push failed
- **WHEN** retry fetches all destinations
- **THEN** the original publication commit is reused and the remaining destination receives it if fast-forward is safe.

#### Scenario: the operation marker and daily commit trailers disagree
- **GIVEN** the operation marker and daily commit trailers disagree, or an existing same-day Meshed commit names a different range
- **WHEN** recovery inspects state
- **THEN** it blocks and preserves all refs and commits.


### Requirement: R4 — Safe epoch rollover

Rollover MUST happen only after the day's publication is verified at every required destination, the exact daily commit is incorporated into a resolved source checkpoint, and source/index are clean. The source integration merge uses the `Meshed-Daily-Integration` trailer, a matching service-owned operation marker, and a signature verified against the configured Meshed signing identity. These authenticated service commits are not unexpected manual commits. Any other unexplained checkpoint commit blocks compaction and expiry. The new service-owned checkpoint epoch MUST contain the complete captured source tree while excluding old checkpoint ancestry. The source is switched only after candidate-tree equality and fresh source/index/HEAD checks. Before retiring old refs, freshly verify the new epoch source branch and initial checkpoint boundary at every destination. A mismatch or partial delivery preserves old refs and the prepared candidate.

#### Scenario: a verified daily commit merged into a clean resolved source checkpoint
- **GIVEN** a verified daily commit merged into a clean resolved source checkpoint by a signed, marker-backed Meshed integration commit
- **WHEN** rollover succeeds
- **THEN** the new owned branch has a tree exactly equal to the captured source tree, is based on the verified daily commit without old checkpoint ancestry, and becomes the source branch only after the final safety recheck.

#### Scenario: a staged change
- **GIVEN** a staged change, source edit, merge conflict, unexpected manual checkpoint commit, or mismatch during candidate creation
- **WHEN** rollover is attempted
- **THEN** it defers without reset, rebase, stash, force-switch, or deletion and keeps the previous active branch.

#### Scenario: a crash before or after the switch
- **GIVEN** a crash before or after the switch
- **WHEN** recovery resumes
- **THEN** source branch identity, prepared candidate ref, expected old/new tips, and tree IDs determine one safe next action; ambiguity blocks.


### Requirement: R5 — Retention and ownership

Policy authorization: on 2026-10-28 the user explicitly approved “Allow guarded deletion of expired Meshed checkpoint refs.” This satisfies the separate deletion-policy gate for disposable tests and a later approved release. Implementation-plan and ship approvals remain separate; runtime deletion stays disabled by default.

The service MUST retain at least 24 elapsed hours of checkpoints. The aged epoch branch, its checkpoint refs, and any candidate/worktree refs may be removed only by exact expected-tip checks after the youngest checkpoint is at least 24 elapsed UTC hours old, all required destinations confirm durable daily coverage, no operation references the range, and no unexpected manual commit exists. After deletion, `git rev-list --all` MUST show no retired checkpoint commit reachable from the active epoch or metadata refs. An unexpected manual commit blocks compaction and expiry for its affected range. Ref removal is not physical object garbage collection. The deletion-only expected-tip lease is authorized by the dated policy record above; that authorization is distinct from implementation-plan and ship approval; it MUST verify exact ownership and expected tip and MUST NOT prune broadly.

#### Scenario: the youngest checkpoint is less than 24 elapsed hours old
- **GIVEN** the youngest checkpoint is less than 24 elapsed hours old
- **WHEN** retention runs
- **THEN** its ref remains.

#### Scenario: an aged range with missing remote coverage or pending operations
- **GIVEN** an aged range with missing remote coverage or pending operations
- **WHEN** retention runs
- **THEN** its ref remains and the blocking evidence is reported.

#### Scenario: an unexpected manual commit in a range
- **GIVEN** an unexpected manual commit in a range
- **WHEN** compaction or expiry runs
- **THEN** the range and commit remain intact for operator review.

#### Scenario: authenticated Meshed integration is service-owned
- **GIVEN** a correctly signed and marker-backed Meshed daily-integration commit
- **WHEN** compaction checks ownership
- **THEN** it recognizes that service commit and does not block rollover.

#### Scenario: fully covered aged service-owned refs and no pending operation
- **GIVEN** fully covered aged service-owned refs and no pending operation
- **WHEN** approved retention runs
- **THEN** only exact refs with matching recorded ownership and expected tips are deleted; remote-independent refs are untouched.

#### Scenario: retired checkpoint history is no longer reachable
- **GIVEN** an epoch is retired after verified coverage and its exact source/checkpoint/candidate refs are deleted
- **WHEN** Meshed checks `git rev-list --all`
- **THEN** no old checkpoint commit remains reachable from the active epoch or metadata marker parents.


## Scope

| | |
|---|---|
| Owns | Checkpoint capture, daily delta publication, Git operation markers, crash recovery, epoch rollover and retention; typed history queries and daemon tick/status integration with corresponding tests. |
| Does not own | Daemon scheduling/registry, migration and installer behavior, Tauri UI, MCP file access, destination configuration UX, or physical object pruning. |

## Acceptance

Disposable repositories prove graph shape, complete tree contents, markers, signed/hooked commits, all-target delivery, retries, rollover, and exact ref-retention decisions. The full history integration test suite passes using injected time and bare remotes. No live repository or scheduler is exercised by feature tests.

## Technical design

**Parent:** [../../spec/tech.md](../../spec/tech.md)  
**Requirements:** [#product-intent](#product-intent)

### Ownership and boundaries

Implement the history engine in `crates/meshed-core/src/history/{mod,markers,checkpoint,publish,rollover,retention}.rs`; tests live in `crates/meshed-core/tests/history.rs`. The daemon owns `registry.json`, the operation queue, exclusion and the configured destination set. It acquires the per-canonical-common-dir queue permit, builds a core-owned `HistoryRepoContext`, and invokes the core engine while holding that permit. Core has no dependency on daemon, registry, `RepoId`, or queue types. `GitRunner`, `OperationContext`, `CanonicalRoot`, `DeviceId`, `OperationId`, `TargetId`, `TargetSpec`, and `TargetSyncConfig` are core-owned. No history code writes registry configuration.

This feature also owns additive history DTOs in `crates/meshed-protocol/src/history.rs`, daemon integration in `crates/meshed-daemon/src/history.rs`, shared client coverage and `crates/meshed-daemon/tests/history.rs`. Daemon-registry supplies the scheduler; this feature connects its existing scheduled and `SyncNow` paths to the history engine for enrolled history-mode repositories. Legacy-mode entries keep their existing target engine. Neither entry point creates another scheduler or bypasses the queue/exclusion.

Extend the daemon-owned registry mode with `sync_mode: daily_history`, preserving `legacy` as the import/default value. The daemon dispatches by this explicit mode, never by guessing from a branch name. A paused enrollment may select history mode for inspection; scheduling requires the reviewed branch/worktree transition and matching ownership markers. Reviewed cutover previews and applies the registry transition while scheduling remains paused. The core only consumes `HistoryRepoContext` and does not write the registry.

### Public interfaces

```rust
pub struct HistoryRepoContext {
    pub repo_key: String,
    pub device_id: DeviceId,
    pub source_branch: String,
    pub daily_branch: String,
    pub epoch: String,
    pub target_sync: TargetSyncConfig, // provides CanonicalRoot and ordered TargetSpec values
    pub signing_identity: SigningIdentity,
    pub policy: HistoryPolicy,
}
pub struct HistoryEngine<'a, R: GitRunner> { /* references to context and runner */ }
impl<'a, R: GitRunner> HistoryEngine<'a, R> {
    pub fn new(ctx: &'a HistoryRepoContext, runner: &'a R) -> Self;
    pub async fn tick(&self, now: DateTime<Utc>, operation: &OperationContext) -> Result<HistoryReport, HistoryError>;
}
// OperationContext is the core-owned type with OperationId and tokio_util::sync::CancellationToken.
pub struct HistoryReport {
    pub repo_key: String,
    pub checkpoint: PhaseReport,
    pub publication: PhaseReport,
    pub rollover: PhaseReport,
    pub retention: PhaseReport,
    pub operation_ids: Vec<OperationId>,
}
pub struct PhaseReport { pub state: PhaseState, pub source_sha: Option<Oid>, pub per_target: Vec<TargetOutcome>, pub detail: Option<String> }
pub enum PhaseState { NotDue, NoChanges, Complete, Partial, Blocked, Failed }
pub struct PublicationId { pub device_id: DeviceId, pub repo_key: String, pub local_day: NaiveDate, pub baseline: Oid, pub checkpoint_tip: Oid }
```

`now` is UTC input; convert through the IANA zone `Europe/Stockholm` to assign each successful checkpoint its capture date. Each publication baseline is the previous covered checkpoint boundary commit and tree; record `daily_parent_sha` separately as the reconciled daily branch tip. The delta is the three-way change from baseline tree to captured checkpoint tip tree, applied onto the current daily parent tree. Its endpoint is the latest completed checkpoint actually assigned to that local date. A publisher seals only those recorded checkpoint commits. Sealing freezes baseline, checkpoint list, tip, and delta-tree ID. Later writes cannot amend it. If the host missed midnight, it does not synthesize a missing date or range. `GitRunner::run(&self, repo: &Path, args: &[OsString], timeout: Duration, input: Option<&[u8]>, env: &[(OsString, OsString)], context: &OperationContext) -> Result<GitOutput, GitError>` is the core-owned async command boundary; all Git writes go through it with environment sanitization, normal hooks/signing, command-scoped `rerere.enabled=false` for merges, and explicit expected refs. The daemon queue serializes local writers; it is not a distributed lock. Across multiple remotes, Meshed detects conflicting ownership refs and pauses; it makes no atomic multi-remote ownership or distributed-consensus claim.

### Daemon history surface

Add `CommandV1::History(HistoryCommand)` and corresponding typed results. `HistoryCommand::List { repo_id: RepoId, cursor: Option<String>, limit: u16 }` returns `HistoryPageV1 { registry_revision: Revision, checkpoints: Vec<CheckpointSummaryV1>, publications: Vec<PublicationSummaryV1>, next_cursor: Option<String> }`; require `limit` in 1..=100 and cap the combined entries at that limit. Summaries preserve the exact owned ref/OID, capture time or publication day, marker phase, per-target expected/observed SHAs and any retention blocker. A cursor binds registry revision and the queried ref snapshot; changed inputs return `StaleCursor`. Query code never fabricates successful evidence from cache.

`HistoryCommand::PreviewRecovery { repo_id: RepoId, expected_revision: Revision }` returns `HistoryRecoveryPreviewV1 { registry_revision: Revision, source_head: String, operation_id: Option<OperationId>, retained_refs: Vec<String>, blockers: Vec<String> }`. It is an admin-only read-only inspection of Git history, operation markers and retained refs; mismatched revision or changed source during capture returns a typed stale-state error. Both queries use the repository queue for a coherent snapshot and expose no automatic lock release, conflict resolution, ref deletion or recovery-apply command. The UI owns presentation of this guidance. Reviewed cutover owns migration-specific recovery; inspected manual repairs retain their separate approval boundary.

`HistoryCommand::CommitModeTransition { repo_id: RepoId, expected_revision: Revision, expected_source_head: String }` is the admin-only mutation used by reviewed cutover after its branch transition. It requires the shared mutation idempotency key. The daemon acquires its own queue and repository exclusion, requires paused scheduling, revalidates the expected revision/HEAD plus checkpoint branch, publisher worktree and owned history markers, and only then commits `sync_mode: daily_history` through its registry transaction. Return `HistoryModeTransitionV1 { registry_revision: Revision, sync_mode: String, paused: bool }` with `sync_mode` exactly `daily_history` and `paused` true. Mismatch leaves registry/state intact; this command neither changes Git state nor resumes scheduling. Daily-history/6 produces this API and its tests. The cutover caller must release its own repository locks/queue permits before this request so the daemon can acquire them itself.

The daemon constructs `HistoryRepoContext` from the validated registry and owned Git markers while holding exclusion, invokes `HistoryEngine::tick` with the same operation context for scheduled work and `SyncNow`, and maps `HistoryReport` into the existing status/event/operation DTOs. Keep checkpoint and daily expected/observed SHAs separate. Partial delivery and retained cleanup remain visible through restart, and the daemon computes the aggregate once.

### Persistent marker and ref contract

Local refs are under the source repository's canonical Git common directory. The source branch is `refs/heads/meshed/checkpoint/<device>/<repo>/<epoch>/source`; remote checkpoint refs use ordinary branches under `refs/heads/meshed/checkpoint/` and remote metadata refs under `refs/heads/meshed/metadata/`. Map each local `refs/meshed/...` marker/checkpoint ref to its exact remote `refs/heads/meshed/metadata/...` name; never push or depend on arbitrary non-branch namespaces. Enrollment previews validate names and read advertisements without probe writes. This feature tests ordinary checkpoint/metadata publication and deletion-only expected-tip leases with disposable configured destinations, including rejecting providers. Actual delivery remains subject to installation/ship approval: unsupported publication blocks delivery, while unsupported optional cleanup retains old refs and reports the limitation. The publisher uses a separate managed worktree on the configured daily branch. Device IDs are the core `DeviceId` value (16-byte stable ID encoded as 32 lowercase hex characters); repository keys use the same 32-character encoding; local day is `YYYY-MM-DD`; operation IDs are lowercase SHA-256 hex of the UTF-8 tuple `device_id\nrepo_key\nday\nbaseline\ntip`.

| Ref / record | Object and fields | Meaning / recovery |
|---|---|---|
| `refs/meshed/checkpoints/<device>/<repo>/<epoch>/<sequence>` | Checkpoint commit; commit trailers `Meshed-Checkpoint: 1`, `Meshed-Device`, `Meshed-Repo`, `Meshed-Epoch`, `Meshed-Sequence`, `Meshed-Captured-At` (UTC RFC3339). | Immutable checkpoint identity and retention age. Source branch advances normally to its commit. |
| `refs/meshed/history/active/<device>/<repo>` | Lightweight ref to active checkpoint branch tip; updated by expected-old compare-and-swap. | Declares the one active Meshed writer/epoch; its remote branch is `refs/heads/meshed/checkpoint/<device>/<repo>/<epoch>/source`. Unexpected owner or tip mismatch blocks. |
| `refs/meshed/history/publications/<device>/<repo>/<day>` | Marker commit whose tree contains one canonical UTF-8 `marker.json`; commit has matching `Meshed-Publication: 1` trailer. | Immutable sealed-range record; remote branch is `refs/heads/meshed/metadata/publications/<device>/<repo>/<day>`. Fields: schema=1, publication_id, device_id, repo_key, day, baseline_sha, checkpoint_tip_sha, checkpoint_commit_shas, delta_tree_sha, daily_parent_sha, daily_commit_sha|null, state (`captured|empty|committed|partial|verified|rolled_over`), target receipts with `target_id`, fetched tip, and published tip. `verified` records one cutoff time and expected tips, not endlessly appended confirmation timestamps. Update only by a new marker commit parented to the prior marker; never rewrite. |
| Daily content commit trailers | `Meshed-Publication-Id`, `Meshed-Device`, `Meshed-Repo`, `Meshed-Day`, `Meshed-Baseline`, `Meshed-Checkpoint-Tip`, `Meshed-Delta-Tree`. | Remote-visible idempotency proof if marker push was interrupted. Exactly one matching daily commit is permitted for a publication ID and day. |
| `refs/meshed/history/candidates/<device>/<repo>/<epoch>` | Temporary candidate commit ref, updated with expected-old checks and removed only after successful switch or inspected recovery. | Makes prepared candidate recoverable without replacing the old active epoch. Its commit parent is only the new epoch base, never the old checkpoint tip. |
| `refs/meshed/history/rollovers/<device>/<repo>/<new-epoch>` | Marker commit with canonical `rollover.json`: schema, old/new epoch and branch, old source SHA, verified daily SHA, captured tree SHA, candidate SHA, phase (`prepared|validated|switched|delivered`), timestamps. | Resume a validated candidate after crash; remote branch is `refs/heads/meshed/metadata/rollovers/<device>/<repo>/<new-epoch>`. Expected old/new tips are always rechecked before a switch. |
| `refs/meshed/history/integrations/<device>/<repo>/<publication-id>` | Marker commit with canonical `integration.json`, parented only to the previous integration marker; JSON stores `integration_commit_sha`, publication ID, device/repo IDs, and signature identity as text. | The source merge commit carries `Meshed-Daily-Integration: 1`, `Meshed-Publication-Id`, `Meshed-Device`, `Meshed-Repo`; verify its signature against the configured service signing identity and match its SHA to the marker. Remote marker branch is `refs/heads/meshed/metadata/integrations/<device>/<repo>/<publication-id>`. The marker must not parent the source commit, so it cannot keep the old checkpoint chain reachable. |
| `refs/meshed/history/retired/<device>/<repo>/<epoch>/<sequence>` | Marker commit parented only to the prior retired marker; JSON contains former exact ref names and expected tips, youngest checkpoint time, coverage publication IDs and verified per-target SHAs, approval-plan ID, and removal time. OIDs are text fields. | Remote marker branch is `refs/heads/meshed/metadata/retired/<device>/<repo>/<epoch>/<sequence>`. Durable audit record is written before exact owned-ref deletion. It does not claim physical object deletion or retain checkpoint commits as parents. |

Marker JSON uses fixed field order, UTF-8, no insignificant whitespace, lowercase full OIDs, strict schema version, and no unknown keys. The publication `verified` marker is created once with one cutoff timestamp and fixed expected tips; retries compare actual refs to that marker and never append repeated verification timestamps. Metadata commits have parents only to the preceding marker in that same marker-ref chain. Every checkpoint/source/daily/candidate SHA in marker JSON is text; markers never use checkpoint commits as Git parents. Marker commits use normal identity, hooks, and signing. A marker update is append-only and must preserve prior fields/target receipts. A malformed marker, conflicting owner, broken parent chain, duplicate publication ID, or inconsistent trailers blocks writes and ref removal.

### Operation ordering and crash behavior

The user explicitly approved the deletion-only policy exception on 2026-10-28; see [R5 authorization](#requirement-r5--retention-and-ownership). This permits the guarded test path after implementation approval and a later separately approved release. It does not enable the runtime flag, authorize branch-history rewrites, or bypass any retention precondition below.

1. The daemon caller holds the repository queue. The core engine receives that call only after exclusion; it does not acquire a daemon lock. Read local HEAD, index, worktree, refs, and markers only after exclusion. Reject noncanonical root, inherited Git routing variables, unsafe mergeOptions, pre-existing unmerged state, or changed source state.
2. Fetch all enabled destinations successfully; capture immutable advertised branch/ref SHAs; validate ancestry and trees. On any fetch failure, perform no checkpoint, daily, rollover, or retention writes. Fetch metadata/ref snapshots are not source/index/branch/marker commits.
3. For checkpoint: validate the whole candidate through private index/object storage; reject staged/unstaged overlap and gitlinks; commit normally; create immutable checkpoint ref; push only the configured checkpoint ref to every target. Record each confirmed tip. Partial pushes retain commit and marker for retry.
4. For publication, seal one immutable captured range and append `captured` marker before creating content. Reconcile all captured daily tips in configured order with ordinary merges, clean-tree checks, ignored-file protection, disabled rerere replay, and no auto-abort. Apply the baseline-to-tip delta with three-way merge semantics, not whole-tree replacement. On conflict retain merge state and marker; block pushes.
5. Before daily commit creation, scan fetched daily history for the publication ID and same-day Meshed commit. If one exact commit exists, adopt its SHA; if zero, create one signed/hooked commit; if duplicate or range mismatch, block. Append a `committed` marker immediately after obtaining SHA. Push the daily branch and current publication marker ref independently to each target. After each target push, record observed branch-tip receipts in a `partial` marker and push that exact marker commit to each target, retrying the same marker SHA after partial marker delivery. Once each target contains the daily content commit and the same `partial` marker tip, fresh-fetch all targets and append one `verified` marker with a single cutoff time and the exact expected daily/marker tips. Push that exact `verified` marker once to all targets and fresh-fetch once to compare tips. If any target rejects either ref, retry the same marker SHA or remain partial; never append verification timestamps on each retry. Report full success only when every actual remote ref equals the recorded expected tip.
6. Merge the verified daily commit into source using normal merge rules after checkpointing any newer eligible local edit. Commit that integration with the required `Meshed-Daily-Integration` trailers and configured service signature, then create its exact integration marker. Accept this signed, marked service commit as service-owned; any other unexplained checkpoint commit is unexpected and blocks compaction/expiry. A merge conflict or dirty index/worktree defers rollover. Build the new epoch candidate from the verified daily base plus the remaining source delta in an isolated managed worktree; preserve normal hooks/signing. Require candidate tree exactly equals captured source tree and candidate ancestry excludes the old checkpoint chain.
7. Append `prepared`, then `validated` rollover marker. Recheck old branch name, HEAD, index tree, worktree status, expected daily SHA and candidate full tree immediately before the safe branch switch. Switch only between the two equivalent trees using the normal checkout operation, then compare-and-swap `refs/meshed/history/active/<device>/<repo>` from its expected old tip to the exact new epoch source tip. Append `switched` after source branch, HEAD, and active ref prove the new epoch. Before retention, publish the new epoch source branch and its immutable initial checkpoint-boundary ref to every enabled destination and freshly verify their expected tips. Append `delivered` only after every destination confirms both. A partial delivery preserves all old epoch refs, reports partial and resumes the same captured candidate delivery before minting another checkpoint or evaluating retention. Any interruption with ambiguity blocks and preserves both refs/worktrees.
8. Retention evaluates each exact owned ref independently. `HistoryPolicy.remote_ref_deletion_authorized` defaults false. Policy authorization was granted on 2026-10-28. If an installation lacks that recorded authorization or the opt-in runtime flag is false, never invoke the remote deletion transport: retain remote refs and report `DisabledByPolicy` for remote cleanup; successful synchronization remains separately verifiable. Require youngest checkpoint age >=24 elapsed UTC hours, verified daily coverage on every required target, no pending operation/range reference, no unexpected manual commit, and successful rollover with a freshly verified `delivered` record for the new epoch at every destination. Append and push the retirement audit marker before cleanup. Locally, delete the exact old epoch branch, checkpoint refs, candidate refs, remote-tracking refs, and clean service-owned candidate worktree using expected-tip checks. At each destination, delete only its mapped old source branch and checkpoint mirror refs; retain metadata branches as audit evidence. Delete local refs with `git update-ref -d <ref> <expected-oid>`. Delete each remote branch only with `git push --force-with-lease=<remote-ref>:<expected-oid> <url> :<remote-ref>`; this deletion-only expected-tip lease is the narrow no-force-policy amendment explicitly approved by the user on 2026-10-28. Implementation-plan and ship approvals remain separate. Never combine the lease with an update refspec or use it for non-fast-forward updates. Remove only the exact clean service-owned managed worktree after verifying its path and expected HEAD; preserve/block on dirty worktree. Never use wildcard/mirror prune. Remote deletion failure leaves a partial-retention report and retries exact refs. Ref deletion is not object GC. After exact cleanup, assert `git rev-list --all` has no old checkpoint-epoch commit reachable from active local/remote-tracking branches or metadata marker parents; if any remains reachable, stop and report it.

### Failure and idempotency table

| Last durable evidence | Recovery action |
|---|---|
| No checkpoint ref; source commit absent | Revalidate and retry candidate; failed hooks leave source state untouched. |
| Checkpoint commit/ref local; some checkpoint targets missing | Fetch all; verify same owned SHA; push missing exact refs; never recreate checkpoint. |
| Publication `captured`; no daily commit | Reconcile captured tips and retry delta application; preserve/block any merge state. |
| Daily commit exists; marker says captured | Adopt only if all identity trailers and delta-tree SHA match the unique commit; append committed marker. |
| Marker says committed; some targets lack daily branch or marker | Fetch all; prove safe fast-forward; push the same commit/marker; record successful targets. |
| All targets have commit and marker; local confirmation missing | Fresh-fetch all; append verified only from remote evidence. |
| Source contains a verified signed integration commit | Validate required trailers, marker, and signing identity; treat as service-owned during manual-commit checks. |
| Rollover prepared/validated; source remains old | Recheck every expected SHA/tree and cleanliness; continue only if exact preconditions hold. |
| Source switched; marker still validated | Prove source branch/HEAD equals candidate and old/new trees match; compare-and-swap active ref only if it still has the expected old tip; append switched. Otherwise block. |
| Source switched; new epoch delivery incomplete | Preserve all old refs, retry the same new source/boundary tips, fresh-verify every destination, and append delivered before any retirement. |
| Retirement marker exists; some ref deletions missing | Recheck ownership, exact names/tips, coverage and no pending ranges; delete only remaining matching refs. |
| Any marker collision, unexpected commit, non-FF, changed expected tip, or ambiguous branch state | Preserve all data; report blocked; require operator resolution. |

### Error and status behavior

Every Git failure records phase, command class, exit status, stdout and stderr. `Partial` means at least one destination durably advanced and at least one did not. `Blocked` means safe continuation requires operator resolution. Never report full synchronization based on cached status, local commit, or partial push. Do not auto-abort conflicts, force-push, reset, rebase, autostash, choose a conflict winner, clear locks, or run broad prune.
