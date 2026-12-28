---
type: tech-topic
parent: tech.md
scope: Data Mesh destinations and File Bridge
covers: destinations, branch ownership, gateway, routing, authorization, offline changes
updated: 2026-12-28
---

# Mesh — Data Mesh destinations and File Bridge

The [technical root](tech.md) defines the engine and daemon. Each Data Mesh source has its own history and destinations. File Bridge is the planned gateway that routes authorized File MCP requests to the live computer or the primary copy. Remote access stays off until explicitly enabled. [Conflict resolution](tech-conflicts.md) has its own contract.

## Contract

```mermaid
%%{init: {"theme":"base","flowchart":{"curve":"basis","subGraphTitleMargin":{"top":6,"bottom":14},"nodeSpacing":40,"rankSpacing":40,"padding":14},"themeVariables":{"fontSize":"14px","primaryColor":"#52525B","primaryTextColor":"#FAFAFA","primaryBorderColor":"#71717A","lineColor":"#71717A","textColor":"#FAFAFA","edgeLabelBackground":"transparent","clusterBkg":"transparent","clusterBorder":"#71717A","titleColor":"#71717A"},"themeCSS":".node rect{rx:14px;ry:14px}.cluster rect{rx:18px;ry:18px}.edgeLabel,.edgeLabel p,.edgeLabel span{color:#8B8B93;background:transparent}.edgeLabel rect,.labelBkg{background:transparent;fill:transparent}.edgeLabel foreignObject{translate:0 -11px}"}}%%
flowchart LR
    clients("Cloud and local MCP clients") -->|"HTTPS with OAuth"| gateway("File Bridge")
    daemon("Mac daemon") -->|"outbound connection"| gateway
    daemon -->|"device branch"| primary("Primary copy<br/>GitHub by default")
    daemon -->|"device branch"| backups("Additional copies")
    gateway -->|"read, later gateway branch"| primary
    classDef key fill:#E4E4E7,color:#18181B,stroke:#A1A1AA,stroke-width:2px
    class gateway key
```

### Destinations and branch ownership

A reusable destination names a host, owner or namespace and account or credential reference. Each file backup binds one independent Git repository per source and location. Assign exactly one primary per source. Keep stable source and target identities across renames. Never share a backing repository between sources or redirect existing backups after an account edit without a new preview.

After confirmation, Mesh uses [`gh api`](https://cli.github.com/manual/gh_api) with the explicitly authorized [Mesh API identity](#isolated-github-identity) to [create a repository](https://docs.github.com/en/rest/repos/repos) for each new GitHub binding. Request private, empty storage. Verify the selected account and owner, repository identity and private visibility before upload. A collision or uncertain create result never permits adopting storage by name. The first setup wizard targets GitHub.com only.

Keep secrets in a Mesh-specific secure store. Never copy a personal token, change the active account or fall back to another identity. Validate Git transport separately from API access. Missing, mismatched or revoked access blocks only affected operations. Preserve local history and pending deliveries, report the reason and allow independent retries.

| Branch | Only writer | Present at |
|---|---|---|
| Device branch | The daemon on the computer | Every destination |
| Gateway branch | The gateway | The primary only |

Each writer fast-forwards its own branch and never writes the other's. Mesh never force-pushes. This leaves two histories to reconcile, whatever the number of backups. The daemon is the only side that merges them.

A destination receipt records the source, target binding, commit, tree and verification time, and is established by reading the branch back. An acknowledged push alone is not verification.

Enforce branch ownership in Mesh. Repository credentials generally cover every branch, and hosted branch rules depend on the account plan. Use a hosted rule as an additional safeguard where available. An unexpected commit on either branch blocks delivery there and is reported.

### Isolated GitHub identity

Pin each profile to github.com, owner ID, authorization method, credential references, durable account or installation IDs and an identity generation. Bind each repository ID and exact branch separately. Use the same policy for private creation, visibility and access checks, push, read-back, history and recovery. Confirm repository access before sending files. API success alone cannot establish Git access.

- A user-owned GitHub App uses repository-scoped installation tokens for HTTPS. Keep its private key in protected local storage. Never distribute a shared signing key.
- A GitHub CLI identity uses an independent authorization for Mesh and HTTPS. Never read or change the personal CLI session. A separate configuration directory alone cannot establish isolation.
- A dedicated SSH key uses a Mesh-controlled signer, pinned GitHub host verification and no ambient agent. Pair it with a separately identified Mesh API authorization. A key alone cannot create a repository or establish privacy.

Use trusted executables and explicit child environments. Never inherit a personal Git helper, URL rewrite, CLI token, SSH configuration or agent for backup transport. Keep all secrets out of registry, receipts, arguments, URLs, logs and exports. A locked store or revoked grant blocks affected transfers while local saves continue. Revalidate location and identity before retry. Require new consent for a changed principal, key or method and preserve the preceding evidence.

The device branch is `refs/heads/mesh-device` in each independent backup repository. Label new local file snapshots as Mesh work. Record the authenticated delivery identity per binding, separately from commit authorship and signature verification. Preserve developer history and the [version 1 signing contract](tech.md#configuration-and-identity--r1).

### Existing repositories

A repository explicitly enrolled for [two-way sync](tech.md#enrolled-repositories) uses its configured remotes as destinations. File backup of a repository uses the independent storage above. Its configured branch takes the place of the device branch, with one difference: other people and merged pull requests may also advance it, on any remote. The daemon reconciles those commits; they do not block delivery. The gateway still writes only its own branch, on the primary, and only when automatic resolution is on.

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
- **Backup** when the daemon is unavailable. Read the gateway branch if it holds changes the device branch lacks. Otherwise read the device branch.

A denied operation, a missing live file or a failed sign-in never triggers a fallback. Clients can select a source explicitly. Every result names the source, revision and age. Paging and ranged reads stay on one revision. If the branches have diverged, say that newer changes from the computer are not included. If neither source is available, return unavailable.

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
| Destination repositories | Device branch, and the gateway branch on the primary |
| Gateway durable state | Clients, permissions and revocation |

Feature designs own interfaces and test files. Installation configuration and credentials stay outside enrolled folders and outside published source.

## Integration points

| Surface | Responsibility |
|---|---|
| Daemon | Enrollment, capture, integration, delivery and live file operations |
| Conflict engine | One implementation for reconnects and outdated live edits |
| Gateway | Sign-in, permissions, routing and backup reads |
| Status clients | Show each destination, remote access and age separately |
