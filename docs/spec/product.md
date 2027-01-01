---
type: entrypoint
scope: product
children: []
updated: 2027-01-01
---

# Mesh — Product

Mesh lets people keep files in their usual folders, sync changes in both directions with Git destinations they choose and control which tools can work with those files. Git provides history, comparison, merging and recovery behind a file interface. [Technical contracts](tech.md) describe implementation. [Design language](design.md) governs presentation. [Delivery state](plan.md) identifies what exists.

## Running service

The current product is the Rust `meshed` CLI with a per-user macOS schedule. The [Mac cutover record](../releases/2026-12-09-rust-cli.md) identifies the installation. It saves eligible local changes and reconciles one configured branch with exactly `origin` and `mirror`. Either destination may receive independent commits or merged PRs. A successful cycle incorporates both captured histories and publishes the same resulting commit to both destinations.

- **Preserve work.** Keep tracked source, ignored files, staged versions, unrelated staged groups, signing, hooks and credential policy intact. Reject ambiguous overlapping versions.
- **Fetch before saving.** Both fetches must succeed and pass validation before synchronization creates a local commit, merges or pushes. Other repositories may still run when one is blocked.
- **Reconcile both destinations.** Support fast-forwards, nonconflicting divergence and two-parent PR merges at either remote. Conflicts preserve files and Git operation state and block publication for that repository.
- **Protect private content.** Repository ignore policy controls eligible additions. Recovery must check relocated runtime, generated output and archive boundaries before synchronization resumes.
- **Recover partial delivery.** Failed pushes retain accepted commits. Later cycles fetch current tips and reconcile through normal history.
- **Report observed outcomes.** A skip, dry run, empty stderr, clean local tree or passing source test does not establish convergence. Operational recovery requires the installed version, a completed scheduler result and independently checked destination heads.

The CLI provides configuration checks, repository selection, local dry runs and scheduler rendering. The schedule attempts synchronization every 15 minutes while logged in and awake. Sleeping intervals are skipped. An occupied coordination lock produces a reported skip; age or an absent process does not authorize removal.

