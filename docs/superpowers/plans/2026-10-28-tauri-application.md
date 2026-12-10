---
type: feature-plan
feature: tauri-application
sibling: ../specs/2026-10-28-tauri-application-design.md
parent: ../../spec/plan.md
updated: 2026-11-02
---

# Tauri Application Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans for main-thread implementation; use superpowers:subagent-driven-development only if selected at the human gate. Steps use checkbox tracking. Independent review remains required.

**Goal:** Deliver the cyberpunk Meshed menu bar/status application with daemon-controlled destinations, recovery visibility and accessible operational controls.

**Architecture:** A Tauri 2 shell authenticates to the existing daemon and emits bounded status events to a local TypeScript frontend. The daemon remains the single authority for scheduling, mutations and aggregate success.

**Tech Stack:** The workspace's pinned supported Rust toolchain, Tauri 2, TypeScript, Vite, supported Node 24+, Vitest, Tauri mock IPC. Resolve compatible frontend/toolchain releases from official documentation before implementation.

**Spec:** [feature design](../specs/2026-10-28-tauri-application-design.md).

**Shared design:** [Cyberpunk identity, tokens and component rules](../../spec/design.md). The root is canonical; copy its values into the frontend token layer without creating an independent palette.

**Feature gate:** `file-management-mcp` DONE in [the root sequence](../../spec/plan.md). Native IPC, grants and history commands are delivered artifacts.

## Global Constraints

- Build local app assets; remote pages receive no native command access.
- All automated checks use an isolated daemon and disposable repositories. No live configuration or scheduling changes.
- UI close/quit must not stop the daemon. No direct Git, shell or filesystem plugin mutations.
- No commits without a separate explicit request. Resolve dependency APIs from official docs before implementation.
- Use locally bundled assets, the angular circuit **M** and squared wordmark. The generated concept is a visual reference; this feature produces vector masters and simplified monochrome template icons.
- Apply the root's semantic colors, typography, spacing and component rules. Verify text contrast at least 4.5:1, meaningful control/focus contrast at least 3:1, keyboard operation and reduced motion. Branding must not alter daemon status precedence or preview/apply authority.

## Review Focus

| Condition | Expected behavior | Owning test/unit |
|---|---|---|
| Dropped or reordered event | Discard stale events; refresh gaps before success | `status.test.ts` / 1 |
| Partial success or occupied repository lock | Show partial/skipped, never synchronized | `status.test.ts` / 1 |
| Settings changed after preview | Refuse stale apply and refresh | `targets.test.ts` / 2 |
| Pending rollover or stale recovery preview | Show exact preserved state; refresh read-only guidance | `history.test.ts` / 3 |
| UI quit, daemon restart or privacy refusal | Background work survives; reconnect state is honest | native smoke / 4 |

Design acceptance also covers brand accents accidentally implying success, faint neon text, hidden keyboard focus and circuit details disappearing at tray size; the named palette/label cases belong to unit 1 and rendered/native checks to unit 4.

## Requirements Trace

| Requirement | Units |
|---|---|
| R1 | tauri-application/1, tauri-application/4 |
| R2 | tauri-application/2 |
| R3 | tauri-application/3 |
| R4 | tauri-application/1, tauri-application/3, tauri-application/4 |
| R5 | tauri-application/1, tauri-application/4 |

### tauri-application/1 — Local shell and verified status

**Requirements:** R1, R4, R5. **Dependencies:** —.

**Files:** create desktop manifests/configuration/capability files, Rust `main.rs`, `client.rs`, `commands.rs`, `apps/desktop/src-tauri/tests/client_contract.rs`, frontend `main.ts`, `api.ts`, `store.ts`, `status.ts`, `tokens.css`, `style.css`, `tests/status.test.ts`, `tests/design.test.ts`; register workspace package.

