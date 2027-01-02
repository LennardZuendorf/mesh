---
type: entrypoint
scope: implementation
children: []
updated: 2027-01-01
---

# Mesh — Delivery state

The Rust CLI implements the [running product](product.md#running-service) and [technical contract](tech.md). It replaced the Node service on the operator's Mac, as the [cutover record](../releases/2026-12-09-rust-cli.md) describes and the operator confirmed on 2026-12-23. Each further installation needs its own [live admission](tech-release.md#live-admission).

## Delivered surfaces

| Feature | Live surface | Status |
|---|---|---|
| repo-sync-development-project | [Source and guide](../../README.md#contributing) | DONE |
| fetch-merge-before-push | [Captured-tip reconciliation](tech.md#captured-tip-reconciliation-and-publication--r4) | DONE |
| sync-recovery | [Staging guards](tech.md#local-saves-and-path-safety--r3), [recovery](tech-operations.md), [release](../releases/2026-10-30-sync-recovery.md) | DONE |

## Feature sequence

[Data Mesh](product.md#data-mesh) uses one bidirectional engine. The next isolated sync release brings the existing folder workflow onto the [shared domain](tech.md#one-synchronization-domain) and adds the [macOS sandbox package](tech-release.md#macos-isolated-sync-package). The next enrollment milestone connects existing Git directories and transfers the installed schedule safely. Automatic conflict resolution, [File MCP](https://github.com/LennardZuendorf/mesh/issues/8) and [File Bridge](https://github.com/LennardZuendorf/mesh/issues/12) follow.

Each row owns a deliverable. Implementation starts after its named features are DONE. Design can proceed while dependencies are open. Rows without a shared gate can advance in parallel. Every feature needs a reviewed design and implementation plan before code. The [GitHub roadmap](https://github.com/LennardZuendorf/mesh/issues/14) links the delivery issues.

| Order | Feature | Deliverable | Verification gate | Status | Starts when |
|---:|---|---|---|---|---|
| 1 | `rust-parity` | Rust engine for version 1 repositories | [Source parity](../operators/rust-parity.md), [installed build](../releases/2026-12-09-rust-cli.md) and [v0.2.1 casing test](../releases/2026-12-25-backup-prerequisites.md#rust-cli-delivery) verified | DONE | Keep live changes separate |
| 2 | `daemon-registry` | Daemon, authenticated local socket, registry and ordered status | [85 tests passed on the release tag](../releases/2026-12-25-backup-prerequisites.md#daemon-and-registry), including ownership, revision checks, serialization, restart and event replay | DONE | Source verified. Installation needs approval |
| 3 | `read-only-status` | macOS menu bar and small terminal UI | Both agree on partial delivery and age, pass accessibility checks and can exit during work | IN PROGRESS | Packaged accessibility checks pending |
| 3a | `sync-domain` | One source model, command path and status projection for both storage layouts | Use test doubles for both storage contracts before checkout enrollment. Equivalent inputs must yield the same policy decisions and receipt semantics | DESIGN | daemon-registry DONE |
| 3b | `macos-isolation` | App Sandbox worker, bundled Git and signed helpers with separate local access | Clean install, helper identity, access denial, restart, permission loss and rollback on a packaged candidate | DESIGN | daemon-registry DONE |
| 4 | `folder-backup` | Bidirectional folder sync with external metadata, history and restore | Prove offline saves, ordinary clone pushes, merged PRs, safe updates, manual recovery, convergence, read-back and restore | IN PROGRESS | daemon-registry DONE |
| 4a | `github-backup-identity` | GitHub.com and Enterprise Cloud wizard with App, private GitHub CLI and SSH delivery for #7 | Prove all three methods, account and agent independence, attribution, rotation, revocation and recovery in the folder package | DESIGN | daemon-registry DONE and folder backup interfaces available |
| 5 | `repository-enrollment` | Attach existing Git metadata to the same engine and rehearse reversible handoff | Identical sync cases, preserved signing, groups and hooks, one owner through interruption, separately approved live transfers | NOT STARTED | folder-backup, sync-domain, macos-isolation and github-backup-identity DONE |
| 6 | `conflict-resolution` | One resolution engine with records, review and undo; opt-in for every source | Every [resolution row](tech-conflicts.md#resolution-table) with both versions recoverable; interruption at every step; all sources without opt-in still stop | NOT STARTED | repository-enrollment DONE |
| 7 | `file-management-mcp` | File MCP and CLI operations for folders and repositories | Outdated edits, interrupted writes, path escapes, ignored files, revoked access and recoverable deletion with a real MCP client | NOT STARTED | conflict-resolution DONE |
| 8 | `remote-file-access` | File Bridge with sign-in, live routing and read-only access to the primary copy when offline | A cloud and a local client; computer online, offline and reconnecting; revocation on both sources; gateway replaced without data loss | NOT STARTED | file-management-mcp DONE |
| 9 | `offline-writes` | Changes accepted by the gateway while the computer is offline | Success only after the primary accepts; lost response; edits on both sides; reconnect with every version recoverable | NOT STARTED | remote-file-access DONE |

Preserve existing feature and unit IDs. `folder-backup` takes over the scope of `cloud-git-store`, `continuous-sync` and `github-mirror`. Each feature that changes installed software carries its own ship approval, which replaces the single final `reviewed-cutover`.

The retained design for `file-management-mcp` must be rebaselined: its operation set, size limit and refusal of outdated writes no longer match. The retained `daily-history`, `reviewed-cutover` and later `tauri-application` proposals are outside this sequence. They carry no approval to implement.

## Verification and release gates

- **Block the isolated sync release** until `sync-domain`, `macos-isolation`, `github-backup-identity` and `folder-backup` pass together on the same candidate. This is a release dependency, so identity work can use the current enrollment and delivery interfaces before folder backup is DONE. Require packaged tests, reviewed provider evidence and a combined Vibe review. Keep [live approval](tech-release.md#live-admission) separate.
- Run GitHub App, private GitHub CLI and dedicated SSH on both host types through the [wizard](design.md#github-setup-wizard). Verify actual Git read-back and restore after personal CLI logout and agent changes. Prove a missing or revoked grant cannot fall back, alter a source or erase a healthy copy’s verified result. Verify the [identity contract](tech-cloud.md#isolated-github-identity) across upgrades.

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing for version 1 repositories. Record failed commands and late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run both Node syntax checks and the full suite against both engines while the Node engine remains in source. Run workspace Rust formatting, lint, test and build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot.
- Prove that a version 1 repository and an enrolled folder run side by side without sharing a writer. Reject aliases, overlapping roots and shared Git common directories before activation.
- Exercise two sources at one destination. Prove confirmation precedes automatic private creation, account changes invalidate previews, retries never adopt unrelated storage and revoked access preserves pending work and previously verified copies.
- Recover local saves offline, after wake and after restart. A missing required fetch blocks sync commits, integration and pushes. After successful input validation, verify each push independently. Preserve held versions. Restore files and folders from a verified copy after losing local storage.
- Exercise the same cases for both Git directory locations as each adapter lands. Push from a normal clone with the daemon offline and merge a PR on a secondary destination. Verify the local files, merged ancestry, all configured heads and an unchanged retry. Test conflicts, unsafe paths, rewritten history, a concurrent push and an interrupted update. Require new consent before accepting incoming changes on #41 storage. Test manual conflict completion after restart, a rewind after integration and an incoming change that removes a local exclusion.
- Exercise status with one destination that accepts a commit and one that rejects it. After sleep or a daemon restart, both clients must mark cached results stale until they receive a fresh snapshot. Closing both clients must leave the work running.
- Apply the shared [design contract](design.md) to both clients. Verify keyboard navigation, contrast, reduced motion and readable status without color.
- Test the gateway against a disposable private repository before it is publicly reachable. Review authentication, permissions and revocation before the first real folder is enrolled for remote access.
- Commits, pushes and PR creation require an explicit request. Separate ship approval controls installation, scheduling, the first enrollment of a real folder, each repository handoff, turning on remote access for real content, gateway deployment and offline changes.
- Before remote access is turned on for a repository, the operator confirms that its content may be served through the chosen primary, the gateway host and the remote clients.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts and deployment evidence.

The [v0.3.2 release](https://github.com/LennardZuendorf/mesh/releases/tag/v0.3.2) includes bidirectional folder sync. [PR #56](https://github.com/LennardZuendorf/mesh/pull/56) updated the menu. The [existing identity setup](../operators/cli.md) still uses a container for GitHub CLI. The unified architecture and packaged sandbox are approved direction, with implementation and acceptance outstanding.

### Current sequence

1. Establish the shared domain contract and passive diagnostics. Compare status across clients for partial delivery, stale evidence and unverified pushes. Preserve compatibility with existing scheduled writers.
2. In parallel, qualify the sandboxed worker and bundled tools. Integrate the folder adapter and the three identity methods on one candidate for [#7](https://github.com/LennardZuendorf/mesh/issues/7). Require the [package checks](tech-release.md#macos-isolated-sync-package) applicable to folders before declaring this milestone complete.
3. Attach existing checkouts through the same domain for [#29](https://github.com/LennardZuendorf/mesh/issues/29). Prove repository-specific permissions, hook and signer behavior and reversible ownership before seeking separate approval per live source. Keep the existing writer in place until that handoff.

### Evidence for the macOS decision

On 2027-01-01 on macOS 27.3 arm64, ten local Git cycles after one warmup fetched, pushed and read back a fresh branch with a seeded 1 MiB file. All commit IDs and file bytes matched. Median times for the same bundled Git 2.98.0 were 209.10 ms native and 230.71 ms sandboxed. The sandboxed worker denied the unrelated test file. The native control read it. Both external Git launch attempts failed under App Sandbox.

A resident Linux VM using Git 2.52.1 took 105.80 ms on a RAM filesystem, excluding boot and host transfer. A minimal VM took 231 ms to start and used about 100 MiB of sampled host memory. The minimal sandboxed worker started in 7 ms and used about 2.7 MiB. The different storage and transports limit comparisons. These results support testing bundled Git in App Sandbox without a VM dependency. They provide no evidence of real provider access, battery cost, durable credentials or production signing.
