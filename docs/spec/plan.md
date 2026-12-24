---
type: entrypoint
scope: implementation
children: []
updated: 2026-12-24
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

The [product direction](product.md#direction) puts folder backup first, then the operator's existing repositories, then file access and remote access for both. Each row owns a deliverable and starts after its named features are DONE. Rows without a shared gate can advance in parallel. Every feature needs a reviewed design and implementation plan before code. The [GitHub roadmap](https://github.com/LennardZuendorf/mesh/issues/14) links the delivery issues.

| Order | Feature | Deliverable | Verification gate | Status | Starts when |
|---:|---|---|---|---|---|
| 1 | `rust-parity` | Rust engine for version 1 repositories | [Source parity verified](../operators/rust-parity.md) and [installed](../releases/2026-12-09-rust-cli.md). The filename-casing fix and regression test are in this source tree. Delivery requires the fix on `main` and in a published release. | IN PROGRESS | Plan approved |
| 2 | `daemon-registry` | Daemon, authenticated local socket, registry and ordered status | Source only. Verify revision-bound enrollment, exclusive ownership, serialization, restart and event replay | IN PROGRESS | Plan approved; DONE requires rust-parity DONE |
| 3 | `read-only-status` | macOS menu bar and small terminal UI | Both agree on partial delivery and age, pass accessibility checks and can exit during work | IN PROGRESS | Menu bar work began with daemon-registry; DONE requires daemon-registry DONE |
| 4 | `folder-backup` | Enrolled folders with several Git destinations, configuration CLI, history and restore, daemon installed beside the version 1 schedule | Plain folder without `.git`; offline save; one failed destination; oversized file; restore; no overlap with version 1 | NOT STARTED | daemon-registry DONE |
| 5 | `repository-enrollment` | Existing Git repositories run by the daemon in place, with reviewed handoff from version 1 and back | Hooks, signing, groups and outside pull requests preserved; interrupted handoff leaves one owner; reversal; the operator's two repositories moved under separate ship approval | NOT STARTED | folder-backup DONE |
| 6 | `conflict-resolution` | One resolution engine with records, review and undo; opt-in for repositories | Every [resolution row](tech-conflicts.md#resolution-table) with both versions recoverable; interruption at every step; repositories without opt-in still stop | NOT STARTED | repository-enrollment DONE |
| 7 | `file-management-mcp` | Complete file operations through the CLI and local MCP for folders and repositories | Outdated edits, interrupted writes, path escapes, ignored files, revoked access and recoverable deletion with a real MCP client | NOT STARTED | conflict-resolution DONE |
| 8 | `remote-file-access` | Public gateway with sign-in, live routing and read-only backup fallback for folders and repositories | A cloud and a local client; computer online, offline and reconnecting; revocation on both sources; gateway replaced without data loss | NOT STARTED | file-management-mcp DONE |
| 9 | `offline-writes` | Changes accepted by the gateway while the computer is offline | Success only after the primary accepts; lost response; edits on both sides; reconnect with every version recoverable | NOT STARTED | remote-file-access DONE |

Preserve existing feature and unit IDs. `folder-backup` takes over the scope of `cloud-git-store`, `continuous-sync` and `github-mirror`. Each feature that changes installed software carries its own ship approval, which replaces the single final `reviewed-cutover`.

The retained design for `file-management-mcp` must be rebaselined: its operation set, size limit and refusal of outdated writes no longer match. The retained `daily-history`, `reviewed-cutover` and later `tauri-application` proposals are outside this sequence. They carry no approval to implement.

## Verification and release gates

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing for version 1 repositories. Record failed commands and late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run both Node syntax checks and the full suite against both engines while the Node engine remains in source. Run workspace Rust formatting, lint, test and build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot.
- Prove that a version 1 repository and an enrolled folder run side by side without sharing a writer.
- Exercise status with one destination that accepts a commit and one that rejects it. After sleep or a daemon restart, both clients must mark cached results stale until they receive a fresh snapshot. Closing both clients must leave the work running.
- Apply the shared [design contract](design.md) to both clients. Verify keyboard navigation, contrast, reduced motion and readable status without color.
- Test the gateway against a disposable private repository before it is publicly reachable. Review authentication, permissions and revocation before the first real folder is enrolled for remote access.
- Commits, pushes and PR creation require an explicit request. Separate ship approval controls installation, scheduling, the first enrollment of a real folder, each repository handoff, turning on remote access for real content, gateway deployment and offline changes.
- Before remote access is turned on for a repository, the operator confirms that its content may be served through the chosen primary, the gateway host and the remote clients.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts and deployment evidence.

The current focus is an accurate baseline. Bring the casing fix into `main` and a release. Until then, do not replace the installed build with the published one, which lacks the fix. Review the daemon in [PR 23](https://github.com/LennardZuendorf/mesh/pull/23) and the menu bar in [PR 24](https://github.com/LennardZuendorf/mesh/pull/24). Then design `folder-backup`.
