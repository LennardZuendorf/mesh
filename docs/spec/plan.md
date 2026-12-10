---
type: entrypoint
scope: implementation
children: []
updated: 2026-12-10
---

# Meshed — Delivery state

The Rust CLI implements the [running product](product.md#running-service) and [technical contract](tech.md). Its staging repair and inspected recovery are released. The workspace includes native [CLI integration tests](../operators/rust-parity.md). Each additional installation requires its own live admission.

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
| 1 | `rust-parity` | Rust CLI/core and dual-engine harness | [Source parity verified](../operators/rust-parity.md). Rust CLI admitted on the Brain/Agents Mac. [Mac cutover record](../releases/2026-12-09-rust-cli.md) | DONE | Implementation plan approved |
| 2 | `daemon-registry` | One Rust writer, authenticated local IPC, registry and ordered status | Revision-bound enrollment, serialized operations, restart and event replay | NOT STARTED | rust-parity DONE |
| 3 | `read-only-status` | Read-only Tauri macOS menu bar and terminal UI for current sync behavior | Both clients agree on partial delivery and freshness, pass accessibility checks, and can exit during sync | NOT STARTED | daemon-registry DONE |
| 4 | `cloud-git-store` | Private Git storage with verified snapshot receipts | Root isolation, expected refs, interrupted upload, restart durability | NOT STARTED | read-only-status DONE |
| 5 | `daily-history` | Separate checkpoint and daily history, coverage and rollover | Graph, crash, DST, signing and coverage tests | NOT STARTED | read-only-status DONE |
| 6 | `continuous-sync` | Ordinary folders and existing Git repos watched and synced to cloud | Safe enrollment, wake rescan, required-fetch failure, checkpoint convergence | NOT STARTED | cloud-git-store and daily-history DONE |
| 7 | `github-mirror` | Optional, explicitly enabled GitHub destination | No GitHub dependency when disabled; fetch and delivery gates when enabled | NOT STARTED | continuous-sync DONE |
| 8 | `file-management-mcp` | Atomic local file operations through CLI and stdio MCP | Create-if-absent, revision races, interrupted writes, revocation and recoverable deletion | NOT STARTED | daily-history DONE |
| 9 | `remote-file-access` | Authenticated CLI and MCP with live operations and verified cloud reads | Online, offline, stale snapshot, unknown mutation, revoked grant and reconnect tests | NOT STARTED | continuous-sync and file-management-mcp DONE |
| 10 | `tauri-application` | Extend the desktop client with repository and target controls | Shared design tokens, contrast/accessibility, frontend contract/type/build, native icons and isolated macOS smoke | NOT STARTED | file-management-mcp DONE |
| 11 | `reviewed-cutover` | Package and migrate the cloud-enabled application | Installed identity, one scheduler, live and offline routing, safe rollback | NOT STARTED | daily-history, github-mirror, remote-file-access, read-only-status and tauri-application DONE |

Rebaseline each retained design and plan against this sequence before implementation. Preserve existing feature and unit IDs. The first release routes remote mutations to the live device. Deliver the `status-tui` work and the menu bar status scope of `tauri-application/1` and `/4` together in `read-only-status`, as approved on 2026-12-08. Keep `tauri-application/2` and `/3` as richer controls for separate review. The new remote CLI adapter belongs to `remote-file-access`. Its local file API belongs to `file-management-mcp`.

The proposed first release uses self-hosted storage, read-only cloud fallback, and the existing 15-minute checkpoint and fetch-before-save policy. The [technical cloud contract](tech-cloud.md) defines the dependency seams. The next capability is [committed cloud writes](tech-cloud.md#committed-cloud-writes), tracked in [issue #15](https://github.com/LennardZuendorf/meshed/issues/15). Its implementation plan must resolve write authority, reconnect conflicts and compatibility with configured GitHub delivery before code.

## Verification and release gates

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing. Record failed commands/late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run workspace Cargo tests, including the CLI integration suite, plus formatting, lint and locked build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot. Retire completed feature documents after promotion and preserve unfinished proposals for their implementation branches.
- Resolve supported desktop dependencies at implementation and add type, test and build checks for that feature.
- Exercise the first status milestone with disposable destinations. Have `origin` accept a commit and `mirror` reject it. Check the menu bar attention cue and terminal detail against both observed outcomes. After sleep or a daemon restart, both clients must mark cached results stale until they receive a fresh snapshot. Close both clients during a run and verify the daemon finishes it and starts the next scheduled cycle.
- Apply the shared [design contract](design.md) to both clients. Verify keyboard navigation and readable status with terminal colors disabled. Produce vector identity assets and simplified monochrome tray icons, and check their appearance on macOS at the first menu bar milestone. Check semantic contrast, keyboard focus and reduced motion as each desktop surface ships.
- Commits, pushes and PR creation require an explicit request. Source publication does not authorize the planned application implementation or cutover.
- Separate ship approval controls installation, scheduling, migration, target activation and live writes. Ref expiry remains unimplemented, opt-in and subject to its narrow [retention contract](tech.md#planned-application-architecture) and live approval.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts/deployment evidence.

The retained local `rust-parity` design and implementation plan describe the first feature. The [verification record](../operators/rust-parity.md) identifies the tested executable, baseline and checks. The December engine handoff covered the version 1 CLI on one Mac. The later reviewed-cutover milestone covers the cloud-enabled application. [Mac cutover record](../releases/2026-12-09-rust-cli.md)

Build the shared daemon and storage contracts before exposing the gateway. Exercise the first release on disposable data. Enroll a plain folder with GitHub unconfigured and verify its cloud snapshot without using Git commands. Read and write through the live device. Disconnect it and read the verified snapshot with provenance. Verify that the first release reports offline writes as unavailable. Reconnect and converge. Prove that both status clients report those transitions and that GitHub can be enabled explicitly. GitHub issues track feature acceptance.
