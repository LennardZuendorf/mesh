---
type: tech-topic
parent: tech.md
scope: cloud and remote access
covers: enrollment, Git snapshot delivery, remote routing, authorization, status
updated: 2026-11-22
---

# Meshed — Cloud sync and remote access

The [technical root](tech.md) defines the installed engine and Git safety rules. This topic specifies the planned boundary shared by sync, storage, file access and status clients. The proposed first release uses a self-hosted service and read-only offline fallback. The target supports committed cloud writes when the device is offline.

## Contract

```mermaid
flowchart LR
  C[Remote CLI and MCP] --> G[Authenticated gateway]
  D[Local Rust writer] -->|Outbound connection| G
  D -->|Verified Git snapshots| S[Private cloud Git store]
  G -->|Offline reads| S
  D -->|When enabled| H[GitHub destination]
  T[TUI and menu bar] -->|Local status| D
```

### Enrollment

The daemon owns a canonical root ID, writer identity, target configuration and serialized operation queue. Enrollment starts paused and previews the exact folder or Git root, eligible paths, history export, targets and permissions. The proposed plain-folder design keeps Meshed-managed Git metadata outside the user's files. For an existing repository, preserve its branch refs, index contents, hooks and signing. Preview the planned switch of the working folder to a checkpoint branch and make that switch during the reviewed mode change. Refuse to silently adopt a parent repository or publish pre-existing history. Keep the version 1 engine contract until the mode change.

### Synchronization and publication

Watch for eligible file changes while the device is awake. Coalesce notifications, rescan on startup, wake or a missed watcher event, and retry without parallel writers. Report pending work until a capture is delivered. The history feature owns 15-minute checkpoints and publication to a separate daily branch. Continuous sync integrates those capabilities with the cloud store. Faster capture timing and offline checkpoint creation require reviewed changes to the history and fetch contracts.

The private Git store is required in cloud mode. An absent or explicitly disabled GitHub target has no role in the cycle. Once enabled in the first slice, GitHub is a required destination. Fetch and validate every configured reconciliation destination before committing or integrating. Do not lower the barrier during an outage. Retain completed commits and retry normal fast-forward delivery after partial failure. Cleanup remains off until the existing retention and verified coverage gates apply.

The cloud store isolates roots and accepts revisions from the authorized writer only. Validate object completeness and expected ref identity before making a snapshot available. An acknowledgment binds the root, commit, tree, capture time and verification time to durable state that can be inspected after restart. Storage does not assign checkpoint or daily coverage. The writer supplies that meaning. A partial or failed upload leaves the prior verified snapshot readable. The daily branch and optional GitHub target are separate delivery evidence.

### File routing

The gateway authenticates users and devices over protected transport and checks the same root, path and operation grants for both sources. The daemon connects outbound and authorizes a scoped remote actor for each request. Gateway authentication grants no local administrator privileges. No remote request receives an arbitrary shell, Git metadata, or direct access to the local control socket. Revocation covers live forwarding, cloud reads and reconnects. Use a versioned authenticated network interface. Pin the [official MCP transport and authorization requirements](https://modelcontextprotocol.io/specification/) in the remote implementation design.

For granted reads, `auto` prefers a reachable device and uses the last verified cloud snapshot only when the device is unavailable. A denied operation, absent live path, stale revision or unauthorized login never triggers fallback. Both sources enforce byte-preserving path validation, read bounds, and symlink and Git metadata restrictions. Expose explicit live and cloud selection. Return source, root, revision and freshness. Bind cloud pagination and streaming to one immutable snapshot. If no verified snapshot exists, return an unavailable result.

In the first release, creates, updates, moves and recoverable deletes run on the live daemon under shared exclusion and revision checks. If offline, report that writes are unavailable. If the result is unknown after dispatch, retain the authenticated client, idempotency key and payload and query the original operation after reconnecting.

### Committed cloud writes

The future file API keeps source selection behind one CLI and MCP contract. Each read returns a coherent revision. Each supported mutation has one atomic publication point and uses an expected revision or a create-if-absent precondition. A successful cloud mutation returns a durable revision that can be compared and restored. Device and optional GitHub delivery can still be pending. Restore creates a new revision and checks for intervening changes.

Before cloud writes ship, establish one effective authority per root and show that an unreachable device cannot lead Meshed to acknowledge two conflicting writes. Choose the best authorized revision for reads, including while the device reconnects with an older copy. If no source can prove write authority, report unavailable. A lost response keeps the original operation identity. Discover its outcome before any attempt to send the operation to a different source.

Reconnect reconciles against the shared base, preserves independent device edits and reports overlaps for review. Apply the same grants and path rules on both sources. GitHub remains optional for the file API. Review GitHub delivery separately from commit acknowledgment before changing any existing fetch or publication gates.

### Status and release

Publish a shared status snapshot with a sequence watermark so clients can detect a gap and resubscribe. Report local connectivity and pending changes, cloud revision and freshness, and GitHub delivery independently. Disabled, partial, offline and stale are observable states. Confirmed delivery requires every enabled destination. Ship under the [release contract](tech-release.md) with a disconnected-device rehearsal and grant checks on both read paths.

## File layout

- [Existing Rust engine and CLI](tech.md#implemented-surfaces) provide Git operations and the first client entry.
- Installation configuration, credentials and local writer state stay outside synced folders. The cloud service separates the Git objects and snapshot receipts of each root from gateway credentials.
- Keep feature interfaces and test files in reviewed feature designs and implementation plans. The [delivery plan](plan.md#feature-sequence) identifies the producer for each interface.

## Integration points

| Surface | Responsibility |
|---|---|
| Registry and daemon | Enrollment, grants, serialized operation queue and observed status |
| Git store and sync | Verified cloud revision, capture, retries and delivery evidence |
| MCP and CLI | Shared routing, access checks and result provenance |
| TUI and menu bar | Read the same daemon status and show pending and failed delivery |