The replaced Node.js engine remains in source as the parity reference. The [parity checks](../operators/rust-parity.md) exercise the same scenarios against both engines. The [release gates](plan.md#verification-and-release-gates) control deployment.

## Direction

On 2027-01-01 the operator chose one synchronization domain for folders and existing repositories, with App Sandbox and bundled Git on macOS. This extends the bidirectional sync decision of 2026-12-28. Implementation, installation and live handoff require separate approvals.

People grant access to specific sources and destinations. A fresh Mac installation must work without developer tools, Docker, a virtual machine or a personal Git login. Mesh shows what it can access and how to withdraw permission. Losing access pauses the affected operation and preserves work for recovery.

### Data Mesh

A **Data Mesh** connects each selected folder to its history, Git destinations and authorized clients. Every enrolled source sends and receives changes. Backup and restore come from that shared history. The only storage difference is where the Git metadata lives.

For example, someone clones the GitHub repository behind a notes folder, edits a note and pushes it to the synchronized branch. Mesh brings the edit into the folder and sends the reconciled history to the other destinations. A local edit made while disconnected is preserved and reconciled too. The other person can use ordinary Git without installing Mesh.

#### Folder backup

1. **Choose a source.** Mesh uses the existing Git metadata at a repository root. For a plain folder it keeps Git metadata privately outside the folder. Both follow the same sync rules.
2. **Choose destinations.** Select one primary and any additional copies, their accounts and exact branches. Reuse an approved repository or create new private storage after confirmation. Support GitHub.com and explicitly reviewed GitHub Enterprise Cloud tenants.
3. **Review and enable sync.** Show the source, metadata location, incoming and outgoing changes, permissions, unknown access, exclusions and limits. Anyone allowed to push to a synchronized branch can change local files. Explain that changes and deletions can propagate to every copy. Review the history that will be shared.
4. **Follow progress.** Show locally saved work, incoming changes, conflicts, files held back and the last verified version at each destination. Explain how to reconnect an account without switching credentials.

Local saves remain available offline. Synchronization waits for the required inputs. A failure during delivery leaves successful copies intact. Restore a file or folder as a new version, preserving earlier history. A synchronized copy can receive deletions, so recovery depends on retained history.

Git collaboration needs no File Bridge. **File MCP** and **File Bridge** will add separately authorized access to files. Enabling sync grants no client or gateway permission.

### Isolated GitHub identity

The isolated sync release requires three choices per destination. Recommend a dedicated GitHub App for a visible bot. Also offer a private GitHub CLI installation and login managed by Mesh and a dedicated SSH key. Explain who can create storage, who sends files and who can read them. People can choose different identities for the primary and copies.

Unattended Git transfers must survive switching personal GitHub accounts, signing out of a personal CLI session and changing SSH agents, including 1Password and Bitwarden. Mesh must never borrow a personal credential or silently switch methods. Show which version Mesh saved, which identity delivered it and when each copy was verified. Reconnecting, rotating or revoking one identity must preserve history and pending work.

The same isolation applies to every enrolled source. Preserve existing local signing and hooks. The [running service](#running-service) keeps its existing credential policy until a separately reviewed handoff. Other Git hosts and live scheduler changes are outside this release gate.

### File access

**File MCP** gives authorized tools the same file operations as the CLI through the Model Context Protocol (MCP).

- Offer the same complete set of file operations through the CLI, local MCP and remote MCP: browse, search, read, create, replace, edit in part, append, copy, move, delete, restore, compare versions and review conflicts.
- Each change applies in full or not at all. Results name the source that answered, the version and its age.
- Give each client explicit access per folder and per operation. New clients start with read access only. Revocation applies to the next request.

### Remote access

**File Bridge** is the gateway for remote File MCP clients. Each folder requires separate permission for remote access.

- Cloud and local clients reach the files through a public MCP address that requires sign-in. The computer opens no inbound port.
- Use the live folder when the computer is reachable. Otherwise use the primary backup. A refused request never falls back to the other source.
- Offline access starts read-only. Offline changes follow as a later feature. They are accepted only once the primary backup holds them, and they reach the computer when it reconnects.

### Automatic conflict resolution

Every source stops on an unresolved conflict, preserving both versions. From the first release, the CLI lets the user inspect, resolve and resume without locating the Git directory. The later [automatic resolution feature](tech-conflicts.md) is opt-in for every source. When enabled it applies the following rules.
- Edits in different places are combined. Where the same lines changed, the computer's lines stay in place and the other complete version is saved beside the file as a conflict copy.
- An edit wins over a deletion. An unusually large remote deletion waits for approval.
- Every decision can be listed, compared and undone. An agent may propose a better merge afterward. AI takes no part in synchronization.

### Local control

- One CLI configures everything: folders, destinations, access, pause and resume, status, history, restore and conflicts.
- The macOS menu bar and a small terminal UI show the state of each folder and destination. They are read-only. Closing them leaves sync running.

Mesh’s blue three-node app icon follows the same macOS icon system as Proxy. The [design contract](design.md#identity) describes the icon and the monochrome menu bar states. Keep status accurate, errors readable and controls explicit.

## Existing Git repositories

An existing repository keeps its Git directory, branch, approved remotes, groups, hooks and signing. Mesh preserves staged work and ignored files. A plain folder uses the same engine with an external Git directory. Both accept ordinary commits and merged pull requests on every configured branch. Both use the same conflict, restore and file access rules.

The notes vault and agent workspace stay on the running schedule until their individual, reversible handoffs. Existing file backups require a reviewed upgrade before Mesh can apply incoming changes. Never silently replace a separate backup history with a repository’s own history.

## Boundaries

- One local writer owns each working folder. Other people and devices can contribute through independent Git clones. Mesh does not coordinate multiple writers on the same local files or require a global device lock.
- Backups hold file contents, names and the executable flag. Git does not record empty folders, timestamps, ownership or extended attributes. Enrollment states this.
- The primary backup and the remote access service can read the files they serve. Enrollment says so before the first upload.
- Remote access is off for a folder or repository until the user turns it on. Ignored files, such as local secrets, are never served.
- Files that exceed a destination's limits, such as large media, need a different destination or stay out of that backup.
- Preserve the complete synchronized history. Mesh never rewrites or expires it automatically.
- Daily summary history with checkpoint expiry, desktop editing controls and a web client are outside the current direction.

| Surface | Owns | Boundary |
|---|---|---|
| Data Mesh core | One bidirectional sync engine, history, conflict decisions, delivery evidence and restore rules | Only approved sources, branches and identities |
| Daemon | Local ownership, scheduling, persistence and execution | One writer per local root and Git common directory |
| CLI | All configuration and recovery commands | Previews a change before applying it |
| File MCP | Granted file operations with source and version | No shell and no access to Git data |
| File Bridge | Sign-in, permissions and routing | Holds no only copy of a file |
| Menu bar and terminal UI | Read-only status | Never own scheduling or work in progress |

Product approval does not establish implementation or installation approval. Dated release records grant no authority for later operations. See [delivery gates](plan.md#verification-and-release-gates) and [operations](tech-operations.md).
