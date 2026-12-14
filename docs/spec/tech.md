---
type: entrypoint
scope: technical
children: [tech-operations.md, tech-release.md, tech-cloud.md]
updated: 2026-12-14
---

# Mesh — Technical contract

This is the implementation contract for the [product](product.md). Node.js runs the installed service. The native Rust engine implements the same version 1 configuration and Git workflow in the development project. [Operations](tech-operations.md) governs exclusion, privacy and recovery. The [release contract](tech-release.md) governs verification and live cutover. The shared [design contract](design.md) owns presentation conventions for the planned clients.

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

Never reset, rebase, autostash, auto-abort, choose a conflict side, force-push, clear Git locks or repair nested repositories. Manual migration recovery verifies both base-relative changes and canonical producer paths, including apparently successful rename matches into historical duplicates; see [operations](tech-operations.md#inspected-migration-reconciliation).

## CLI, scheduling and verification — R5, R6

`--check` validates configuration. `--dry-run` checks local state/candidate eligibility and reports planned actions without fetching or mutating refs, real index, object storage or branches. It may write external logs, locks and disposable candidate storage. It does not test remote reachability, authentication or signing. `--repo` selects an entry; `--render-launch-agent` renders one per-user 900-second schedule.

Repository failures do not stop other entries. Any repository/remote failure yields nonzero exit. An occupied coordination lock reports a skip and can exit successfully; a skip never proves synchronization. Failures may appear on stdout as well as stderr. Count attempts by terminal events rather than duplicate scheduler copies.

The [release contract](tech-release.md) defines source verification and the evidence required for installed execution and live delivery.

## Daemon and registry source implementation

The source implements a per-user daemon with an authenticated owner-only Unix socket, bounded versioned frames, a revisioned registry, ordered targets and a shared client. Enrollment is previewed and applied paused. Target previews use read-only advertisements; write and deletion capability remain unverified until separately authorized operations. The generalized engine holds the shared runner and canonical repository exclusions, fetches every enabled target before local changes, integrates captured tips in order and independently verifies delivery. This is source verification only; the legacy scheduler remains authoritative until a separately approved cutover.

The daemon serializes operations by repository, persists idempotency receipts keyed by client, key and payload, and recovers only when pins and Git state permit it. Status carries ordered destination outcomes, independent last-verified evidence bound to target configuration, aggregate state and a monotonic snapshot sequence. A fresh partial delivery remains partial even without earlier verification for the failed target; stale evidence cannot establish current success. Event subscriptions resume from the snapshot sequence or require a fresh snapshot. Closing a client does not cancel work or scheduling. The server can return an uncorrelated typed error frame when no request can be correlated.

## Planned application architecture

After approved cutover, one long-running per-user daemon owns the Rust sync engine, schedule and repository queue. The CLI, Tauri menu bar client, terminal UI and later local stdio MCP adapter communicate with it over an authenticated owner-only Unix socket. Local control stays private to that socket. The separate [cloud gateway](tech-cloud.md) authenticates remote clients and routes requests.

The daemon/registry milestone provides a structured status snapshot and ordered updates. For each repository, report the current phase, each destination’s observed outcome and failure reason if present, and the last verified delivery time when known. When one destination accepts a commit and another rejects it, the repository result is partial.

The read-only status clients subscribe from the snapshot sequence so a change between reading and subscribing is recoverable. On disconnect, wake, daemon restart or a sequence gap, mark the previous observation stale and obtain a fresh snapshot before reporting current state. Closing a subscription leaves Git work and the schedule running. The daily-history milestone later adds checkpoint and daily-publication observations.

Use the Git CLI to preserve transport, signing, credentials and hooks. Resolve supported toolchain/dependency releases against official documentation at implementation and retain lockfiles. Historical machine versions are not requirements. Use Rust for both status clients. Revisit the retained Tauri and web UI proposal for the minimal native menu bar increment. Choose the host framework and applicable official Rust MCP SDK during feature design.

The MCP and CLI file interfaces use enrolled roots, paths, and opaque revisions. Git stores and transports file history behind that interface. The [cloud contract](tech-cloud.md) stages a live-device writer first and defines the invariants for later cloud commits.

The registry generalizes version-1 dual destinations into an ordered enabled-target list. Target changes use revision-bound previews and exact URL/ref, identity, ancestry, transport and namespace checks. Reject overlapping enrollment and independent source worktrees sharing a Git common directory. Credentials stay in existing Git/SSH systems. The [cloud contract](tech-cloud.md#synchronization-and-publication) defines fetch barriers and delivery for the new layout.

One writer device owns source checkpoint branches and a separate publisher worktree. Capture immutable checkpoint boundaries, reconcile daily branches in order and apply checkpoint ranges with three-way conflict detection. Keep covered checkpoint baselines separate from publication parents. Never replace the publisher's full tree or merge checkpoint ancestry into daily history.

Git history, markers and owned refs establish idempotent publication. Reconcile daily work back with normal source merges. Rollover requires daily delivery everywhere, incorporation into a resolved source checkpoint and a clean index/tree. A new epoch must reproduce the captured source tree and reach every required destination before retirement. New edits, incomplete delivery or unexpected manual history extend retention.

The 2026-10-28 policy exception permits only exact, owned, fully covered checkpoint-ref deletion after the youngest checkpoint is at least 24 elapsed hours old: `--force-with-lease=<owned-ref>:<expected-oid>` with an empty-source deletion refspec, never a branch update. Require verified replacement-epoch delivery, matching ownership/tips and no pending/unexpected work. Local deletion compares the old OID. Retention remains unimplemented, opt-in, disabled by default and subject to implementation and separate live ship approval. No broad pruning or daily-history rewrite is authorized.

The planned file service uses descriptor-scoped roots, per-operation grants, revision checks, exclusive temporary outputs and the shared queue. Reject traversal, symlink escapes and Git metadata access. Moves stay same-root/same-filesystem to an absent destination; unsupported moves fail without copy/delete fallback. Recoverable deletion requires durable ownership of content/metadata outside synced roots before removal. Interruption tests must prove a recoverable copy remains. Remote clients use the [same grants and mutation authority](tech-cloud.md#file-routing).

Reviewed cutover previews branch/permission/configuration changes, preserves original executable/configuration and hands scheduling to one backend under exclusion. Rollback checks later edits and branch/worktree/remote state; it cannot blindly restart legacy sync on a checkpoint branch. The [delivery sequence](plan.md#feature-sequence) retains implementation gates.
