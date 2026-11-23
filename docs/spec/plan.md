---
type: entrypoint
scope: implementation
children: []
updated: 2026-11-21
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

Product direction was approved on 2026-10-28. Each future feature needs a reviewed implementation plan before code. Downstream work starts only when the preceding whole feature is DONE. Detailed branch-scoped proposals remain preserved in the development checkout; they are not delivered contracts or implementation evidence.

| Order | Feature | Deliverable | Verification gate | Status | Starts when |
|---:|---|---|---|---|---|
| 1 | `rust-parity` | Rust CLI/core and dual-engine harness | [Source parity verified](../operators/rust-parity.md). Ship review pending. | IN PROGRESS | Implementation plan approved |
| 2 | `daemon-registry` | One worker, authenticated IPC, ordered targets/status | Registry/protocol/queue/recovery and target tests | NOT STARTED | rust-parity DONE |
| 3 | `daily-history` | Checkpoints, daily publication, rollover/retention and daemon history surface | Graph/tree/crash/DST/signing/delivery; catch-up with independent work | NOT STARTED | daemon-registry DONE |
| 4 | `file-management-mcp` | Granted stdio adapter and serialized operations | Real MCP client; race/permission/revision/recoverability tests | NOT STARTED | daily-history DONE |
| 5 | `tauri-application` | Cyberpunk menu bar client and repository/target controls | Shared design tokens, contrast/accessibility, frontend contract/type/build, native icons and isolated macOS smoke | NOT STARTED | file-management-mcp DONE |
| 6 | `reviewed-cutover` | Package, migration preview and rollback | Migration/scheduler failure matrix; separately approved live evidence | NOT STARTED | tauri-application DONE |

## Verification and release gates

- Implement test-first in disposable repositories. Preserve current safety cases, hooks and signing. Record failed commands/late defects in [lessons](lessons.md); refresh the active-rules digest.
- Run both Node syntax checks and the full suite against both engines. Run workspace Rust formatting, lint, test and build checks. Run spec validation, pre-merge drift and whitespace checks on the publication snapshot. Retire completed feature documents after promotion and preserve unfinished proposals for their implementation branches.
- Resolve supported desktop dependencies at implementation and add type, test and build checks for that feature.
- Apply the shared [cyberpunk design contract](design.md) in the desktop feature. Produce vector identity assets and simplified monochrome tray icons; verify semantic contrast pairs, keyboard focus, reduced motion and real macOS appearance before desktop acceptance. A generated concept sheet is reference material, not a completed icon deliverable.
- Commits, pushes and PR creation require an explicit request. Source publication does not authorize the planned application implementation or cutover.
- Separate ship approval controls installation, scheduling, migration, target activation and live writes. Ref expiry remains unimplemented, opt-in and subject to its narrow [retention contract](tech.md#planned-application-architecture) and live approval.

## Evidence and current focus

The [recovery record](../releases/2026-10-30-sync-recovery.md) holds test-first results, installed hash, signed reconciliation and dated live outcomes. [Structured verification](../releases/2026-10-31-sync-recovery-verification.json) records checked scheduler and heads. The [earlier release](../releases/2026-10-26-fetch-merge.md) preserves historical counts/deployment evidence.

The retained local `rust-parity` design and implementation plan describe the first feature. The [verification record](../operators/rust-parity.md) identifies the tested executable, baseline and checks. The separate ship review controls release and plan promotion.

The downstream proposals assign daemon history queries to daily-history, use client, key and payload to identify mutation replays, and carry a snapshot sequence through subscription recovery. The [shared design language](design.md) governs the desktop proposal. Each feature keeps its own implementation and ship gates.
