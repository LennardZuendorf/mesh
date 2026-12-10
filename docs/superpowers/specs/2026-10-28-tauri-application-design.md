---
type: feature-design
feature: tauri-application
parent: ../../spec/product.md
updated: 2026-11-02
---

# Meshed desktop application — Design

**Plan:** [tauri-application implementation plan](../plans/2026-10-28-tauri-application.md).

## Product intent

**Parent:** [product.md](../../spec/product.md). **Design language:** [design.md](../../spec/design.md). **Architecture:** [#technical-design](#technical-design). **Plan:** [../plans/2026-10-28-tauri-application.md](../plans/2026-10-28-tauri-application.md).

The macOS menu bar application gives the operator verified synchronization state and a concrete way to configure destinations. Its cyberpunk presentation follows the shared design contract and selected angular circuit identity.

## Scope

| Owns | Does not own |
|---|---|
| `apps/desktop/`, native tray and thin daemon client, UI contract tests | Scheduling, Git mutations, filesystem operations outside the daemon |
| Status, history, destination previews, pause/resume, grant management | Independent policy copies or automatic installation/activation |

## Requirements

### Requirement: R1 — Show verified state

The menu bar and application MUST distinguish daemon unavailable, paused, pending, running, blocked, partial and synchronized states. The application MUST show checkpoint and daily publication separately for each destination, with verification times.

#### Scenario: One destination fails

- **GIVEN** one successful and one failed destination
- **WHEN** status updates arrive
- **THEN** neither tray nor window reports full synchronization.

### Requirement: R2 — Control repositories and destinations

The application MUST support enrollment preview, target-change preview/apply, pause/resume and sync requests through the daemon. A stale preview MUST be refused and refreshed before activation.

#### Scenario: Configuration changed after preview

- **GIVEN** preview revision A
- **WHEN** another native client applies revision B
- **THEN** applying A fails and displays the new configuration without overwriting it.

### Requirement: R3 — Inspect history and recovery

The application MUST distinguish daily commits from checkpoint refs and explain retention/blocked publication. Recovery actions MUST preview their effect; automatic conflict resolution is prohibited.

#### Scenario: Rollover blocked by edits

- **GIVEN** a changed source during rollover
- **WHEN** the daemon defers rollover
- **THEN** the application shows the preserved checkpoint branch and reason without offering a destructive shortcut.

### Requirement: R4 — Preserve worker lifecycle and authority

Closing the window or quitting the frontend MUST leave the daemon running. The application MUST authenticate native IPC, expose only its local commands to its own WebView, and support client-grant registration/revocation through the daemon.

#### Scenario: Daemon restart

- **GIVEN** a visible verified state
- **WHEN** the daemon disconnects
- **THEN** the frontend marks it unavailable and reconnects through a fresh status snapshot before presenting current success.

### Requirement: R5 — Apply the shared identity with readable, accessible controls

The desktop MUST use the root cyberpunk design language, including the angular circuit **M**, squared wordmark, graphite surfaces and restrained cyan/magenta accents. Operational state MUST retain readable text/icon cues, keyboard access, visible focus, sufficient contrast and reduced-motion behavior. Native menu bar icons MUST remain recognizable in monochrome and both macOS appearances.

#### Scenario: A paused or disconnected repository is visible

- **GIVEN** the operator uses the dark cyberpunk theme, keyboard navigation or reduced motion.
- **WHEN** the daemon reports paused or unavailable.
- **THEN** the UI shows the exact state with text and an icon, keeps the next action keyboard accessible, and never implies success through brand color or animation.

## Technical design

**Requirements:** [#product-intent](#product-intent). **Plan:** [../plans/2026-10-28-tauri-application.md](../plans/2026-10-28-tauri-application.md).

### Files and stack

- `apps/desktop/package.json`, `package-lock.json`, `vite.config.ts`, `tsconfig.json`: plain TypeScript/Vite frontend, Node 24, Tauri 2 API/CLI; no framework required for the first UI.
- `apps/desktop/src/{main,api,store,status,repositories,history,grants}.ts`, `tokens.css`, `style.css`: semantic views, shared design tokens and the single status model.
- `apps/desktop/src/assets/{meshed-mark,meshed-wordmark}.svg`: production vector masters based on the selected concept. Export optically simplified monochrome template icons and native app icons for `src-tauri/icons/`; do not ship the concept sheet as the icon.
- `apps/desktop/src-tauri/src/{main,client,commands,tray}.rs`: authenticated daemon client, bounded commands and menu bar integration.
- `apps/desktop/src-tauri/{Cargo.toml,tauri.conf.json,Info.plist,capabilities/main.json}`: macOS 13+ bundle `com.lennarddib.meshed`, `LSUIElement`, local WebView capability policy.
- `apps/desktop/tests/{status,design,targets,history,grants}.test.ts`, Rust client integration tests and `docs/operators/desktop.md`: contract, palette and operating evidence.

Register the Tauri Rust package in the existing Cargo workspace in this feature. Resolve compatible Tauri 2 and Vite package releases at implementation and preserve exact Cargo/npm lockfiles. Production content is bundled locally. Do not grant remote origins native commands or enable shell, unrestricted filesystem or process plugins.

Package scripts are `test` → `vitest`, `typecheck` → `tsc --noEmit`, `build` → `vite build`, and `tauri` → the Tauri CLI. Keep these names consistent with the plan's commands.

### Interfaces

- Rust Tauri commands: `daemon_request(request: RequestV1) -> Result<ResponseV1, UiError>` and `daemon_status() -> Result<StatusSnapshotV1, UiError>`. The authenticated client loads the native credential through owned descriptors; JavaScript never receives credential material.
- Frontend `DaemonApi.request(command: CommandV1, idempotencyKey?: IdempotencyKey): Promise<CommandResultV1>`, `DaemonApi.subscribe(afterSequence: number, listener: (event: StatusEventV1) => void): Promise<() => void>`. Read-only calls omit the key; every mutation requires a caller-retained key, forwarded unchanged in `RequestV1`. Acquire a snapshot first, then subscribe after its exact `sequence`; the shared daemon protocol replays intervening events before live delivery.
- `StatusStore.applySnapshot(snapshot: StatusSnapshotV1): void`, `applyEvent(event: StatusEventV1): void`, `disconnect(): void`; initialize from the snapshot watermark, reject stale sequence numbers, mark gaps/expired or future cursors unavailable, then request a fresh snapshot. Do not reuse synchronized state after a disconnect.
- `StatusSnapshotV1.aggregate` is computed by the daemon and consumed unchanged by tray and frontend. Neither client independently decides whether synchronization succeeded.
- `TargetEditor.preview(repoId, targets, revision)` and `apply(previewId, revision, idempotencyKey)` call daemon preview/apply. Before sending a mutation, the native bridge retains its client/key/canonical-payload handle in private local storage until the outcome is known. A new transport request ID never changes that handle. After a lost reply, query a known operation ID or resume the exact same key/payload to recover its recorded result; never create a new key or auto-apply a refreshed preview. Stale revision and idempotency conflicts require operator review. The retained handle contains no credential material.
- History consumes `CommandV1::History` and its bounded list/read-only recovery previews delivered by daily-history. Refresh a stale preview before displaying current guidance; the UI has no automatic recovery-apply, lock-release or conflict-resolution authority. Migration recovery remains part of reviewed cutover.

### Presentation contract

Apply [the root design tokens and component rules](../../spec/design.md) through locally bundled CSS and vector assets. The window uses graphite tonal layers, sparse electric cyan/magenta accents, angular framing, technical headings/identifiers and readable system-font body text. The root owns exact values; this feature must not fork the palette, add a remote font dependency or use fictional terminal copy.

Repository rows, target previews, history entries and grant controls use the shared panels, buttons and status badges. Reserve accent borders and clipped-corner details for framing; keep complete error text, long identifiers, focus outlines and hit areas usable. State colors decorate the daemon state already received; they never compute a second success policy. A proposed palette change must update the root tokens and contrast evidence together.

Create vector mark/wordmark masters and a simplified monochrome template mark. Inspect the symbol at 16, 18 and 22 logical pixels at 1×/2×, including both menu bar appearances. The screenshot-sized circuit details are a reference, not proof that every terminal or cutout survives at icon scale. Keep the full wordmark for larger surfaces and use only the mark in the tray.

The status window shows repository state, per-destination checkpoint/daily SHAs and verified timestamps, current operation and actionable error. History presents recent checkpoint ranges and published calendar days without pretending both live on `main`. Controls expose configuration previews, pause/resume and sync requests. A blocked Git operation offers inspection/recovery guidance and preserves the worktree.

The menu opens the status window and provides daemon-status/pause/resume actions. Closing the window hides it. “Quit Meshed UI” exits the frontend; a separate “Pause syncing” command changes daemon policy. A failed credential or socket handshake produces an actionable unavailable state.

No UI action executes Git directly. The daemon validates all enrollment, destination, grant and recovery requests, including values returned from previous previews. The frontend cannot assign itself actor grants.

### Testing and platform evidence

Use Vitest with Tauri `mockIPC` for frontend contract/state tests and native client tests against an isolated daemon endpoint. Tauri mock-runtime tests do not establish real tray or privacy behavior. Record a macOS smoke check for both menu-bar appearances, window-close/UI-quit behavior, daemon restart/reconnection, permission refusal, destination preview, partial status and grant revocation.

Add executable contrast checks for the actual custom properties consumed from `tokens.css`: ordinary body/data text, semantic status text and primary-button text must reach 4.5:1 against their used fills; identifying boundaries and solid focus indicators must reach 3:1 against adjacent surfaces. Token arithmetic is only palette evidence. Native acceptance must also inspect rendered keyboard focus/order, accessible control names and state labels, reduced-motion behavior, long-path/error wrapping, readable density and the vector/icon exports. Keep screenshots/evidence for default, focused, partial, blocked and unavailable states. No runtime success or visual acceptance is established by this documentation update.

Do not require a nonexistent macOS `tauri-driver` WebDriver path. A supported Tauri macOS E2E runner may be added after its dependency/runtime review; native smoke evidence remains mandatory for the first release. Packaging, signing/notarization, login activation and installed verification belong to reviewed cutover.

### References

[Tauri tray](https://v2.tauri.app/learn/system-tray/), [capabilities](https://v2.tauri.app/security/capabilities/), [mocking](https://v2.tauri.app/develop/tests/mocking/), [prerequisites](https://v2.tauri.app/start/prerequisites/), [Apple LSUIElement](https://developer.apple.com/documentation/bundleresources/information-property-list/lsuielement).
