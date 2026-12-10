---
type: feature-design
feature: file-management-mcp
parent: ../../spec/product.md
updated: 2026-11-01
---

# Local file-management MCP — Design

**Plan:** [file-management-mcp implementation plan](../plans/2026-10-28-file-management-mcp.md).

## Product intent

**Parent:** [product.md](../../spec/product.md). **Architecture:** [#technical-design](#technical-design). **Plan:** [../plans/2026-10-28-file-management-mcp.md](../plans/2026-10-28-file-management-mcp.md).

Authorized local clients manage enrolled folders without creating another scheduler or bypassing repository exclusion.

## Scope

| Owns | Does not own |
|---|---|
| `crates/meshed-files/`, `crates/meshed-mcp/`, file/grant protocol extensions, daemon file dispatch | Git history algorithms, target activation, desktop layout |
| Root grants, bounded reads/writes, same-filesystem moves, recovery storage | Arbitrary commands, direct `.git` edits, cross-volume moves |

## Requirements

### Requirement: R1 — Authenticate and restrict clients

The service MUST derive grants from an authenticated client credential and MUST refuse operations outside the granted roots and operations. Revocation MUST affect existing sessions before their next operation.

#### Scenario: Forged grant

- **GIVEN** a client with read access to one root
- **WHEN** it requests a write or supplies an administrative role
- **THEN** the service refuses without changing any file or privilege.

### Requirement: R2 — Address files without escaping roots

The service MUST resolve descriptor-relative paths without following symlinks outside the root or opening Git administration data. It MUST preserve valid Unix filename bytes, including names that are not UTF-8.

#### Scenario: Component changes during access

- **GIVEN** a granted directory
- **WHEN** a path component is replaced with a symlink during an operation
- **THEN** no operation reaches the symlink target.

### Requirement: R3 — Bound reads and detect stale writes

The service MUST return byte content and revisions. Writes MUST require an expected revision or explicit create-only condition and MUST use atomic replacement for supported regular files.

Cooperating clients share one operation queue. An external writer outside that queue can race filesystem replacement; a detected late conflict MUST preserve both versions for explicit recovery and MUST NOT be reported as successful.

#### Scenario: Editor wins a race

- **GIVEN** revision A returned to a client
- **WHEN** another writer produces revision B before the write
- **THEN** the client receives a stale-revision error and B remains intact.

### Requirement: R4 — Preserve move and deletion recovery

Moves MUST stay within one root and filesystem and MUST require an absent destination. Deletion MUST be recoverable through a restore operation. Unsupported files, missing recovery storage, or incomplete copies MUST leave the original recoverable.

#### Scenario: Destination exists

- **GIVEN** two existing files
- **WHEN** a client moves one onto the other
- **THEN** both contents remain unchanged and the operation returns a conflict.

### Requirement: R5 — Share scheduling and protocol state

MCP adapters MUST forward operations to the existing daemon and MUST coordinate file writes with its repository queue. Stdout MUST contain only MCP messages. Disconnecting an adapter MUST NOT stop the daemon.

#### Scenario: Concurrent sync and file write

- **GIVEN** a repository sync holds its queue
- **WHEN** an authorized MCP write arrives
- **THEN** it runs after that operation and revalidates the expected file revision before writing.

## Acceptance

An official MCP client discovers the exact advertised tools, performs a read/write/move/trash/restore cycle in a disposable enrolled root, sees permission and stale-write failures, and requests synchronization through the same daemon used by native clients.

## Technical design

**Requirements:** [#product-intent](#product-intent). **Plan:** [../plans/2026-10-28-file-management-mcp.md](../plans/2026-10-28-file-management-mcp.md).

### Files

| Paths | Responsibility |
|---|---|
| `crates/meshed-files/src/{lib,roots,revision,read,write,moves,trash}.rs` | Bounded descriptor-based filesystem operations |
| `crates/meshed-files/src/platform/macos.rs` | Audited descriptor/rename/metadata boundary |
| `crates/meshed-protocol/src/{files,grants}.rs` | Typed commands, revisions, byte-preserving paths and grants |
| `crates/meshed-daemon/src/{files,grants}.rs` | Authenticated dispatch, root ownership, queue and revocation |
| `crates/meshed-mcp/src/{main,server,tools}.rs` | `rmcp` stdio service and typed daemon client |
| `docs/operators/mcp.md` | Credential/grant setup, client command and recovery instructions |

### Interfaces

Protocol additions use the established version-1 envelope. Unsupported command variants return a typed unsupported-command error; they do not silently reconnect or downgrade.

- `RootId`, `ClientId`, `Revision`, and `TrashId` are opaque typed strings.
- `RelativePath` has `Utf8 { path: String }` and `UnixBytes { base64: String }` variants. Parse to Unix `OsString` bytes; reject absolute paths, NUL, empty components, `.` and `..`. Display text never identifies a file.
- `FileRef { root: RootId, path: RelativePath }`. `FileCommand`: `ListRoots`, `List { root, path, cursor }`, `Read { root, path, expected_revision }`, `Write { root, path, condition, content_base64 }`, `Move { root, from, to, expected_revision }`, `Trash { root, path, expected_revision }`, and `Restore { trash_id, destination: FileRef }`.
- `WriteCondition` is `CreateOnly` or `Match(Revision)`; absence is invalid. Revisions cover content, mode, and descriptor identity sufficient to detect replacement. Never use modification time alone.
- The daemon owns `authorize_file(&ActorContext, &FileCommand) -> Result<AuthorizedFileScope, ApiErrorV1>`. Its opaque scope derives from current grants and is never deserialized from IPC.
- `meshed-files` owns `FileAccess`, constructed from authorized roots/operations. `FileService::execute(&self, access: &FileAccess, command: FileCommand) -> Result<FileResult, ApiErrorV1>` runs inside the owning repository queue for mutations. The files crate depends on protocol DTOs, never daemon-owned `ActorContext`; the daemon maps between those boundaries.
- `GrantCommand`: `RegisterClient { name, roots, operations }`, `RevokeClient { client_id }`, `ListClients`. Native admin sessions alone may call these commands.
- Add `CommandV1::Files(FileCommand)` and `CommandV1::Grants(GrantCommand)` with corresponding typed results; preserve envelope version 1 and explicit unsupported-command errors for older clients.
- `McpServer::new(client: DaemonClient) -> McpServer` exposes only registered client's permitted operations. Every daemon request rechecks active grants.
- Mutations reuse the shared envelope's authenticated client/key/payload idempotency contract. `request_id` correlates one response and cannot deduplicate mutations. Reconnecting with a new request ID and the same idempotency key/payload resumes or replays the original operation; conflicting payload returns `IdempotencyConflict` without another side effect. Recheck revocation before replaying a protected result. Never invent a new mutation key to resolve an unknown outcome; query its operation ID.

### Values and limitations

- Maximum decoded read/write content: 1 MiB per operation. Oversized files return a bounded error; chunked transfers are outside the first release.
- Maximum directory page: 250 entries. Return opaque continuation cursors bound to root, directory and revision; reject stale cursors.
- IPC frames: at most 2 MiB. Encode bytes as base64. Never interpolate filenames into a shell command or tool text.
- Grants identify enrolled roots plus `list`, `read`, `write`, `move`, `trash`, `restore`, `sync_status`, `sync_request`. Each operation requires its own grant; root listing reveals only granted roots.
- Client registration returns one generated secret through a protected output file, never argv/stdout/logs. Store only its hash in daemon auth state. MCP uses `meshed-mcp --credential-file <absolute-path>`; owner-only file contains client ID, token and daemon endpoint. The adapter cannot supply its own grants.
- This extends registry/auth metadata under daemon exclusion. Revocation increments the auth revision; cached actor grants cannot authorize later operations.

### Filesystem invariants

Open the canonical granted root once, verify its identity at dispatch, and resolve every component relative to owned descriptors using no-follow checks. Reject `.git` path components and any path resolving to a registered Git/common directory, including linked-worktree administration locations. Operate on regular files only for mutation; reject symlinks, special files and multiply linked files rather than claim atomic revision enforcement for unsupported cases.

Write through an exclusively created same-directory temporary file, preserve required mode/metadata, sync content, and recheck the target revision. Create-only uses no-replace rename. Replacement retains the displaced inode through an atomic exchange (`RENAME_SWAP` on supported macOS filesystems) and a durable intent/recovery record, rather than unlinking the previous file. Check the displaced revision before acknowledging success; preserve both versions and return an operation/recovery ID on a late conflict. A stale revision detected before exchange leaves the source path unchanged. An uncoordinated external writer racing the exchange may require explicit recovery; do not promise a filesystem compare-and-swap primitive that macOS does not provide. Never auto-restore over a further external edit. Interrupted or ambiguous preimages remain retained until reviewed recovery; no automatic preimage purge belongs to this feature.

Moves use descriptor-relative no-replace rename, with a small Apple-specific `renameatx_np` boundary if required. Plain overwriting rename is insufficient. Cross-root or cross-filesystem requests fail before moving content.

Recovery storage lives outside enrolled roots, per volume, in an owner-only service directory. Trash and restore stay on the same volume and granted root as the original entry; no cross-volume copy-and-delete fallback is allowed. Trash durably records intent, then atomically moves the actual source inode into an absent service-owned recovery name with no-replace rename. Keep that inode reachable so writers holding earlier file descriptors continue writing recoverable content. Validate the captured revision after the move; a late mismatch returns a conflict plus recovery ID, never success or an automatic restore over a new source file. Copy-then-unlink is prohibited. On restart reconcile intent, original and recovery identities and preserve ambiguous entries. Restore never overwrites an existing path. If safe same-volume recovery storage is unavailable, refuse deletion.

Add deterministic test hooks between descriptor acquisition, revision validation, exchange and acknowledgement. Assert exact source content for races caught before exchange and durable recoverability of every version in later races. Validate exchange/no-replace support on the enrolled volume before enabling mutation; refuse unsupported cases rather than falling back to an overwriting rename. Directory fsync and intent-record recovery must cover every interruption boundary.

### MCP tools

Expose `roots_list`, `files_list`, `files_read`, `files_write`, `files_move`, `files_trash`, `trash_restore`, `sync_status`, `sync_request`. Generate input schemas from typed `schemars` models through the official `rmcp` tool macros. Use its official stdio server/client transports for contract tests. Protocol errors expose stable codes and safe paths, with secrets excluded; logs go to stderr or the daemon logs.

### References

[Official Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk), [rmcp API](https://docs.rs/rmcp/latest/rmcp/), [Apple rename declarations](https://github.com/apple/darwin-xnu/blob/main/bsd/sys/stdio.h).
