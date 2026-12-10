---
type: feature-plan
feature: file-management-mcp
sibling: ../specs/2026-10-28-file-management-mcp-design.md
parent: ../../spec/plan.md
updated: 2026-11-01
---

# File-management MCP Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans for main-thread implementation; use superpowers:subagent-driven-development only if selected at the human gate. Steps use checkbox tracking. Independent review remains required.

**Goal:** Provide granted local file operations and synchronization requests over MCP through the existing daemon.

**Architecture:** A filesystem crate owns descriptor-based operations. Daemon dispatch authenticates clients and serializes mutations. A thin `rmcp` adapter forwards typed requests over local IPC.

**Tech Stack:** The workspace's pinned supported Rust toolchain, Tokio, serde, schemars, official `rmcp`, bounded Apple filesystem FFI. Resolve SDK/platform compatibility from official documentation before adding dependencies.

**Spec:** [feature design](../specs/2026-10-28-file-management-mcp-design.md).

**Feature gate:** `daily-history` DONE in [the root sequence](../../spec/plan.md). Upstream domain types and daemon IPC are delivered artifacts.

## Global Constraints

- All tests use disposable roots, repositories, credentials and a private daemon endpoint.
- No arbitrary commands, Git metadata writes, symlink traversal, overwrite moves or cross-volume moves.
- Use the exact limits and interfaces in [../specs/2026-10-28-file-management-mcp-design.md#technical-design](../specs/2026-10-28-file-management-mcp-design.md#technical-design). Never trust grants received as request data.
- No implementation before plan approval; no development commits without a separate explicit request.

## Review Focus

| Condition | Expected behavior | Owning test/unit |
|---|---|---|
| Revocation during a connected session | Next operation fails authorization | `client_revocation` / 1 |
| Non-UTF-8 name and component symlink swap | Correct byte identity; no escape | `path_boundaries` / 2 |
| External writer between revision check and replacement | Preserve external content or a recoverable conflicting version | `write_races` / 3 |
| Crash around moving the original inode into recovery | Original or durable recovery entry remains reachable | `trash_recovery` / 4 |
| Daemon disconnect during MCP mutation | No blind replay; query operation ID after reconnect | `mcp_protocol` / 5 |

## Requirements Trace

| Requirement | Units |
|---|---|
| R1 | file-management-mcp/1, file-management-mcp/5 |
| R2 | file-management-mcp/2, file-management-mcp/3 |
| R3 | file-management-mcp/3 |
| R4 | file-management-mcp/4 |
| R5 | file-management-mcp/1, file-management-mcp/5 |

### file-management-mcp/1 — Client grants and file command dispatch

**Requirements:** R1, R5. **Dependencies:** —.

**Files:** create protocol `files.rs`, `grants.rs`; daemon `files.rs`, `grants.rs`; `crates/meshed-daemon/tests/client_revocation.rs`; modify their module manifests and dispatch.

**Interfaces:** consume authenticated `ActorContext`, daemon queue and version-1 envelopes; produce `FileCommand`, `GrantCommand`, and file dispatch from [../specs/2026-10-28-file-management-mcp-design.md#technical-design](../specs/2026-10-28-file-management-mcp-design.md#technical-design).

- [ ] Write `scoped_client_cannot_escalate`, `revoked_session_fails_next_operation`, `same_idempotency_key_with_new_request_id_replays_grant_mutation`, and `idempotency_key_payload_conflict_preserves_grants` tests. Test `authorize_file` with a probe handler; actual successful file execution follows the files crate in the next unit. Assert one side effect across reconnect, revocation before protected-result replay, and no target bytes or grants change after refusals.
- [ ] Run `cargo test -p meshed-daemon --test client_revocation`; confirm missing file/grant behavior fails.
- [ ] Implement typed protocol additions, `authorize_file`, admin-only registration, protected credential output, revocation checks and shared client/key/payload mutation replay/recovery status. Request IDs only correlate frames. Unknown or not-yet-implemented file variants return explicit unsupported errors after authorization.
- [ ] Run the same test command; require all tests passed and zero failures.

### file-management-mcp/2 — Descriptor roots and bounded reads

**Requirements:** R2. **Dependencies:** file-management-mcp/1.

**Files:** create `meshed-files` manifest, `lib.rs`, `roots.rs`, `revision.rs`, `read.rs`, `platform/macos.rs`, tests `path_boundaries.rs`; add workspace member.

**Interfaces:** produce `FileService::execute`, byte-preserving `RelativePath` conversion and opaque content revisions; consume granted root descriptors.

- [ ] Write `non_utf8_and_newline_paths_round_trip`, `dot_segments_and_git_metadata_refused`, `component_swap_cannot_escape_root`, `large_read_is_bounded`, and `directory_cursor_rejects_changed_revision`. Assert outside sentinel files remain unchanged and directory pages contain at most 250 entries.
- [ ] Run `cargo test -p meshed-files --test path_boundaries`; confirm expected missing behavior fails.
- [ ] Implement root identity verification, no-follow traversal, regular-file reads, stable byte identities, 1 MiB read limits and directory cursors. Wire daemon-authorized scope into files-owned `FileAccess` and actual read/list handlers without a files-to-daemon dependency.
- [ ] Run the same tests; require all passed. Audit every `unsafe` operation in the platform boundary against descriptor ownership and lifetime.

### file-management-mcp/3 — Conditional writes

**Requirements:** R2, R3. **Dependencies:** file-management-mcp/2.

**Files:** create `write.rs`, `tests/write_races.rs`; extend daemon file dispatch.

**Interfaces:** implement `FileCommand::Write` with `CreateOnly` or `Match(Revision)` and `FileResult` containing the resulting revision.

- [ ] Write `stale_revision_preserves_editor_content`, `create_only_never_overwrites`, `temp_symlink_is_not_followed`, `external_replacement_during_commit_is_recoverable`, `mode_is_preserved`, and `unsupported_hardlink_or_special_file_refused`. Include a separate writer process paused at actual descriptor/check/exchange boundaries; assert source/preimage bytes, inode identities and conflict results across every interleaving.
- [ ] Run `cargo test -p meshed-files --test write_races`; confirm expected failures.
- [ ] Implement no-replace creation and atomic exchange for matched writes using descriptor-relative primitives, exclusive temporary files and durable preimage/intent records. Validate displaced revisions before success; report late conflicts with both versions retained. Refuse volumes without the required supported primitives.
- [ ] Run the same tests; require zero failures, no writes outside roots, and recovery evidence for each interruption point.

### file-management-mcp/4 — Moves, trash and restore

**Requirements:** R4. **Dependencies:** file-management-mcp/3.

**Files:** create `moves.rs`, `trash.rs`, `tests/trash_recovery.rs`; extend `platform/macos.rs` and dispatch.

**Interfaces:** implement `Move`, `Trash`, `Restore`; return `TrashId` and persisted recovery status without exposing another client's paths.

- [ ] Write `move_requires_absent_destination`, `cross_root_and_volume_move_refused_preserves_source`, `trash_restart_after_each_boundary`, `trash_open_descriptor_writer_remains_recoverable`, `trash_replacement_race_reports_captured_revision`, `restore_never_overwrites`, `missing_store_preserves_original`, and `foreign_trash_id_is_refused`. Assert refusal leaves exact source/destination inode identities and bytes unchanged, including cross-volume trash/restore requests. Use a separate writer process across the actual rename boundary to prove the original inode remains reachable.
- [ ] Run `cargo test -p meshed-files --test trash_recovery`; confirm failures before behavior exists.
- [ ] Implement no-replace rename into the same-volume recovery store, durable intent records and restart reconciliation; never copy then unlink. Validate the moved inode/revision, preserve late-conflicting content and return a recovery ID. Refuse unsupported operations before source removal.
- [ ] Run the same tests; require a readable original or durable recovery copy at every crash boundary and unchanged overwrite destinations.

### file-management-mcp/5 — Official MCP adapter and client acceptance

**Requirements:** R1, R5. **Dependencies:** file-management-mcp/4.

**Files:** create `meshed-mcp` manifest and `src/{main,server,tools}.rs`, `tests/mcp_protocol.rs`, `docs/operators/mcp.md`; add workspace member.

**Interfaces:** `McpServer::new(DaemonClient)`, exact nine tool names and generated parameter schemas from [../specs/2026-10-28-file-management-mcp-design.md#technical-design](../specs/2026-10-28-file-management-mcp-design.md#technical-design).

- [ ] Write official-client tests for tool discovery, the granted file lifecycle, stale writes, revoked grants, stdout framing, disconnect/reconnect, operation-ID recovery and `file_mutation_waits_for_sync_queue`. The queued file write must recheck its revision after synchronization. Confirm two adapters share one daemon and no extra scheduler starts.
- [ ] Run `cargo test -p meshed-mcp --test mcp_protocol`; confirm failures for missing adapter behavior.
- [ ] Implement `rmcp` stdio service and bounded typed forwarding; stderr-only adapter diagnostics. Document protected credential creation and revocation.
- [ ] Run `cargo test -p meshed-files -p meshed-mcp -p meshed-daemon`; require all tests passed. Run workspace formatting/lint checks from the root plan and record source permission/race limitations.
