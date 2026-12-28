---
type: entrypoint
scope: product
children: []
updated: 2026-12-28
---

# Mesh — Product

Mesh lets people keep files in their usual folders, save versions at destinations they choose and control which tools can work with those files. Git provides history, comparison, merging and recovery behind a file interface. [Technical contracts](tech.md) describe implementation. [Design language](design.md) governs presentation. [Delivery state](plan.md) identifies what exists.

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

The operator approved the product direction on 2026-12-23 and destination setup and file backup on 2026-12-25. Each feature still needs a reviewed design, plan and approval before code.

### Data Mesh

A **Data Mesh** connects the folders and repositories a person selects, their version history, the destinations holding copies and the clients granted access. The files stay where they are. A person can save a project today and later let a tool search that same project without setting it up a second time.

The first release covers local history, verified backups and restore. **File MCP** will expose file operations to authorized tools. **File Bridge** will connect remote clients to the live computer or the primary copy. Adding a source never grants a client access, enables remote access or turns on two-way sync.

#### Folder backup

1. **Set up a destination once.** Name the destination and choose its backup identity in the setup wizard. The first release targets private repositories on GitHub.com. The new wizard covers GitHub only.
2. **Choose a folder or repository.** Back up files by default. Mesh keeps its history and metadata outside the source. Ordinary folders need no Git setup. A repository contributes its eligible working files and keeps its own Git setup and history untouched.
3. **Choose one primary and any copies.** Reuse the same destination across independent sources. Each has separate storage, history, status and restore points at each location.
4. **Review and enable.** Show the source, mode, exact locations, accounts, visibility, who can read the files, exclusions and backup limits. Identify unknown permissions. Only after confirmation does Mesh automatically create a separate private GitHub repository for each new source at each selected GitHub location. No Git commands are required.

- **Handle lost access.** Name the affected backup and explain how to reconnect the selected account. Never silently change accounts or locations.
- **Save locally first.** An unreachable destination never prevents a local save and never delays delivery to another destination.
- **Report what is not backed up.** A file that a destination cannot accept stays in place, is named in the status and does not stop other files.
- **Restore.** Read, compare and restore an earlier version of a file or folder. Restoring creates a new version and leaves history intact.

### Isolated GitHub identity

The first Data Mesh release cannot ship until the wizard supports three choices for each destination. Recommend a dedicated GitHub App for a visible bot. Also offer a GitHub CLI account authorized separately for Mesh and a dedicated SSH key. Explain who can create storage, who sends files and who can read them. People can choose different identities for the primary and copies.

Unattended backups must survive switching personal GitHub accounts, signing out of a personal CLI session and changing SSH agents, including 1Password and Bitwarden. Mesh must never borrow a personal credential or silently switch methods. Show which version Mesh saved, which identity delivered it and when each copy was verified. Reconnecting, rotating or revoking one identity must preserve history and independent backups.

This requirement covers file backup of ordinary folders and repository working files. The [existing repository](#existing-git-repositories) workflow keeps its signing and credential policy until a separately reviewed migration. Other hosts and changes to the running scheduler are outside this release.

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

- Mesh resolves conflicts in enrolled folders without waiting for the user, and **never discards a version**. The [resolution contract](tech-conflicts.md) defines each case. For [existing Git repositories](#existing-git-repositories) the user turns this on.
- Edits in different places are combined. Where the same lines changed, the computer's lines stay in place and the other complete version is saved beside the file as a conflict copy.
- An edit wins over a deletion. An unusually large remote deletion waits for approval.
- Every decision can be listed, compared and undone. An agent may propose a better merge afterward. AI takes no part in synchronization.

### Local control

- One CLI configures everything: folders, destinations, access, pause and resume, status, history, restore and conflicts.
- The macOS menu bar and a small terminal UI show the state of each folder and destination. They are read-only. Closing them leaves backup running.

Mesh’s blue three-node app icon follows the same macOS icon system as Proxy. The [design contract](design.md#identity) describes the icon and the monochrome menu bar states. Keep status accurate, errors readable and controls explicit.

## Existing Git repositories

Choosing **Back up files** never enrolls a repository for two-way sync. It includes eligible uncommitted files, excludes Git metadata and never fetches from or pushes to the repository's own remotes. A file restore is an explicit user action. A source already managed by another writer requires a reviewed handoff.

**Two-way Git sync** is a separate, explicit choice for an existing repository. File access and remote access must work for them as they do for plain folders. The repositories the operator already syncs, a notes vault and an agent workspace, are the first real targets.

- **Enroll in place.** The repository keeps its `.git`, branch, remotes, commit groups, hooks and signing. Enrollment moves its schedule from the running service to the daemon, one reviewed repository at a time, and can be reversed.
- **Keep accepting outside work.** Commits and merged pull requests on any configured remote are still brought in. One remote is chosen as the primary for remote access.
- **Keep the safety contract.** Every configured remote is fetched before Mesh saves, and a conflict stops for review, as today.
- **Opt in to automatic resolution.** The user can turn it on per repository. Without it, an edit from an outdated version is refused and offline changes are unavailable for that repository.

A repository on the running service stays there until its approved handoff.

## Boundaries

- One computer owns each enrolled folder. Synchronizing a folder between several computers is outside the product direction.
- Backups hold file contents, names and the executable flag. Git does not record empty folders, timestamps, ownership or extended attributes. Enrollment states this.
- The primary backup and the remote access service can read the files they serve. Enrollment says so before the first upload.
- Remote access is off for a folder or repository until the user turns it on. Ignored files, such as local secrets, are never served.
- Files that exceed a destination's limits, such as large media, need a different destination or stay out of that backup.
- Mesh keeps the whole history of each file backup. It never rewrites or expires it automatically.
- Daily summary history with checkpoint expiry, desktop editing controls and a web client are outside the current direction.

| Surface | Owns | Boundary |
|---|---|---|
| Sync engine | Existing repositories: saves, reconciliation and delivery | No arbitrary discovery; automatic conflict resolution only by opt-in |
| Data Mesh | Enrolled sources, file history, conflict resolution, delivery and restore | Keeps every version and reports files missing from a backup |
| CLI | All configuration and recovery commands | Previews a change before applying it |
| File MCP | Granted file operations with source and version | No shell and no access to Git data |
| File Bridge | Sign-in, permissions and routing | Holds no only copy of a file |
| Menu bar and terminal UI | Read-only status | Never own scheduling or work in progress |

Product approval does not establish implementation or installation approval. Dated release records grant no authority for later operations. See [delivery gates](plan.md#verification-and-release-gates) and [operations](tech-operations.md).
