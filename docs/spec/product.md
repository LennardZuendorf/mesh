---
type: entrypoint
scope: product
children: []
updated: 2026-12-23
---

# Mesh — Product

Mesh backs up folders and Git repositories on one computer to one or more remote locations and gives people and agents access to the files, from the live folder or from a backup. Git provides history, comparison, merging and recovery behind a file interface. [Technical contracts](tech.md) describe implementation. [Design language](design.md) governs presentation. [Delivery state](plan.md) identifies what exists.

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

The operator approved this direction on 2026-12-23. It replaces the application direction of 2026-10-28. Each feature still needs a reviewed design, plan and approval before code.

### Folder backup

- **Enroll an ordinary folder.** The folder needs no Git repository and shows no Git files. The user needs no Git commands. Enrollment previews what will be backed up, what is excluded and who can read each destination.
- **Use one computer and any number of backups.** One backup is the primary. The others are copies. Any Git address can be a destination. A private GitHub repository is the default primary, never a requirement.
- **Save locally first.** An unreachable destination never prevents a local save and never delays delivery to another destination.
- **Report what is not backed up.** A file that a destination cannot accept stays in place, is named in the status and does not stop other files.
- **Restore.** Read, compare and restore an earlier version of a file or folder. Restoring creates a new version and leaves history intact.

### File access

- Offer the same complete set of file operations through the CLI, local MCP and remote MCP: browse, search, read, create, replace, edit in part, append, copy, move, delete, restore, compare versions and review conflicts.
- Each change applies in full or not at all. Results name the source that answered, the version and its age.
- Give each client explicit access per folder and per operation. New clients start with read access only. Revocation applies to the next request.

### Remote access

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

The application embraces a cyberpunk identity built around the selected angular circuit **M** and squared wordmark. The [design contract](design.md) owns shared visual rules; styling must preserve honest status, readable errors and explicit controls.

## Existing Git repositories

Existing repositories are first-class. File access and remote access must work for them as they do for plain folders. The repositories the operator already syncs, a notes vault and an agent workspace, are the first real targets.

- **Enroll in place.** The repository keeps its `.git`, branch, remotes, commit groups, hooks and signing. Enrollment moves its schedule from the running service to the daemon, one reviewed repository at a time, and can be reversed.
- **Keep accepting outside work.** Commits and merged pull requests on any configured remote are still brought in. One remote is chosen as the primary for remote access.
- **Keep the safety contract.** Every configured remote is fetched before Mesh saves, and a conflict stops for review, as today.
- **Opt in to automatic resolution.** The user can turn it on per repository. Without it, an edit from an outdated version is refused and offline changes are unavailable for that repository.

A repository that is not enrolled stays on the running service unchanged.

## Boundaries

- One computer owns each enrolled folder. Synchronizing a folder between several computers is outside the product direction.
- Backups hold file contents, names and the executable flag. Git does not record empty folders, timestamps, ownership or extended attributes. Enrollment states this.
- The primary backup and the remote access service can read the files they serve. Enrollment says so before the first upload.
- Remote access is off for a folder or repository until the user turns it on. Ignored files, such as local secrets, are never served.
- Files that exceed a destination's limits, such as large media, need a different destination or stay out of that backup.
- Mesh keeps the whole history of an enrolled folder. It never rewrites or expires it automatically.
- Daily summary history with checkpoint expiry, desktop editing controls and a web client are outside the current direction.

| Surface | Owns | Boundary |
|---|---|---|
| Sync engine | Existing repositories: saves, reconciliation and delivery | No arbitrary discovery; automatic conflict resolution only by opt-in |
| Folder backup | Enrolled folders: saves, conflict resolution, delivery and restore | Never discards a version; reports anything not backed up |
| CLI | All configuration and recovery commands | Previews a change before applying it |
| File access | Granted file operations with source and version | No shell and no access to Git data |
| Remote access | Sign-in, permissions and routing | Holds no only copy of a file |
| Menu bar and terminal UI | Read-only status | Never own scheduling or work in progress |

Product approval does not establish implementation or installation approval. Dated release records grant no authority for later operations. See [delivery gates](plan.md#verification-and-release-gates) and [operations](tech-operations.md).
