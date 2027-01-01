---
type: tech-topic
parent: tech.md
scope: Data Mesh destinations and File Bridge
covers: destinations, branch ownership, gateway, routing, authorization, offline changes
updated: 2027-01-01
---

# Mesh — Data Mesh destinations and File Bridge

The [technical root](tech.md) defines the engine and daemon. Each Data Mesh source has its own history and destinations. File Bridge is the planned gateway that routes authorized File MCP requests to the live computer or the primary copy. Remote access stays off until explicitly enabled. [Conflict resolution](tech-conflicts.md) has its own contract.

## Contract

```mermaid
%%{init: {"theme":"base","flowchart":{"curve":"basis","subGraphTitleMargin":{"top":6,"bottom":14},"nodeSpacing":40,"rankSpacing":40,"padding":14},"themeVariables":{"fontSize":"14px","primaryColor":"#52525B","primaryTextColor":"#FAFAFA","primaryBorderColor":"#71717A","lineColor":"#71717A","textColor":"#FAFAFA","edgeLabelBackground":"transparent","clusterBkg":"transparent","clusterBorder":"#71717A","titleColor":"#71717A"},"themeCSS":".node rect{rx:14px;ry:14px}.cluster rect{rx:18px;ry:18px}.edgeLabel,.edgeLabel p,.edgeLabel span{color:#8B8B93;background:transparent}.edgeLabel rect,.labelBkg{background:transparent;fill:transparent}.edgeLabel foreignObject{translate:0 -11px}"}}%%
flowchart LR
    clients("Cloud and local MCP clients") -->|"HTTPS with OAuth"| gateway("File Bridge")
    daemon("Mac daemon") -->|"outbound connection"| gateway
    daemon <-->|"sync branch"| primary("Primary copy<br/>GitHub by default")
    daemon <-->|"sync branches"| backups("Additional copies")
    gateway -->|"read, later gateway branch"| primary
    classDef key fill:#E4E4E7,color:#18181B,stroke:#A1A1AA,stroke-width:2px
    class gateway key
```

### Destinations and branch ownership

Each source binds one approved repository and exact branch at each destination. Give each binding a stable ID, order and credential reference. Select one primary for File Bridge. All enabled destinations participate equally in synchronization. Reject duplicate claims within a local installation. Other clones may share these branches. An account edit requires a new preview before redirecting work.

