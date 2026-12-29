---
type: entrypoint
scope: technical
children: [tech-operations.md, tech-release.md, tech-cloud.md, tech-conflicts.md, tech-ci.md]
updated: 2026-12-28
---

# Mesh — Technical contract

This is the implementation contract for the [product](product.md). The native Rust engine runs the [installed service](../releases/2026-12-09-rust-cli.md). The Node.js engine implements the same version 1 configuration and Git workflow and remains in source as the parity reference. [Operations](tech-operations.md) governs exclusion, privacy and recovery. The [release contract](tech-release.md) governs verification and live cutover. The [CI contract](tech-ci.md) governs checks and test placement. The shared [design contract](design.md) owns presentation conventions for the planned clients.

## Implemented surfaces

| Place | Responsibility |
|---|---|
| +code: `repo-sync.mjs` | Configuration, exclusion, Git process policy, grouped saves, reconciliation and CLI |
| +code: `repo-sync.test.mjs` | Disposable repositories/bare remotes; preservation, failure and PR-merge regressions |
| `crates/meshed-core` | Native Git subprocesses, lock receipts, candidate validation and version 1 reconciliation |
| `crates/meshed-cli` | Native CLI, LaunchAgent rendering and signal handling |
| `crates/meshed-protocol`, `crates/meshed-client` | Versioned local wire types and shared authenticated client |
| `crates/meshed-daemon` | Local daemon, registry, queue, status, recovery and Unix IPC |
| `repos.brain.json`, `repos.agents.example.json` | Installation examples; active configuration stays outside source |
| `README.md` | Operating commands and schedule/recovery instructions |
| `docs/releases/` | Dated source, installation and runtime evidence |

Both engines use `/usr/bin/git`. The Node CLI requires Node.js 24 or newer. Rust development uses the pinned toolchain and Cargo lockfile. The [parity checks](../operators/rust-parity.md) cover both engines.

## Configuration and identity — R1

Use strict version-1 JSON: `version`, `repos`, optional `commandTimeoutSeconds` and optional absolute `sshAuthSock`. Reject unknown keys. Each entry provides a unique ID, absolute root, attached branch, Conventional Commit subject, exactly `origin` and `mirror` with expected URLs, and optional nonoverlapping relative-directory groups. HTTPS URLs cannot contain credentials.

Before staging, verify canonical root, attached branch, exact fetch/push URLs, author/committer identity, operation markers and index. Reject unmerged entries, gitlinks, occupied Git operation/index locks and nonempty `branch.<branch>.mergeOptions`. Custom merge options can silently select `ours`; preserve the operator's configuration for review.

Reject configured parent segments when lexical and physical resolution select different roots. The Rust engine uses the verified canonical root for the repository lock and Git working directory.

## Exclusion and process policy — R2, R5

