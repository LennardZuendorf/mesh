---
type: entrypoint
scope: implementation
children: []
updated: 2026-12-25
---

# Mesh — Delivery state

The Rust CLI implements the [running product](product.md#running-service) and [technical contract](tech.md). It replaced the Node service on the operator's Mac, as the [cutover record](../releases/2026-12-09-rust-cli.md) describes and the operator confirmed on 2026-12-23. Each further installation needs its own [live admission](tech-release.md#live-admission).

## Delivered surfaces

| Feature | Live surface | Status |
|---|---|---|
| repo-sync-development-project | [Source and guide](../../README.md#build-and-verify) | DONE |
| fetch-merge-before-push | [Captured-tip reconciliation](tech.md#captured-tip-reconciliation-and-publication--r4) | DONE |
| sync-recovery | [Staging guards](tech.md#local-saves-and-path-safety--r3), [recovery](tech-operations.md), [release](../releases/2026-10-30-sync-recovery.md) | DONE |

## Feature sequence

[Data Mesh](product.md#data-mesh) starts with folder enrollment, history, backup and restore. The GitHub identity wizard ships with this first release. Repository enrollment and conflict resolution follow. [File MCP](https://github.com/LennardZuendorf/mesh/issues/8) and [File Bridge](https://github.com/LennardZuendorf/mesh/issues/12) then extend access to the same sources.

Each row owns a deliverable. Implementation starts after its named features are DONE. Design can proceed while dependencies are open. Rows without a shared gate can advance in parallel. Every feature needs a reviewed design and implementation plan before code. The [GitHub roadmap](https://github.com/LennardZuendorf/mesh/issues/14) links the delivery issues.

| Order | Feature | Deliverable | Verification gate | Status | Starts when |
|---:|---|---|---|---|---|
| 1 | `rust-parity` | Rust engine for version 1 repositories | [Source parity](../operators/rust-parity.md), [installed build](../releases/2026-12-09-rust-cli.md) and [v0.2.1 casing test](../releases/2026-12-25-backup-prerequisites.md#rust-cli-delivery) verified | DONE | Keep live changes separate |
| 2 | `daemon-registry` | Daemon, authenticated local socket, registry and ordered status | [85 tests passed on the release tag](../releases/2026-12-25-backup-prerequisites.md#daemon-and-registry), including ownership, revision checks, serialization, restart and event replay | DONE | Source verified. Installation needs approval |
| 3 | `read-only-status` | macOS menu bar and small terminal UI | Both agree on partial delivery and age, pass accessibility checks and can exit during work | IN PROGRESS | Packaged accessibility checks pending |
| 4 | `folder-backup` | Data Mesh for folders and repository working files, with reusable destinations, private GitHub storage, history and restore | Prove isolated storage, untouched sources, offline capture, independent verification, safe restore and coexistence with version 1 | IN PROGRESS | daemon-registry DONE |
| 4a | `github-backup-identity` | GitHub-only setup wizard and isolated App, GitHub CLI and SSH delivery for #7 | Prove all three methods, account and agent independence, attribution, rotation, revocation and recovery in the folder package | DESIGN | daemon-registry DONE and folder backup interfaces available |
| 5 | `repository-enrollment` | Explicit two-way sync through shared enrollment, with reviewed handoff from version 1 and back | Hooks, signing, groups and outside pull requests preserved; interrupted handoff leaves one owner; reversal; the operator's two repositories moved under separate ship approval | NOT STARTED | folder-backup DONE |
| 6 | `conflict-resolution` | One resolution engine with records, review and undo; opt-in for repositories | Every [resolution row](tech-conflicts.md#resolution-table) with both versions recoverable; interruption at every step; repositories without opt-in still stop | NOT STARTED | repository-enrollment DONE |
| 7 | `file-management-mcp` | File MCP and CLI operations for folders and repositories | Outdated edits, interrupted writes, path escapes, ignored files, revoked access and recoverable deletion with a real MCP client | NOT STARTED | conflict-resolution DONE |
| 8 | `remote-file-access` | File Bridge with sign-in, live routing and read-only access to the primary copy when offline | A cloud and a local client; computer online, offline and reconnecting; revocation on both sources; gateway replaced without data loss | NOT STARTED | file-management-mcp DONE |
| 9 | `offline-writes` | Changes accepted by the gateway while the computer is offline | Success only after the primary accepts; lost response; edits on both sides; reconnect with every version recoverable | NOT STARTED | remote-file-access DONE |

Preserve existing feature and unit IDs. `folder-backup` takes over the scope of `cloud-git-store`, `continuous-sync` and `github-mirror`. Each feature that changes installed software carries its own ship approval, which replaces the single final `reviewed-cutover`.

The retained design for `file-management-mcp` must be rebaselined: its operation set, size limit and refusal of outdated writes no longer match. The retained `daily-history`, `reviewed-cutover` and later `tauri-application` proposals are outside this sequence. They carry no approval to implement.

## Verification and release gates

- **Block the first Data Mesh release** until `github-backup-identity` passes with `folder-backup` on the same candidate. This is a release dependency, so identity work can use the current enrollment and delivery interfaces before folder backup is DONE. Require packaged tests, reviewed provider evidence and a combined Vibe review. Keep [live approval](tech-release.md#live-admission) separate.
- Run GitHub App, dedicated GitHub CLI and dedicated SSH through the [wizard](design.md#github-setup-wizard). Verify actual Git read-back and restore after personal CLI logout and agent changes. Prove a missing or revoked grant cannot fall back, alter a source or block a healthy copy. Verify the [identity contract](tech-cloud.md#isolated-github-identity) across upgrades.

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing for version 1 repositories. Record failed commands and late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run both Node syntax checks and the full suite against both engines while the Node engine remains in source. Run workspace Rust formatting, lint, test and build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot.
- Prove that a version 1 repository and an enrolled folder run side by side without sharing a writer. Reject aliases, overlapping roots and shared Git common directories before activation.
- Exercise two sources at one destination. Prove confirmation precedes automatic private creation, account changes invalidate previews, retries never adopt unrelated storage and revoked access leaves other backups working.
- Save offline, recover missed events after wake and restart, retain the prior version of a held file and verify each delivery by read-back. Restore a file and a folder from a verified copy after losing local storage.
- Exercise status with one destination that accepts a commit and one that rejects it. After sleep or a daemon restart, both clients must mark cached results stale until they receive a fresh snapshot. Closing both clients must leave the work running.
- Apply the shared [design contract](design.md) to both clients. Verify keyboard navigation, contrast, reduced motion and readable status without color.
- Test the gateway against a disposable private repository before it is publicly reachable. Review authentication, permissions and revocation before the first real folder is enrolled for remote access.
- Commits, pushes and PR creation require an explicit request. Separate ship approval controls installation, scheduling, the first enrollment of a real folder, each repository handoff, turning on remote access for real content, gateway deployment and offline changes.
- Before remote access is turned on for a repository, the operator confirms that its content may be served through the chosen primary, the gateway host and the remote clients.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts and deployment evidence.

The [v0.2.1 release](https://github.com/LennardZuendorf/mesh/releases/tag/v0.2.1) contains the casing fix. The [release and daemon checks](../releases/2026-12-25-backup-prerequisites.md) cleared [#3](https://github.com/LennardZuendorf/mesh/issues/3) and [#4](https://github.com/LennardZuendorf/mesh/issues/4) for implementation at `75c2b9d`. The installed build and scheduler remain unchanged.

The menu preview is in source. [PR #34](https://github.com/LennardZuendorf/mesh/pull/34) closed unmerged. The Data Mesh branch incorporates its CLI and read-only terminal work. Activation checks exclusive ownership. [#7](https://github.com/LennardZuendorf/mesh/issues/7) owns the shared enrollment experience, file backup and the isolated GitHub identity prerequisite. The branch has file backup code. The wizard and new credential policy still need implementation and acceptance. [#29](https://github.com/LennardZuendorf/mesh/issues/29) adds two-way sync and reversible handoff. Keep gateway writes and automatic conflict resolution behind their later gates.