Use the explicitly authorized [Mesh API identity](#isolated-github-identity) to create private empty GitHub repositories only after confirmation. Verify owner, immutable repository ID, approved audience and visibility before upload and on retry. Never adopt a collision, assume a lost response means failure or recreate missing storage. Existing endpoints require separate approval of their current histories and access. The existing wizard targets GitHub.com. The unified wizard also supports explicitly reviewed GitHub Enterprise Cloud tenants.

Keep secrets in a Mesh-specific secure store. Never copy a personal token, change the active account or fall back to another identity. Validate Git transport separately from API access. Missing, mismatched or revoked access blocks only affected operations. Preserve local history and pending deliveries, report the reason and allow independent retries.

| Branch | Writers | Present at |
|---|---|---|
| Configured sync branch | Mesh, other authorized Git clients and merged pull requests | Every enabled destination |
| Optional gateway branch | File Bridge after offline writes are approved | Primary only |

A Git client can clone, commit and push without the daemon. Mesh fetches the configured refs even when local files are unchanged. Reconcile validated descendants and compatible divergence in [binding order](tech.md#capture-and-delivery). Ignore other branches unless explicitly bound. Never force-push. The gateway branch remains separate and can only be integrated by the daemon.

Persist a trusted observation per binding and branch as soon as the incoming tip is fully validated. Pin its reachable history. Advance the observation only by validated ancestry, including on verified publication. Never roll it back to an older delivery receipt after a crash or a failed attempt.

A destination receipt records the source, target binding, commit, tree and verification time, and is established by reading the branch back. An acknowledged push alone is not verification.

Recheck the last trusted observation for each branch. Stop on an unexpected deletion, rewrite, unrelated history, changed identity or unauthorized gateway update. A concurrent ordinary push triggers a fresh fetch and reconciliation. Require the push transaction to use the exact inspected old tip. Consume initial creation consent durably before sending the request. If the result is uncertain and the ref is absent, pause for fresh inspection and explicit authorization. Never infer a failed creation from absence. An established ref that disappears remains blocked. Never resend a stale result to win a race.

### Isolated GitHub identity

Pin each profile to GitHub.com or an approved Enterprise Cloud tenant, owner ID, authorization method, credential references, durable account or installation IDs and an identity generation. Bind each repository ID and exact branch separately. Use the same policy for private creation, visibility and access checks, push, read-back, history and recovery. Confirm repository access before sending files. API success alone cannot establish Git access.

- A user-owned GitHub App uses repository-scoped installation tokens for HTTPS. Keep its private key in protected local storage. Never distribute a shared signing key.
- A dedicated GitHub CLI identity uses HTTPS with a private Mesh installation of `gh`, isolated configuration and protected credential storage. On macOS bundle the helper inside the [sandboxed transfer worker](tech.md#macos-isolation-boundary). Reject plaintext fallback. Pause a lost session and request reconnection.
- A dedicated SSH key uses a Mesh-controlled signer, pinned GitHub host verification and no ambient agent. Pair it with a separately identified Mesh API authorization. A key alone cannot create a repository or establish privacy. Prefer a repository deploy key when permitted. Explain the broader access of an account key and require explicit consent before using one.

Review web, API, HTTPS and SSH endpoints as a set for each host. Validate the authenticated principal, repository ID and exact branch on that host. Never retry a failed tenant connection against GitHub.com. Restrict each operation to the approved binding even if an account can reach more repositories.

Keep existing container grants identifiable and usable through their original supported path until a separately approved replacement or retirement. Never copy a token into the new login. Preview the replacement, confirm the principal and recheck each binding through Git before switching generations. If the old route is unavailable, retain the paused profile and its history. New macOS enrollment requires no container runtime.

Use trusted executables and explicit child environments. Never inherit a personal Git helper, URL rewrite, CLI token, SSH configuration or agent for any enrolled transfer. Keep all secrets out of registry, receipts, arguments, URLs, logs and exports. A locked store or revoked grant blocks affected transfers while local saves continue. Revalidate location and identity before retry. Require new consent for a changed principal, key or method and preserve the preceding evidence.

Do not infer branch authority from the name `refs/heads/mesh-device`. Preserve the exact existing ref and verified tip during a [reviewed upgrade](tech.md#source-enrollment). Offer a shared branch to ordinary clones and show how to check it out if it is not the remote default. Distinguish commit author, local signer and delivery identity. Standard Git routes use a dedicated SSH signer or scoped HTTPS helper with the same isolation.

### Existing repositories

[Existing repositories](tech.md#enrolled-repositories) and plain folders use the same synchronized refs, delivery proof and primary selection. Never infer a new destination or credential from local Git configuration. File Bridge writes only its gateway branch when offline changes and automatic resolution are authorized.

Backup reads use the configured branch on the primary. When remotes differ, the result reports the revision served and does not claim to include commits that exist only on another remote. The choice of primary is explicit, because the gateway needs a credential for it and serves its content to remote clients.

If the repository requires signed commits, the gateway signs with its own registered identity or offline changes stay unavailable. It never holds the user's signing key.

### Gateway

Run the gateway as a small container with the Rust core and the Git executable. Its file cache is disposable: a replacement instance rebuilds it from the primary. It keeps only small durable state for clients, permissions and revocation, and refuses requests when that state is unavailable. Allow one active instance per primary.

Its repository credential covers only the primaries of folders and repositories with remote access turned on. It is read-only until offline changes are enabled. It holds no credential for the computer and gains no administrative access to the daemon.

### Authorization

Expose MCP over HTTPS with OAuth. Pin the [official MCP transport and authorization requirements](https://modelcontextprotocol.io/specification/) in the feature design. Permissions name a client, folder and operation, and start read-only. Apply the same permission and path rules to the live folder and the backup. The daemon authorizes every forwarded request again. Revocation covers open sessions, backup reads and reconnects. Never expose a shell, Git data or the local control socket.

### File routing

The daemon opens an outbound connection to the gateway. The gateway chooses a source per request:

- **Live** when the daemon is connected and has integrated the gateway branch.
- **Backup** when the daemon is unavailable. Use the primary's synchronized branch unless the gateway branch holds approved changes it lacks. In that case serve the gateway revision and disclose divergence.

A denied operation, a missing live file or a failed sign-in never triggers a fallback. Clients can select a source explicitly. Every result names the source, revision and age. Paging and ranged reads stay on one revision. If the branches have diverged, say that changes unique to the synchronized branch are not included. If neither source is available, return unavailable.

If a change was sent to the live folder and the outcome is unknown, query the original operation after reconnecting. Never repeat it against the backup.

### Offline changes

A later feature accepts changes while the computer is unavailable.

1. Apply the change to the current backup revision under the live edit rules.
2. Commit it to the gateway branch with its operation identity in the commit, so a replacement gateway can find the outcome.
3. Push it to the primary. Report success only after the primary accepts it.
4. When the daemon reconnects, stop accepting offline changes, let the daemon integrate the gateway branch, and then return to live routing.

Both sides may change the same file while disconnected, because conflict resolution keeps both versions. No side needs exclusive write authority. A failed push reports failure and keeps no hidden pending change.

## File layout

| Place | Responsibility |
|---|---|
| Private service storage on the computer | Managed Git data, registry, operation records and recovery copies |
| Destination repositories | Shared sync branch at each destination and optional gateway branch on the primary |
| Gateway durable state | Clients, permissions and revocation |

Feature designs own interfaces and test files. Installation configuration and credentials stay outside enrolled folders and outside published source.

## Integration points

| Surface | Responsibility |
|---|---|
| Daemon | Enrollment, capture, integration, delivery and live file operations |
| Conflict engine | One implementation for reconnects and outdated live edits |
| Gateway | Sign-in, permissions, routing and backup reads |
| Status clients | Show each destination, remote access and age separately |