Acquire runner exclusion before reading configuration for writes, then canonical repository exclusion before reading Git state used to plan writes. Release only owned identities. Preserve existing exclusions, including retained migration locks; [operations](tech-operations.md#owned-exclusion-and-recovery) defines inspected recovery.

Remove inherited Git routing/index/object/config overrides before invoking Git. Pin configured SSH-agent selection for transport, signing and launchd. Preserve signing and hooks without unsigned fallback or credential bypass. Disable interactive prompts, bound actual Git process groups and fail on timeout/output overflow. Timeout defaults to 120 seconds and accepts 1–300 seconds.

## Local saves and path safety — R3

Collect cached, working-tree and eligible untracked paths with NUL-delimited output and literal pathspec input. Filter the terminal empty record and sort by locale-independent byte comparison. Preserve ignored files and tracked files beneath ignored parents. Rust carries raw Unix path bytes through Git and the filesystem. JavaScript decodes Git output as UTF-8.

Refuse staged/unstaged overlap. Use `lstat` to detect recreated cached deletions, including dangling symlinks; only `ENOENT` proves absence. Guard before candidate validation, before staging each real group and immediately before its selected commit. A previous group's hook may recreate the next group's path.

Validate the entire candidate in an exclusive temporary index and private object storage before real index/HEAD changes. Reject candidate gitlinks. Partition selected paths from the relevant index: tracked updates use `git add -u`, eligible additions use `git add -A`; skip empty subsets. Preserve already-staged deletions instead of passing absent paths to `add -A`. Candidate discovery and writes share the private environment.

Commit each configured group, then remaining shared paths, with explicit selected paths, normal hooks/signing and unrelated staged groups preserved. Tests must inspect the real index separately from Git's temporary `commit --only` index.

## Captured-tip reconciliation and publication — R4

1. Fetch the configured branch from `origin`, then `mirror`, without tags/submodule recursion. Attempt both for diagnostics and capture immutable SHAs. Either fetch failure prevents local saves, merges and pushes for that repository.
2. Reject fetched trees with gitlinks and histories without a common ancestor. Recheck branch and expected HEAD after network waits, then save eligible groups.
3. Require a clean index/tree. Merge captured `origin`, then captured `mirror`. Incorporated tips are no-ops, descendants fast-forward and nonconflicting divergence uses normal merges. Two-parent PR merges from either destination follow the same path.
4. Protect ignored files with `--no-overwrite-ignore`. Disable rerere replay per merge with `rerere.enabled=false`; `--no-rerere-autoupdate` alone is insufficient. Preserve hooks/signing.
5. Failed/conflicting integration preserves files, index and operation markers and blocks both pushes. Recheck branch, expected HEAD, cleanliness, operation state and complete tree after merges and before publication.
6. Push the same verified final SHA independently to both configured destinations. A failed first push does not suppress the second. Later cycles fetch current tips and reconcile normally after rejection/partial delivery.

Never reset, rebase, autostash, auto-abort, choose a conflict side, force-push, clear Git locks or repair nested repositories. These limits govern version 1 repositories. Every enrolled source stops on unresolved conflicts. A later feature allows any source to opt into automatic resolution under the [resolution contract](tech-conflicts.md). Manual migration recovery verifies both base-relative changes and canonical producer paths, including apparently successful rename matches into historical duplicates; see [operations](tech-operations.md#inspected-migration-reconciliation).

## CLI, scheduling and verification — R5, R6

`--check` validates configuration. `--dry-run` checks local state/candidate eligibility and reports planned actions without fetching or mutating refs, real index, object storage or branches. It may write external logs, locks and disposable candidate storage. It does not test remote reachability, authentication or signing. `--repo` selects an entry; `--render-launch-agent` renders one per-user 900-second schedule.

Repository failures do not stop other entries. Any repository/remote failure yields nonzero exit. An occupied coordination lock reports a skip and can exit successfully; a skip never proves synchronization. Failures may appear on stdout as well as stderr. Count attempts by terminal events rather than duplicate scheduler copies.

The [release contract](tech-release.md) defines source verification and the evidence required for installed execution and live delivery.

## Daemon and registry source implementation

The source implements a per-user daemon with an authenticated owner-only Unix socket, bounded versioned frames, a revisioned registry, ordered targets and a shared client. Enrollment is previewed and applied paused. Target previews use read-only advertisements; write and deletion capability remain unverified until separately authorized operations. The generalized engine holds the shared runner and canonical repository exclusions, fetches every enabled target before local changes, integrates captured tips in order and independently verifies delivery. The version 1 schedule retains each existing repository until its separately approved [handoff](#enrolled-repositories).

The daemon serializes operations by repository, persists idempotency receipts keyed by client, key and payload, and recovers only when pins and Git state permit it. Status carries ordered destination outcomes, independent last-verified evidence bound to target configuration, aggregate state and a monotonic snapshot sequence. A fresh partial delivery remains partial even without earlier verification for the failed target; stale evidence cannot establish current success. Event subscriptions resume from the snapshot sequence or require a fresh snapshot. Closing a client does not cancel work or scheduling. The server can return an uncorrelated typed error frame when no request can be correlated.

[PR #41](https://github.com/LennardZuendorf/mesh/pull/41) added private Git history, delivery and restore. Its file publisher currently refuses another writer’s tip on `mesh-device`. The architecture below replaces that restriction. Merging #41 did not enable inbound file synchronization.

## Planned application architecture

```mermaid
flowchart TB
    cli["CLI · setup and recovery"] --> client["Shared Mesh client"]
    tui["Terminal UI · read only"] --> client
    menu["Menu bar · read only"] --> client
    mcp["Local File MCP · planned"] -.-> client
    client <-->|"Commands, snapshots and events"| daemon["Daemon · ownership, queue and durable state"]
    daemon --> engine["Data Mesh core · one bidirectional sync engine"]
    engine --> local["Local Git adapter"]
    engine --> remote["Isolated Git transport"]
    local --> repo["Existing Git directory"]
    local --> external["Private Git directory outside the folder"]
    remote --> app["GitHub App"]
    remote --> gh["Dedicated GitHub CLI container"]
    remote --> git["Standard SSH or HTTPS"]
    app <--> branches["Configured branches · primary and copies"]
    gh <--> branches
    git <--> branches
    other["Other Git clients"] <--> branches
    daemon -.-> bridge["File Bridge · planned"]
    bridge -.->|"Primary only, when authorized"| branches
```

One Data Mesh domain owns synchronization. The Rust core decides which histories can be integrated, which paths may change and when a destination is verified. The daemon owns enrollment, durable state, locks, scheduling, retries and one serialized queue per local source. Git storage and remote transport are separate adapters. The planner never selects behavior from the metadata location.

The CLI, menu bar, terminal UI and future local File MCP adapter use a shared client and authenticated owner-only socket. Each surface owns its navigation and presentation. Configuration and recovery belong to the CLI. [File Bridge](tech-cloud.md) remains a separate gateway with its own grants. It can reuse core rules without owning local scheduling.

### Source enrollment

One source has a canonical root, Git directory and common directory identity, attached branch, exclusions, revision and ordered bindings. Each binding identifies one exact repository, endpoint, ref and isolated profile generation. Select one primary for gateway reads. Every enabled binding contributes incoming history and receives the reconciled result.

Preview is read-only. Bind consent to client, revision, owner, local identities, branch, incoming effects, history exposure, exclusions, accounts, audience and exact remote storage. Recheck under runner and canonical exclusions. Reserve a single local owner across restarts. Reject aliases, overlapping roots, shared common directories and duplicate local bindings to the same repository and ref. A preview of a scheduled entry cannot preempt its owner.

Existing #41 consent covered outbound copies only. Keep those entries paused for sync until the user reviews both directions, validates remote identity and history, upgrades credentials and confirms the working tree that will receive changes. Preserve local versions, pending work, recovery and receipts. If a backed-up folder already has its own Git history, require an explicit reconciliation or export and fresh enrollment. Never splice unrelated histories.

### Enrolled repositories

The Git adapter resolves the existing worktree, Git directory and common directory, including linked worktrees. Never relocate them, rewrite personal Git configuration or change the selected branch. Preserve signing, hooks, commit groups and staged versions. Use the same [capture and delivery](#capture-and-delivery) as a folder with external metadata.

The version 1 job retains its current entries and credentials until [reviewed handoff](tech-release.md#repository-handoff). Under exclusion verify the original configuration, clean state, isolated transport, signed history where required and delivery to every branch. Transfer only the approved entry. Interruption leaves one paused owner. Preserve reversal evidence and all other entries.

### Enrolled folder storage

For a plain folder resolve a private Git directory, index and object database outside the source and pass the worktree explicitly. Leave no Git metadata in the folder. Protect this storage from ambient Git settings. Pin identity, hooks, filters and line endings to preserve exact bytes. If ownership, root identity or metadata location changes, pause for review.

Persist approved exclusion rules outside synchronized content. Never let a change to an ignore file, tracked set or configuration silently widen that boundary. Apply new restrictions immediately. Require a reviewed preview before previously excluded paths become eligible for capture, publication or file access. Protect already queued work too.

Both layouts honor exclusions and protect Git metadata, ignored files and unrelated staged work. Reject ambiguous nested repositories, gitlinks, unsafe links, path collisions and incompatible trees before applying changes. Check the strictest destination limits. Retain the previous version of a held or unreadable path. Never infer deletion from a failed read or overwrite the held file during inbound sync.

### Capture and delivery

1. Watch and rescan on startup, wake, missed events and manual requests. Poll remote branches even when the working tree has no edits. Persist eligible local bytes and revision evidence in private recovery storage while offline. A local save is recoverable before any Git commit. It never advances a ref or proves remote delivery.
2. Under exclusion fetch and validate all enabled tips, reachable histories and trees before a sync commit, merge or push. Verify identity and exact branch. Persist each validated incoming tip and its ancestry evidence separately from delivery receipts before integration. Reject any later non-descendant of that observation, including after a crash. A missing input pauses the cycle while local saves continue. Only an approved initial publication may initialize a verified empty binding. Unexpected disappearance, rewinds and unrelated histories require review.
3. Before the first commit on an unborn branch, establish the reviewed remote history as its base if any destination already has content. Import remote-only paths safely, retain disjoint local additions and stop on differing overlaps. Never manufacture an unrelated root. Recheck the local branch, worktree and index. Validate the full candidate privately. Commit eligible pending changes under [existing safety rules](#local-saves-and-path-safety--r3). Preserve concurrent work. Integrate the optional gateway input when enabled, then pinned tips in binding order. Fast-forward where possible and merge compatible divergence normally. Preserve unresolved state and block publication on conflict. Resume only through [reviewed recovery](tech-conflicts.md#manual-recovery) with fresh pins.
4. Apply incoming changes to the working folder even on a remote-only cycle. Check affected paths before replacement, including ignored, staged, held and newly created files. Retain the actual displaced file or directory entry in private recovery storage, including during deletion. Never let a Git checkout bypass this protection. Stop if the filesystem cannot preserve it safely. Resume against actual Git state and path identities. Never discard concurrent edits. Apply the [deletion guard](tech-conflicts.md#deletion-guard) before any large removal, including fast-forwards.
5. Revalidate the integrated result and local state. Require a clean index. Only pinned held paths may differ from the committed tree. Block a change to those paths or a collision with incoming work. Permit unrelated edits to converge. Publish the exact same commit using ordinary fast-forward pushes to each binding. Persist intent first. Require the exact validated old ref value, or approved absence for creation, through the push transaction. Reject a mismatch without changing the branch. Verify by reading the exact ref back. Record successes independently. A failed push does not undo another success. A changed branch requires fresh inspection and reconciliation before retry. Never force, delete or blindly replay a push.

A new descendant on any synchronized branch is normal input, including a commit made in another clone or a merged pull request. Never treat an unrelated branch as input. Use the same [conflict policy](tech-conflicts.md) for all sources.

### Backup identity boundary

Apply [isolated transport](tech-cloud.md#isolated-github-identity) to every remote operation for every enrolled source. Separate API grants, transport credentials and local signing. Bind receipts to source, binding revision, grant generation, repository, branch, commit and tree. Refresh expiring sessions within a grant. Replacing the authority or method requires new consent.

### Status

The daemon publishes a snapshot with a sequence number and ordered updates. For each source report the phase, incoming revisions, metadata location, latest local save, pending local changes when known, primary, each destination's result and last verified time, files that are not backed up, conflicts to review and any pending approval. When one destination accepts a commit and another rejects it, the result is partial. Clients subscribe from the snapshot sequence. On disconnect, wake, restart or a sequence gap they mark the previous observation stale and fetch a fresh snapshot.

### File operations

File MCP exposes the same file service as the CLI for enrolled Data Mesh sources. The file service uses descriptor-scoped roots, per-operation grants, revision checks and the shared folder queue. Reject traversal, symlink escapes and Git metadata access. Refuse ignored files, so the live folder and the backup expose the same set. Publish each change atomically. Deletion keeps a recoverable copy, and an interrupted operation must leave one. Every read returns a revision. A write names the revision it started from or requires that the file does not exist. A write from an outdated revision goes through the [resolution contract](tech-conflicts.md#live-edits) with that revision as its base. Without automatic resolution every source refuses stale writes. Serialize file operations with sync. Refuse changes during conflicts, Git operations or staged changes to the target.

Return bounded pages and ranges so large files and folders stay usable. Retain the client identity, idempotency key and payload of each change so a retry after an unknown outcome cannot apply it twice.

Use the Git CLI through scoped local and remote adapters. Resolve supported toolchain and dependency releases against official documentation at implementation and retain lockfiles. The [delivery sequence](plan.md#feature-sequence) holds the implementation gates.

The checkpoint-deletion exception approved on 2026-10-28 belongs to the daily-history design, which is outside the current direction. It is unimplemented and grants nothing to enrolled folders.
