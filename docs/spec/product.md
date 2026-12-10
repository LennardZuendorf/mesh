---
type: entrypoint
scope: product
children: []
updated: 2026-12-10
---

# Meshed — Product

Meshed is evolving into a file sync and access engine for enrolled folders. People and agents work with files through MCP and the CLI. Meshed uses Git internally for history, comparison and recovery. [Technical contracts](tech.md) describe implementation. [Design language](design.md) governs presentation. [Delivery state](plan.md) identifies what exists.

## Running service

The current product is the Rust Meshed CLI with a per-user macOS schedule. It saves eligible local changes and reconciles one configured branch with exactly `origin` and `mirror`. Either destination may receive independent commits or merged PRs. A successful cycle incorporates both captured histories and publishes the same resulting commit to both destinations.

- **Preserve work.** Keep tracked source, ignored files, staged versions, unrelated staged groups, signing, hooks and credential policy intact. Reject ambiguous overlapping versions.
- **Fetch before saving.** Both fetches must succeed and pass validation before synchronization creates a local commit, merges or pushes. Other repositories may still run when one is blocked.
- **Reconcile both destinations.** Support fast-forwards, nonconflicting divergence and two-parent PR merges at either remote. Conflicts preserve files and Git operation state and block publication for that repository.
- **Protect private content.** Repository ignore policy controls eligible additions. Recovery must check relocated runtime, generated output and archive boundaries before synchronization resumes.
- **Recover partial delivery.** Failed pushes retain accepted commits. Later cycles fetch current tips and reconcile through normal history.
- **Report observed outcomes.** A skip, dry run, empty stderr, clean local tree or passing source test does not establish convergence. Operational recovery requires the installed version, a completed scheduler result and independently checked destination heads.

The December release record identifies the Mac running this version. [Mac cutover record](../releases/2026-12-09-rust-cli.md)

The CLI provides configuration checks, repository selection, local dry runs and scheduler rendering. The schedule attempts synchronization every 15 minutes while logged in and awake. Sleeping intervals are skipped. An occupied coordination lock produces a reported skip; age or an absent process does not authorize removal.

The [Cargo integration suite](../operators/rust-parity.md) exercises the compiled CLI against disposable Git repositories. The [release gates](plan.md#verification-and-release-gates) control deployment.

## Approved application direction

The operator approved the application direction on 2026-10-28 and the first status milestone on 2026-12-08. Each milestone needs a reviewed implementation plan and approval.

1. **Recover recent work.** Capture eligible changes every 15 minutes and verify every enabled destination before reporting full checkpoint synchronization.
2. **Keep daily history.** Create at most one automatic content commit per changed repository per calendar day. Preserve independent commits and reconciliation merges. Empty days need no content commit.
3. **Retain checkpoints.** Keep at least the most recent 24 elapsed hours. Expiry requires verified daily coverage and replacement-epoch delivery at every required destination. Blocked publication extends retention.
4. **Preserve work and Git policy.** Carry the running safety contract into every writer. Fetch and validate enabled reconciliation destinations before synchronization commits/integration. Publish with normal fast-forward pushes.
5. **Control destinations locally.** Enroll canonical folders, select daily branches, configure destinations and pause/resume through Meshed. Preview and validate changes before activation. Removing a destination retains its data.
6. **Show verified state.** After the daemon and registry, ship read-only sync status in the macOS menu bar and terminal. Distinguish pending, running, paused, blocked, offline, partial and confirmed synchronization. When daily history ships, show checkpoint and daily-publication status separately.
7. **Manage granted files through MCP.** Permit bounded reads, revision-checked writes, moves and recoverable deletion within enrolled roots. Coordinate writes with synchronization. Reject escapes and Git metadata writes.
8. **Recover interruptions.** Use Git history, operation markers and owned refs. Retain already-created publications after partial delivery and expose incomplete destinations.
9. **Migrate through review.** Keep the installation until an approved cutover previews configuration, branch changes, permissions and rollback. Exactly one backend owns scheduling afterward.

The planned application embraces a cyberpunk identity built around the selected angular circuit **M** and squared wordmark. Dark surfaces and electric accents support clear, accessible operation. The [design contract](design.md) owns shared visual rules; styling must preserve honest status, readable errors and explicit controls.

## Cloud sync and remote file access direction

- Enroll an ordinary local folder or an existing Git repository. Meshed watches for changes and catches up when connectivity returns. A plain folder works without Git commands, GitHub credentials, or a GitHub repository. Existing Git workflows can opt into GitHub synchronization per folder.
- Create, read, update, and delete granted files through the same interface in MCP and the CLI. Each supported mutation applies in full or leaves the file state unchanged. Clients use file paths and revision identifiers. Meshed manages commits, refs, and transport internally.
- Select the best authorized source for each operation using availability, freshness, and write authority. Report which source answered and what revision it used. Show when a change is committed and when each copy has received it.
- When the device is offline, the target behavior is to commit an authorized change in Meshed's cloud copy if the cloud can safely accept writes. Keep the revision available for comparison and recovery. Sync it back to the device when it reconnects. Preserve conflicting versions for review.
- Use a small Rust TUI and macOS menu bar app to show local activity, cloud delivery, optional GitHub delivery and actionable failures. Clients read the service's status and do not schedule their own work.

The proposed first release uses a self-hosted cloud service, cloud reads, and writes through a reachable device. Cloud commits are the next capability. The [delivery plan](plan.md#feature-sequence) records the order and acceptance gates.

## Planned boundaries

- The first release assigns one Meshed writer device to each folder and its destinations. The cloud write design must establish write authority per folder. Independent human and agent changes on daily branches remain supported.
- Source folders use checkpoint branches; a separate managed worktree publishes daily history. Existing published history remains valid.
- Proposed day boundaries use `Europe/Stockholm`; retention uses elapsed UTC time across daylight-saving changes. Publication catches up after sleep/downtime.
- File operations use grants per root and operation. Local MCP uses stdio and remote access uses the authenticated gateway. Recovery storage stays outside synced roots. Moves stay within one granted root and filesystem and require an absent destination.
- The per-user background service keeps syncing when either or both clients close. The menu bar shows which repositories need attention and when delivery was last verified. The terminal UI shows the current phase, each destination’s outcome and any failure reason. Both label the last observation as stale when they lose contact. A separate web client needs its own design.

| Surface | Owns | Boundary |
|---|---|---|
| Sync engine | Configured roots, saves, reconciliation and delivery | No arbitrary discovery or automatic conflict selection |
| Local control | Validated configuration, pause/resume and observed status | Existing credentials and SSH-agent approval remain authoritative |
| File MCP and CLI | Granted file operations with source and revision | First release routes mutations to the connected device |
| Cloud copy | Verified revisions for remote access, comparison and recovery | Cloud mutations require a reviewed write authority and reconnect contract |
| Tauri menu bar and terminal UI | Read-only views of the same sync cycle | Opening or quitting a view leaves scheduling and active work with the daemon |
| Later desktop controls | Repository and destination management, pause/resume and recovery guidance | The daemon validates and executes mutations |
| Migration/recovery | Preview, owned exclusion and rollback evidence | No automatic lock reclamation or history cleanup |

Product approval does not establish implementation, installation or remote-retention approval. Dated release records grant no authority for later operations. See [delivery gates](plan.md#verification-and-release-gates) and [operations](tech-operations.md).