**Interfaces:** implement `DaemonApi`, Tauri commands and `StatusStore` from [../specs/2026-10-28-tauri-application-design.md#technical-design](../specs/2026-10-28-tauri-application-design.md#technical-design), consuming delivered `meshed-protocol`/daemon types.

- [ ] Write `disconnect_clears_current_success`, `event_gap_requires_snapshot`, `snapshot_watermark_replays_event_before_subscribe`, `old_event_cannot_replace_new_status`, `partial_or_skipped_never_reports_synced`, `credential_never_reaches_webview`, and `remote_origin_has_no_native_capability` tests. Assert that subscribe forwards the snapshot sequence and an intervening event replaces cached success.
- [ ] Add `ordinary_and_status_text_meet_4_5_to_1`, `primary_button_text_meets_4_5_to_1` and `identifying_edges_and_focus_meet_3_to_1` in `tests/design.test.ts`; compute contrast from the actual consumed CSS custom properties and all used surface pairings. Extend status cases to assert explicit text/icon cues for every aggregate state and `brand_accent_cannot_mark_unavailable_as_synced`. Do not use token snapshots as a substitute for semantic assertions or rendered evidence.
- [ ] Run `npm --prefix apps/desktop test -- --run tests/status.test.ts tests/design.test.ts` and `cargo test -p meshed-desktop --test client_contract`; confirm failures for missing behavior.
- [ ] Implement the local shell, root token layer/shared components, authenticated IPC bridge and authoritative aggregate mapping. Use graphite surfaces, restrained neon accents and technical headings with readable body text; provide visible keyboard focus and reduced-motion styles. Lock dependencies and disable unnecessary capabilities.
- [ ] Run the same checks, `npm --prefix apps/desktop run typecheck`, and `npm --prefix apps/desktop run build`; require zero failures/errors, passing contrast/semantic cases and built local assets. Record the measured pairs; these tests do not complete native visual acceptance.

### tauri-application/2 — Enrollment and destination controls

**Requirements:** R2. **Dependencies:** tauri-application/1.

**Files:** create `src/repositories.ts`, `tests/targets.test.ts`; extend the local commands/view wiring.

**Interfaces:** implement `TargetEditor` preview/apply and daemon enrollment/pause/resume/sync command bindings. Consume daemon preview IDs and registry revisions; pass a caller-retained `IdempotencyKey` for each mutation through `DaemonApi.request` and the native `RequestV1` bridge.

- [ ] Write `stale_preview_cannot_apply`, `removal_preview_retains_remote_refs`, `one_destination_is_supported`, `failed_validation_shows_exact_target`, `unknown_apply_outcome_queries_operation`, `lost_reply_reuses_same_idempotency_key`, and `mutation_without_idempotency_key_refused` tests. Assert new transport request ID/same client-key-payload produces one side effect; retain the handle across reconnect and never auto-apply a new preview after stale state.
- [ ] Run `npm --prefix apps/desktop test -- --run tests/targets.test.ts`; confirm expected failures.
- [ ] Implement target/enrollment previews and apply flow, revision refresh, per-repository controls, private pending mutation handles and operation-ID/same-key outcome recovery using the shared cyberpunk components. Require the exact prior payload when recovering an unknown reply; preserve full validation errors and keyboard access.
- [ ] Run the same tests plus typecheck; require zero errors and exact command payload assertions against the delivered protocol.

### tauri-application/3 — History, recovery and client grants

**Requirements:** R3, R4. **Dependencies:** tauri-application/2.

**Files:** create `src/history.ts`, `src/grants.ts`, `tests/history.test.ts`, `tests/grants.test.ts`; extend view wiring.

**Interfaces:** consume delivered `CommandV1::History`, `HistoryPageV1`, `HistoryRecoveryPreviewV1`, status and `GrantCommand`; expose current-branch/range details and protected credential setup without rendering secrets. Daily-history owns read-only recovery inspection; this unit owns presentation, with no recovery apply command.

- [ ] Write `daily_and_checkpoint_history_are_distinct`, `blocked_rollover_preserves_branch_description`, `stale_recovery_preview_is_refreshed`, `revocation_updates_connected_client_state`, and `credential_output_path_not_token_is_displayed` tests.
- [ ] Run `npm --prefix apps/desktop test -- --run tests/history.test.ts tests/grants.test.ts`; confirm expected failures.
- [ ] Implement bounded history inspection, read-only recovery guidance/previews and grant controls using the shared panels, data typography and labeled status badges. Explicitly display why retention extends beyond 24 hours. Refresh stale guidance without issuing lock release, conflict resolution or a new recovery mutation.
- [ ] Run the same tests and typecheck; require zero failures and no direct file/Git command path in the native command allowlist.

### tauri-application/4 — Native menu bar lifecycle and acceptance

**Requirements:** R1, R4, R5. **Dependencies:** tauri-application/3.

**Files:** create Rust `tray.rs`, `Info.plist`, vector masters `apps/desktop/src/assets/{meshed-mark,meshed-wordmark}.svg`, monochrome template/native icon exports under `apps/desktop/src-tauri/icons/`, `apps/desktop/src-tauri/tests/tray_lifecycle.rs`, `docs/operators/desktop.md`; extend app configuration.

**Interfaces:** native tray uses daemon authoritative aggregate state and the same authenticated commands. Frontend quit has no daemon shutdown side effect.

- [ ] Write `tray_matches_daemon_aggregate`, `ui_quit_does_not_send_shutdown`, and `reconnect_resubscribes_after_snapshot` native/mock-runtime tests; require red before implementation.
- [ ] Redraw the selected circuit **M** and squared wordmark as vector masters, then produce a simplified monochrome tray mark and native app icon exports. Inspect optical balance and clear negative space at 16/18/22 logical pixels and 1×/2×; keep the concept PNG as reference only.
- [ ] Implement `TrayIconBuilder`, template icons, menu events, `LSUIElement`, close/hide and explicit UI-quit behavior.
- [ ] Run `npm --prefix apps/desktop test -- --run`, `npm --prefix apps/desktop run typecheck`, `npm --prefix apps/desktop run build`, and `cargo test -p meshed-desktop`; require zero failures.
- [ ] Build the local app with `npm --prefix apps/desktop run tauri -- build --no-bundle`. Mandatory macOS native acceptance: launch it against the disposable acceptance daemon and record menu bar light/dark appearance, vector/icon legibility, cyberpunk hierarchy, default/focused/partial/blocked/unavailable states, keyboard focus/order, control names, reduced motion, long-path/error wrapping, pause/resume, window-close/UI-quit daemon survival, daemon reconnect and permission denial. Record daemon PID/queue owner before and after closing/quitting; a user LaunchAgent owns production startup and the UI never owns daemon shutdown. Mock-runtime or contrast arithmetic alone cannot complete this acceptance step. Keep live installation and login activation for the ship gate.
