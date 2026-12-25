---
type: entrypoint
scope: technical
children: [tech-operations.md, tech-release.md, tech-cloud.md, tech-conflicts.md, tech-ci.md]
updated: 2026-12-25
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

Never reset, rebase, autostash, auto-abort, choose a conflict side, force-push, clear Git locks or repair nested repositories. These limits govern version 1 repositories. Enrolled folders, and enrolled repositories that opt in, resolve conflicts under the [resolution contract](tech-conflicts.md). Manual migration recovery verifies both base-relative changes and canonical producer paths, including apparently successful rename matches into historical duplicates; see [operations](tech-operations.md#inspected-migration-reconciliation).

## CLI, scheduling and verification — R5, R6

`--check` validates configuration. `--dry-run` checks local state/candidate eligibility and reports planned actions without fetching or mutating refs, real index, object storage or branches. It may write external logs, locks and disposable candidate storage. It does not test remote reachability, authentication or signing. `--repo` selects an entry; `--render-launch-agent` renders one per-user 900-second schedule.

Repository failures do not stop other entries. Any repository/remote failure yields nonzero exit. An occupied coordination lock reports a skip and can exit successfully; a skip never proves synchronization. Failures may appear on stdout as well as stderr. Count attempts by terminal events rather than duplicate scheduler copies.

The [release contract](tech-release.md) defines source verification and the evidence required for installed execution and live delivery.

## Daemon and registry source implementation

The source implements a per-user daemon with an authenticated owner-only Unix socket, bounded versioned frames, a revisioned registry, ordered targets and a shared client. Enrollment is previewed and applied paused. Target previews use read-only advertisements; write and deletion capability remain unverified until separately authorized operations. The generalized engine holds the shared runner and canonical repository exclusions, fetches every enabled target before local changes, integrates captured tips in order and independently verifies delivery. The version 1 schedule retains each existing repository until its separately approved [handoff](#enrolled-repositories).

The daemon serializes operations by repository, persists idempotency receipts keyed by client, key and payload, and recovers only when pins and Git state permit it. Status carries ordered destination outcomes, independent last-verified evidence bound to target configuration, aggregate state and a monotonic snapshot sequence. A fresh partial delivery remains partial even without earlier verification for the failed target; stale evidence cannot establish current success. Event subscriptions resume from the snapshot sequence or require a fresh snapshot. Closing a client does not cancel work or scheduling. The server can return an uncorrelated typed error frame when no request can be correlated.

## Planned application architecture

One per-user daemon owns enrolled folders and repositories, their schedule and a serialized queue for each. The CLI, menu bar, terminal UI and local File MCP adapter reach it over an authenticated owner-only Unix socket. [File Bridge](tech-cloud.md) is the gateway for remote clients. The daemon and gateway share the Rust core and the file operation contract.

**Exactly one writer per folder.** The version 1 schedule keeps the repositories that are not enrolled. The daemon takes only what is enrolled. Enrollment refuses an overlap with a version 1 repository, another enrollment or a shared Git common directory. Both writers hold the shared exclusion before reading state. Only a reviewed [repository handoff](#enrolled-repositories) moves a repository between them.

### Source enrollment

Use one CLI journey for both modes. Model source identity separately from mode, reusable [destination settings](tech-cloud.md#destinations-and-branch-ownership) and the storage bound to each source. A folder or repository can use file backup. Only an explicit repository enrollment can select two-way sync. Preserve version 1 behavior. Before resuming GitHub file delivery with an older profile, require an explicit [identity upgrade](tech-cloud.md#isolated-github-identity).

Preview is read-only. Bind confirmation to the client, registry revision, canonical source identity, mode, exclusions, account references, primary and copies, and exact storage to create or use. Recheck under exclusion before activation. Reject stale or overlapping enrollments, including path aliases and version 1 roots. A private history directory alone cannot identify the source. Keep one durable owner across interruptions.

### Enrolled repositories

These rules apply to two-way sync.

The daemon runs the captured-tip contract above for an existing repository, generalized to an ordered list of one or more remotes. Preserve its working tree, `.git`, branch, commit groups, hooks, signing and SSH-agent selection. Keep the all-remotes fetch barrier.

The handoff previews the exact version 1 entry, remotes, primary and effects. Under runner and repository exclusion it verifies a clean, delivered state, removes that entry from the version 1 configuration, and activates the enrollment. An interruption leaves the repository paused with one recorded owner, never with two writers. Reversal restores the entry after checking for later edits and remote advances. Other version 1 entries are unaffected.

File operations change the working tree through the repository's queue. The next cycle commits them through the normal groups, hooks and signing. A file operation refuses to run while the repository has unresolved conflicts, staged versions of the target path or an operation in progress.

When automatic resolution is on, reconcile each incoming tip in order: the gateway branch, then each remote. Each step is one two-sided merge.

### Enrolled folder storage

File backup uses the same capture path for ordinary folders and existing repository working trees.

- Keep Git data in private service storage outside the source and pass its location explicitly to each Git process. Never create or adopt a `.git` entry in the source. Exclude Git metadata, including worktree pointers. Never stage, commit, switch branches, install hooks or configure remotes in the source. Snapshot eligible working files independently of any staged version.
- Isolate the managed repository from ambient Git policy. Pin its hooks path, identity, line-ending and filter settings, and maintenance. Store exact bytes. Resolve GitHub credentials only from the selected Mesh identity. Keep source ignore and remote discovery separate from backup transport.
- Honor ignore files and show the resulting exclusions in the enrollment preview. A nested Git repository blocks enrollment until it is excluded explicitly.
- Check file size against the strictest destination limit before creating a commit, because a rejected object would block every later delivery. Hold back an oversized file. If an earlier version is already stored, keep that version in the tree and report the file as out of date.
- Never record a held-back or unreadable file as a deletion.

### Capture and delivery

These steps apply to file backups. Local capture does not depend on provisioning or network credentials.

1. Watch for changes while awake and capture once they settle. Rescan at startup, after wake and after a missed event.
2. Commit locally without contacting any destination.
3. Only when offline gateway writes are enabled, fetch the gateway branch from the primary and integrate it under the [resolution contract](tech-conflicts.md).
4. Push the device branch to every destination independently with ordinary fast-forward pushes. Retry each destination separately.

An unreachable primary skips step 3 and its own push. It does not stop the copies. A destination whose device branch holds unexpected commits is blocked and reported; Mesh never forces it. Delivery is verified only after Mesh reads the expected commit back from that destination.

### Backup identity boundary

The daemon owns the [GitHub identity contract](tech-cloud.md#isolated-github-identity) for every remote operation, including restore. Keep authority to create and inspect repositories separate from the push method. Bind confirmation and receipts to stable identity IDs, generation and storage identity. An expiring session is replaceable within a generation. Replacing the authority or method requires a reviewed change. Local history uses a stable Mesh author independent of the delivery account.

### Status

The daemon publishes a snapshot with a sequence number and ordered updates. For each source report the mode, phase, latest local save, pending local changes when known, primary, each destination's result and last verified time, files that are not backed up, conflicts to review and any pending approval. When one destination accepts a commit and another rejects it, the result is partial. Clients subscribe from the snapshot sequence. On disconnect, wake, restart or a sequence gap they mark the previous observation stale and fetch a fresh snapshot.

### File operations

File MCP exposes the same file service as the CLI for enrolled Data Mesh sources. The file service uses descriptor-scoped roots, per-operation grants, revision checks and the shared folder queue. Reject traversal, symlink escapes and Git metadata access. Refuse ignored files, so the live folder and the backup expose the same set. Publish each change atomically. Deletion keeps a recoverable copy, and an interrupted operation must leave one. Every read returns a revision. A write names the revision it started from or requires that the file does not exist. A write from an outdated revision goes through the [resolution contract](tech-conflicts.md#live-edits) with that revision as its base. A repository without automatic resolution refuses it.

Return bounded pages and ranges so large files and folders stay usable. Retain the client identity, idempotency key and payload of each change so a retry after an unknown outcome cannot apply it twice.

Use the Git CLI to preserve transport and credentials. Resolve supported toolchain and dependency releases against official documentation at implementation and retain lockfiles. The [delivery sequence](plan.md#feature-sequence) holds the implementation gates.

The checkpoint-deletion exception approved on 2026-10-28 belongs to the daily-history design, which is outside the current direction. It is unimplemented and grants nothing to enrolled folders.
