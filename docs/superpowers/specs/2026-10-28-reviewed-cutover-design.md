---
type: feature-design
feature: reviewed-cutover
parent: ../../spec/product.md
updated: 2026-11-01
---

# Reviewed cutover — Design

**Plan:** [reviewed-cutover implementation plan](../plans/2026-10-28-reviewed-cutover.md).

## Product intent

**Parent:** [../../spec/product.md](../../spec/product.md)  
**Architecture:** [#technical-design](#technical-design)

## Outcome

Move an existing installation to Meshed through a reviewable migration preview and an explicit apply command, while preserving data and ensuring exactly one active scheduler owns each enrolled repository.

## Requirements

### Requirement: R1 — Reviewable migration plan

Meshed MUST preview canonical roots, source and daily branches, configured remotes/URLs, checkpoint ownership, registry changes, required permissions, scheduler changes, rollback limits, and exact Git actions before mutation. Preview is read-only, uses `git ls-remote` to record advertised branch tips without fetching or writing repository metadata, is repeatable, and expires if captured source or remote identities change. `MigrationPlan` separates `preview` from `apply`; apply requires an explicit invocation and a reviewed plan digest.

#### Scenario: the existing configuration and installation
- **GIVEN** the existing configuration and installation
- **WHEN** the operator requests preview
- **THEN** Meshed reports canonical roots, exact remotes, branch transitions, registry changes, permissions, scheduler changes, rollback procedure, and a stable plan digest without changing files, refs, schedulers, or remotes.

#### Scenario: a source or remote advances after preview
- **GIVEN** a source or remote advances after preview
- **WHEN** apply receives the stale plan digest
- **THEN** it refuses before mutation and produces a new preview requirement.

#### Scenario: an invalid root
- **GIVEN** an invalid root, unsupported branch/worktree layout, unexpected Meshed ownership ref, or incompatible remote
- **WHEN** preview runs
- **THEN** it lists the blocking evidence and does not offer an applicable plan.


### Requirement: R2 — Checked and recoverable apply

Apply MUST run only after an explicitly approved release and explicit operator invocation. It MUST acquire Meshed's exclusion before reading state, preserve source/index/ignored files/hooks/signing, and stop on any failed check. A failed apply leaves all work recoverable and records the exact phase. Rollback MUST inspect current source branch, history, worktrees, later edits, and remote advances; it MUST NOT blindly restart the legacy runner after source has moved off its old branch.

#### Scenario: an approved plan digest and unchanged inspected state
- **GIVEN** an approved plan digest and unchanged inspected state
- **WHEN** apply runs
- **THEN** it performs the listed transition in order and records before/after refs and source state.

#### Scenario: apply fails during branch transition
- **GIVEN** apply fails during branch transition
- **WHEN** the operator requests recovery
- **THEN** Meshed reports retained refs/worktrees and safely resumes or pauses; it does not reset, rebase, stash, auto-abort, select conflict winners, or discard files.

#### Scenario: source is now on a checkpoint branch with later edits
- **GIVEN** source is now on a checkpoint branch with later edits
- **WHEN** rollback is requested
- **THEN** Meshed keeps the new scheduler paused and preserves all work until a checked compatible state is prepared; it never starts the old runner against the moved source.


### Requirement: R3 — Single scheduler ownership and release evidence

The cutover MUST wait for the old installed runner process to exit and prove the old schedule is inactive before enabling the Meshed daemon. It MUST preserve every pre-existing stale lock file; it MUST NOT unlink a lock merely because the legacy service owns it or it appears stale. The old scheduler MUST remain active until the reviewed apply phase explicitly disables it; Meshed MUST not enable its schedule until the old scheduler is confirmed stopped. The ship gate requires installed binary hash, a completed installed scheduler cycle, and independently queried actual remote branch heads.

#### Scenario: the legacy runner is active or its owned lock cannot be safely inspected
- **GIVEN** the legacy runner is active or its owned lock cannot be safely inspected
- **WHEN** cutover starts
- **THEN** Meshed blocks and does not enable a second scheduler or unlink any pre-existing lock, including one that appears stale.

#### Scenario: the old scheduler is confirmed inactive and the daemon is enabled
- **GIVEN** the old scheduler is confirmed inactive and the daemon is enabled
- **WHEN** a scheduler cycle completes
- **THEN** evidence identifies the installed binary hash, exit status and time, and actual heads from every configured remote.

#### Scenario: either scheduler transition or installed-cycle verification fails
- **GIVEN** either scheduler transition or installed-cycle verification fails
- **WHEN** cutover ends
- **THEN** status is blocked or partial and instructions identify the single safe active/paused owner state.


## Scope

| | |
|---|---|
| Owns | `MigrationPlan` read-only preview, explicit apply/recovery boundary, macOS packaging and scheduler handoff, operator cutover and rollback documentation. |
| Does not own | History algorithms/marker formats, automatic install/update, live scheduler activation without separate ship approval, remote deletion, or automatic rollback that could discard work. |

## Acceptance

Disposable migration rehearsals prove deterministic preview, stale-plan rejection, failure recovery, scheduler mutual exclusion, and safe rollback when source no longer uses its former branch. Live ship approval is separate. A claimed operational cutover requires installed hash, completed installed scheduler exit, and actual remote heads; source tests alone do not pass the gate.

## Technical design

**Parent:** [../../spec/tech.md](../../spec/tech.md)  
**Requirements:** [#product-intent](#product-intent)

### Owned files and public interface

Own `crates/meshed-cli/src/migration.rs`, `packaging/macos/launchd/com.meshed.daemon.plist`, `packaging/macos/install.sh`, `packaging/macos/README.md`, and `docs/operators/cutover.md`. Migration delegates repo writes to `meshed-core` and scheduler/registry coordination to the daemon; CLI code does not implement a second Git runner or directly edit daemon registry internals.

```rust
pub struct MigrationPlan {
    pub schema: u32,
    pub plan_id: PlanId,
    pub captured_at: DateTime<Utc>,
    pub registry_revision: RegistryRevision,
    pub repositories: Vec<RepositoryMigrationPreview>,
    pub old_scheduler: SchedulerSnapshot,
    pub new_scheduler: SchedulerSnapshot,
    pub permissions: Vec<PermissionPreview>,
    pub actions: Vec<MigrationAction>,
    pub rollback: RollbackPreview,
    pub digest: Sha256Digest,
}
pub async fn preview(config_path: &Path, now: DateTime<Utc>, runner: &impl GitRunner) -> Result<MigrationPlan, MigrationError>;
pub async fn apply(plan: &MigrationPlan, approved_digest: Sha256Digest, ctx: &MigrationContext) -> Result<MigrationReport, MigrationError>;
pub async fn inspect_recovery(operation_id: OperationId, ctx: &MigrationContext) -> Result<RecoveryReport, MigrationError>;
pub async fn rollback(plan: &MigrationPlan, ctx: &MigrationContext) -> Result<RollbackReport, MigrationError>;
```

The CLI exposes read-only `meshed migrate preview --json` and an explicit `meshed migrate apply --plan-digest <sha256>` invocation. No daemon, GUI, install hook, or scheduler calls `apply` implicitly. Preview uses `git ls-remote --heads` against each exact configured URL and ordinary `refs/heads/` daily/checkpoint/metadata refs; it does not run `git fetch` or write repository metadata. The plan digest is SHA-256 over the frozen canonical preview JSON with `digest` omitted; it includes registry revision, canonical source root, exact remote URLs and advertised SHAs, source branch/HEAD/index/worktree fingerprints, old/new scheduler identity, and ordered actions. Validate that frozen document's digest, then compare current semantic state with captured fingerprints. Keep its `captured_at` frozen; a later clock time alone does not invalidate the plan. Validate scheduler actions already performed by this operation against their recorded before/after states, rather than comparing their new state with the original pre-apply snapshot. Unknown schema fields or digest mismatch reject apply. Build with the workspace's pinned supported Rust toolchain, edition `2024`, resolver `3`, and target macOS `13+`; verify the declared `rust-version` and packaging dependencies against official compatibility documentation. Install a per-user launchd LaunchAgent only through the reviewed install action. The first cutover does not use Tauri autostart or `SMAppService` helper registration.

### Registry, paths, and scheduler order

Registry is `~/.config/meshed/registry.json`; daemon state and operation journals are under `~/.local/state/meshed`. Preserve the existing config and installation as rollback evidence. The preview names each exact path, ref, and scheduler label. Packaging installs a versioned daemon binary and launchd plist without enabling either during package construction. Tauri v2 is a per-user `LSUIElement` client and does not own the scheduler.

Apply order under shared legacy and Meshed exclusion:

1. Acquire the legacy runner lock using its exclusive-create/token protocol before reading configuration for a write plan, then acquire daemon runner exclusion in a documented fixed order. Load only the selected configuration, canonicalize declared roots, acquire their legacy per-root locks in canonical byte order, derive common-directory identities, and hold daemon queue permits. Preserve every pre-existing lock: occupied, stale or ambiguous locks block. Release only this process's exact tokens. These are local locks, not distributed ownership across remotes.
2. Verify the frozen plan digest and compare current configuration, registry, source/index/worktree, remote advertisements and scheduler state with captured inputs. The shared runner lock prevents new legacy work. Reject stale state before changing either scheduler.
3. Fetch every target into a fresh create-only namespace `refs/meshed/tmp/migrations/<plan_id>/<attempt_id>/<target_id>/<ref-key-sha256>` using explicit refspecs, `--no-tags --no-write-fetch-head`. Compare each fetched tip with its approved advertisement and validate trees/history. No source/index/worktree/owned branch or marker commit begins until all fetches pass. Temporary refs are inspected evidence; cleanup uses exact expected tips.
4. Append a signed prepared migration marker, disable the legacy scheduler through its owner, and prove it inactive. Compare this result with the action's expected after-state. Hold exclusion throughout; a stop failure leaves Meshed disabled. Git migration markers under `refs/meshed/migrations/<plan_id>` contain plan digest, action index, expected before/after refs and completion evidence, and parent only prior metadata markers. `MigrationJournalV1` is an evidence cache, never transition authority. Resume compares markers with actual refs/worktrees, launchd artifacts and processes; disagreement blocks.
5. Apply reviewed branch/worktree actions through core APIs and record each boundary in Git markers. Start the Meshed LaunchAgent with all repository scheduling paused; its control endpoint must be available without taking the worker's repository exclusions. Prove the old job remains inactive and the new daemon owns the intended binary and IPC endpoint. Release this operation's held runner/repository locks and queue permits before sending the authenticated `HistoryCommand::CommitModeTransition` delivered by [daily-history](2026-10-28-daily-history-design.md#daemon-history-surface). Supply the approved registry revision and resulting source HEAD recorded by the branch transition; the daemon acquires its own exclusion, revalidates branch/worktree/ownership evidence, and commits history mode while remaining paused. An external edit or mismatch blocks this handoff. Only then issue authenticated resume and wait for a scheduler cycle. Holding migration locks during a daemon mutation or worker wait would deadlock it. Never blindly restart legacy against a moved source.
6. Verify installed binary SHA-256, a completed installed scheduler operation with exit status/time, and independently queried actual heads for every target. Only then report verified cutover. Failed enable, lock release, resume or verification leaves explicit paused/applied-unverified state and preserved evidence. Actual activation requires separate ship approval.

Rollback first gathers current branch, HEAD, index, worktree, worktree registrations, Git migration marker chain, journal cache, destination heads, and actual launchd/process state. If source no longer occupies the legacy branch or contains later changes, rollback pauses Meshed and retains all data until a reviewed reverse transition is available; it does not reactivate the legacy scheduler. Reversal is permitted only when a new checked preview proves compatibility and preserves source tree/index/remote commits.

### Crash-state contract

| Git marker, journal cache, and observed state | Resume or recovery behavior |
|---|---|
| Preview exists; no journal | Recompute preview; apply only matching digest. |
| Migration marker `prepared`; no action complete | Recheck all inputs and restart at action 1; stale inputs require new preview. The journal alone cannot authorize progress. |
| Repository transition partly complete | Inspect Git refs/worktrees against the exact expected before/after values; continue only from a proven boundary, otherwise block without cleanup. |
| Old scheduler still active or any old lock remains | Keep Meshed scheduler disabled; wait for owner-controlled stop or block. Preserve lock files; never unlink a stale lock. |
| Old scheduler inactive; Meshed disabled | Keep synchronization paused; safely resume apply or leave explicit manual recovery instructions. |
| Both schedulers appear active | Disable only the newly installed Meshed scheduler through its owned control; preserve locks and report conflict. Do not make repository writes. |
| Meshed active; verification incomplete | Pause writes; rerun read-only hash, completed-cycle, and live-head checks. Do not report cutover complete. |
| Source on checkpoint branch with edits or remote advances | Do not restart legacy service. Keep Meshed paused or active only after explicit operator choice and a fresh safe reconciliation report. |

### Failure and reporting

Every action records start/end UTC timestamps, argv class, exit code, stdout and stderr, before/after refs, binary hash where applicable, and scheduler identity. Distinguish `preview`, `blocked`, `partial`, `applied_unverified`, and `verified`; only `verified` satisfies R3's evidence gate. No live test in this feature's acceptance suite mutates the installed scheduler or real remotes.
