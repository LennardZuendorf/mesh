---
type: entrypoint
scope: implementation
children: []
updated: 2026-11-22
---

# Meshed — Delivery state

The Node service implements the [running product](product.md#running-service) and [technical contract](tech.md). Its staging repair and inspected recovery are released. The native Rust CLI has passed [source parity verification](../operators/rust-parity.md) in the development project. The ship gate remains separate.

## Delivered surfaces

| Feature | Live surface | Status |
|---|---|---|
| repo-sync-development-project | [Source and guide](../../README.md#build-and-verify) | DONE |
| fetch-merge-before-push | [Captured-tip reconciliation](tech.md#captured-tip-reconciliation-and-publication--r4) | DONE |
| sync-recovery | [Staging guards](tech.md#local-saves-and-path-safety--r3), [recovery](tech-operations.md), [release](../releases/2026-10-30-sync-recovery.md) | DONE |

## Feature sequence

The [file sync and access direction](product.md#cloud-sync-and-remote-file-access-direction) puts file operations and synchronization at the center of the product. Each row owns a deliverable and begins after its named whole-feature gates are DONE. Independent rows can advance in parallel. Each feature needs a reviewed implementation plan before code. The [GitHub roadmap](https://github.com/LennardZuendorf/meshed/issues/14) links the delivery issues and their acceptance checks.

| Order | Feature | Deliverable | Verification gate | Status | Starts when |
|---:|---|---|---|---|---|
| 1 | `rust-parity` | Rust CLI/core and dual-engine harness | [Source parity verified](../operators/rust-parity.md). Approved engine swap awaits [live admission](tech-release.md#live-admission). | IN PROGRESS | Implementation plan approved |
| 2 | `daemon-registry` | One Rust writer, authenticated local IPC, registry and ordered status | Revision-bound enrollment, serialized operations, restart and event replay | NOT STARTED | rust-parity DONE |
| 3 | `cloud-git-store` | Private Git storage with verified snapshot receipts | Root isolation, expected refs, interrupted upload, restart durability | NOT STARTED | daemon-registry DONE |
| 4 | `daily-history` | Separate checkpoint and daily history, coverage and rollover | Graph, crash, DST, signing and coverage tests | NOT STARTED | daemon-registry DONE |
| 5 | `continuous-sync` | Ordinary folders and existing Git repos watched and synced to cloud | Safe enrollment, wake rescan, required-fetch failure, checkpoint convergence | NOT STARTED | cloud-git-store and daily-history DONE |
| 6 | `github-mirror` | Optional, explicitly enabled GitHub destination | No GitHub dependency when disabled; fetch and delivery gates when enabled | NOT STARTED | continuous-sync DONE |
| 7 | `file-management-mcp` | Atomic local file operations through CLI and stdio MCP | Create-if-absent, revision races, interrupted writes, revocation and recoverable deletion | NOT STARTED | daily-history DONE |
| 8 | `remote-file-access` | Authenticated CLI and MCP with live operations and verified cloud reads | Online, offline, stale snapshot, unknown mutation, revoked grant and reconnect tests | NOT STARTED | continuous-sync and file-management-mcp DONE |
| 9 | `status-tui` | Minimal Rust terminal status client | Shared status, sequence gaps, pending and partial delivery, monochrome terminal | NOT STARTED | continuous-sync DONE |
| 10 | `tauri-application` | Minimal macOS menu bar status surface with Rust service integration | Native icons, readable state, event recovery and isolated macOS smoke | NOT STARTED | continuous-sync DONE |
| 11 | `reviewed-cutover` | Package and migrate the cloud-enabled application | Installed identity, one scheduler, live and offline routing, safe rollback | NOT STARTED | daily-history, github-mirror, remote-file-access, status-tui and tauri-application DONE |

Rebaseline each retained design and plan against this sequence before implementation. Preserve existing feature and unit IDs. The first release routes remote mutations to the live device. Rebaseline `tauri-application/1` and `/4` around the minimal status view. Keep `tauri-application/2` and `/3` as richer controls for separate review. The new remote CLI adapter belongs to `remote-file-access`. Its local file API belongs to `file-management-mcp`.

The proposed first release uses self-hosted storage, read-only cloud fallback, and the existing 15-minute checkpoint and fetch-before-save policy. The [technical cloud contract](tech-cloud.md) defines the dependency seams. The next capability is [committed cloud writes](tech-cloud.md#committed-cloud-writes), tracked in [issue #15](https://github.com/LennardZuendorf/meshed/issues/15). Its implementation plan must resolve write authority, reconnect conflicts and compatibility with configured GitHub delivery before code.

## Verification and release gates

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing. Record failed commands/late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run both Node syntax checks and the full suite against both engines. Run workspace Rust formatting, lint, test and build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot. Retire completed feature documents after promotion and preserve unfinished proposals for their implementation branches.
- Resolve supported desktop dependencies at implementation and add type, test and build checks for that feature.
- Apply the shared [design contract](design.md) to both status clients. Verify terminal legibility, native menu bar appearance, accessible state cues and the quit-versus-pause boundary.
- Commits, pushes and PR creation require an explicit request. Source publication does not authorize the planned application implementation or cutover.
- Separate ship approval controls installation, scheduling, migration, target activation and live writes. Ref expiry remains unimplemented, opt-in and subject to its narrow [retention contract](tech.md#planned-application-architecture) and live approval.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts/deployment evidence.

The retained local `rust-parity` design and implementation plan describe the first feature. The [verification record](../operators/rust-parity.md) identifies the tested executable, baseline and checks. The separate ship review controls release and plan promotion.

Build the shared daemon and storage contracts before exposing the gateway. Exercise the first release on disposable data. Enroll a plain folder with GitHub unconfigured and verify its cloud snapshot without using Git commands. Read and write through the live device. Disconnect it and read the verified snapshot with provenance. Verify that the first release reports offline writes as unavailable. Reconnect and converge. Prove that both status clients report those transitions and that GitHub can be enabled explicitly. GitHub issues track feature acceptance.
