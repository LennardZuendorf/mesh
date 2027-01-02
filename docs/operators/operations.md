# Operating Repo Sync

The [development installer](install.md) leaves version 1 jobs in place. If it reports an existing owner, inspect the active executable and follow the handoff procedure below. Installing agent instructions grants no authority to migrate a writer.

## Build and install on macOS

For a terminal install, use the [CLI installation guide](../../README.md#install).
The steps here install a standalone copy for the version 1 LaunchAgent.
Check the loaded job and its `ProgramArguments` before changing any binary.
The LaunchAgent renderer resolves symlinks. A job rendered from Homebrew
can point into a versioned Cellar directory that disappears during cleanup.

```sh
command -v meshed
launchctl print "gui/$(id -u)/com.lennarddib.repo-sync"
plutil -p "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
```

Compare the loaded executable with the saved job and your shell. If the
job uses a versioned Homebrew path, preserve the old keg through handoff
and re-render the job from the new executable before reloading it.

From the reviewed checkout run `cargo build --release --locked -p meshed-cli -p meshed-daemon`. The default output is `target/release/meshed`. Record its SHA-256 with `shasum -a 256` and inspect the signature with `codesign -dv --verbose=2 target/release/meshed`. The recorded arm64 build was ad-hoc signed. Apply any distribution signing policy before recording the final hash.

For a new installation with no active writer, run:

```sh
install -d -m 700 "$HOME/.local/share/repo-sync"
install -m 700 target/release/meshed "$HOME/.local/share/repo-sync/meshed"
shasum -a 256 "$HOME/.local/share/repo-sync/meshed"
```

## Upgrade an existing writer

First record the installed version, hash, configuration, executable paths and
last completed result. Review the replacement and rollback plan before cutover.
Verify every configured branch through its actual Git transport, including the
scheduled signing identity and agent socket. Stop on failed access or unresolved
work. Preserve the existing schedule, credentials, state, logs and target paths.
A package reinstall does not authorize a scheduler change.

If you also run the [folder daemon](folder-backup.md#start-a-local-daemon),
use the existing version 1 configuration with `--v1-config`. Keep source
roots separate and preserve the private runtime and state directories.
Do not repeat `--init`, enable incoming writes or transfer ownership during
an upgrade. See [repository handoff](../spec/tech-release.md#repository-handoff)
before moving an existing repository between writers.

For an existing writer, acquire runner exclusion, confirm the prior writer exited and resolve any retained repository lock before replacing anything. Keep private verified backups of the executable, configuration, hooks and plist. Under exclusion, install to a temporary sibling, verify its hash and rename it over the destination. For a Node migration, render the plist with the installed Rust executable, preserve the existing paths, socket, label and interval, and hand off to a single scheduler. Version 1 configuration needs no schema conversion. Release the owned exclusion and verify the next scheduled exit and each live destination head before retiring the old writer. For rollback, recheck local edits, branches, remote advances and artifact identities, then restore the verified executable and matching scheduler definition under exclusion. [Release procedure](../spec/tech-release.md) · [Mac installation record](../releases/2026-12-09-rust-cli.md)

### Switch between managed folder packages

The development installer can switch a receipt-owned `mesh.backup.local` login definition between two signed, side-by-side Mesh versions in a common installation directory. The candidate must sit inside a version directory matching its bundle version. An existing bundle at the standard app path can stay there for rollback. Both builds must use the same major and minor release numbers and support managed handoff. Invoke the candidate's absolute CLI and choose **upgrade** when the wizard offers the managed handoff.

Review both executable paths and each owned launcher and skill path. Approval stops the exact managed registration if it is loaded, waits for runtime and runner exclusion, then switches the definition and its reviewed bindings. Enrolled sources, operation receipts and pending folder work stay in the same private state. Approval enables the replacement at the next login. Immediate startup has its own confirmation.

Keep both packages available. Rerun the installed package's absolute CLI and choose **rollback** for a separate review. An interrupted handoff resumes against the saved definition and original package pins. If runner exclusion is retained, resolve it against its original inputs before attempting recovery. Use the existing repository handoff procedure for a version 1 job.

## Installed tool reference

The shared tool lives at `~/.local/share/repo-sync/meshed`.
Configuration lives at `~/.config/repo-sync/repos.json`.
The installed Rust binary requires `/usr/bin/git`.

A configured `com.lennarddib.repo-sync` LaunchAgent reads the selected configuration every 900 seconds.
Verified activation and commit IDs are recorded in [ACTIVATION.md](../../ACTIVATION.md). The Agents integration guide is [INTEGRATE-AGENTS.md](../../INTEGRATE-AGENTS.md).

## Commands

```bash
"$HOME/.local/share/repo-sync/meshed" --check
"$HOME/.local/share/repo-sync/meshed" --dry-run
"$HOME/.local/share/repo-sync/meshed" --repo brain --dry-run
# From the Meshed source checkout
cargo test --workspace --locked
```

`--check` validates configuration only. `--dry-run` checks local repository state and reports the changed-path count and planned fetch/merge steps. It does not fetch, contact remotes, merge, change refs, or change the real index, object database, commits, or remote branches. Remote state, authentication, and signing are not tested. It writes diagnostic logs, temporary locks, and a disposable candidate index/object directory outside the repository.

The following command operates on a real repository. The installed CLI fetches, commits local edits, merges remote changes, and pushes. Run it only after approving the pending changes:

```bash
"$HOME/.local/share/repo-sync/meshed" --repo brain
```

Omit `--repo` to process every configured repository. One repository failure does not prevent another repository from running. The command exits nonzero if any repository or remote failed. An occupied sync lock reports a skipped run and exits successfully. A skipped run does not prove either remote is current.

## What each cycle does

1. Acquire the runner lock before loading configuration, then the repository lock before inspecting Git state.
2. Check the canonical root, configured attached branch, operation state, index, exact remote URLs, and commit identity.
3. Fetch the configured branch from `origin`, then `mirror`, with tags and submodule recursion disabled. Capture both fetched commit IDs. Attempt both fetches for diagnostics. If either fails, stop this repository before any local commit, merge, or push. Other repositories still run.
4. Reject fetched trees containing gitlinks and histories without a common ancestor. Recheck the local branch and HEAD after network waits.
5. Collect staged, unstaged, and eligible untracked paths. Refuse overlapping staged and unstaged versions. Existing ignore rules apply; already-tracked files remain eligible.
6. Validate the complete local candidate using disposable index/object storage before real staging or commits. Stage tracked updates with `git add -u`, including deletions beneath ignored directories, and stage eligible new paths separately. Preserve already-staged deletions and reject recreated deleted paths, including dangling symlinks, before validation, group staging and each group commit. Use explicit literal paths, commit each configured group separately, then remaining shared paths. Preserve hooks and signing.
7. Require a clean index and working tree. Merge the captured `origin` tip, then the captured `mirror` tip. Already-incorporated tips need no change, descendants fast-forward, and nonconflicting divergence creates normal merge commits. Explicit fetch and merge provide pull behavior without fetching a different tip midway through reconciliation.
8. Protect ignored files from overwrite. If a merge conflicts or fails, push neither remote and preserve Git state and files for manual recovery. Do not automatically abort, reset, stash, rebase, or choose a conflict winner.
9. After each merge and before pushing, recheck the branch, expected HEAD, cleanliness, operation state, and complete tree. Stop if concurrent edits or unsafe Git state appear.
10. Push the exact same final commit ID independently to `origin` and `mirror` on the configured branch. A push failure does not block the second push. If a remote advances after fetching, its push can reject; the next cycle fetches and reconciles again.
11. Release only this process's locks.

The tool refuses staged gitlinks/submodules. It does not repair nested repositories or discover additional remotes. A tracked source folder containing old nested `.git` metadata can still receive tracked-file updates and new exports, provided the parent index represents regular files. Tests cover Brain's archive layout.

The tool respects hooks and commit signing. Merging updates tracked source files with the incorporated remote work. The tool preserves Git identity, signing configuration, credentials, hooks, and ignored local files; merges use `--no-overwrite-ignore`. It removes inherited Git variables that could route writes into another repository or index. SSH, HTTPS credentials, hooks, and signing must work unattended. Configured repositories may enable SSH signing. A locked or unavailable signing agent prevents a commit. The tool reports the error and does not fall back to unsigned commits.

Each Git command has a configurable timeout, 120 seconds by default. A timeout kills its process group and reports failure. Reconciliation uses explicit fetches and normal merges of validated captured tips. The tool never rebases, resets, force-pushes, clears Git locks, or automatically aborts a merge. Merge commits use `chore(sync): merge origin` or `chore(sync): merge mirror`. Saved rerere resolutions are disabled for syncer merges without changing the repository configuration. Non-empty `branch.<configured-branch>.mergeOptions` are refused during preflight because they can silently select strategies such as `ours`; review that Git setting before enabling automatic merging.

## Enable the shared fifteen-minute schedule

Enable this schedule only after the verification-to-ship approval and a successful live run. The scheduler processes all entries in `repos.json`. A second scheduler is not needed when adding Agents.

```bash
mkdir -p "$HOME/Library/Logs/repo-sync" "$HOME/Library/LaunchAgents"
"$HOME/.local/share/repo-sync/meshed" --render-launch-agent > "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
plutil -lint "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
launchctl print "gui/$(id -u)/com.lennarddib.repo-sync"
```

Rendering records the absolute path of the Meshed executable. The optional global `sshAuthSock` setting also pins the SSH agent socket in both Git's SSH transport and the LaunchAgent environment. Use the verified absolute socket path for your SSH agent. This selects the configured agent for background jobs. It does not prove which account owns a key. No private key is copied or exported.

Re-render and reload the LaunchAgent if the executable path or socket path changes. Symlinks are resolved, so a job rendered from a Homebrew install points into that version's Cellar folder and needs this after every upgrade. The agent runs once on load and then every 900 seconds. It runs while logged in, including screen lock. It does not prevent sleep. Sleeping intervals are skipped. Later awake intervals resume normal attempts. Logging out stops this user agent until the next login.

The selected agent must be available to the job. Unlock prompts can block a run. Check signing separately from SSH transport. A working transport cannot substitute for an unavailable signer. Existing HTTPS remotes may still depend on the user’s Git credential helper.

To stop the schedule:

```bash
launchctl bootout "gui/$(id -u)/com.lennarddib.repo-sync"
```

To remove the schedule after stopping it, remove only `~/Library/LaunchAgents/com.lennarddib.repo-sync.plist`. Keep the central tool and configuration if other integrations use them.

## Logs and recovery

- Repository results: `~/Library/Logs/repo-sync/brain.log` and, after registration, `agents.log`.
- Scheduler output: `~/Library/Logs/repo-sync/scheduler.log` and `scheduler-error.log`. Fetch, merge, and push failures can appear in normal stdout logs; empty stderr does not prove success.
- Private lock directory: `~/.local/state/repo-sync/`.
- `runner.lock` serializes the configuration runner. `repo-<canonical-path-sha256>.lock` protects one repository.

Locks contain a PID, token, and creation time. The tool never removes a pre-existing lock. A migration or coordination operation may deliberately retain exclusion after its process exits. Inspect ownership and recovery records, then use that operation's verified release protocol after explicit approval. PID absence and lock age do not authorize removal. Never remove `.git/index.lock` through this tool.

For retained exclusions that pin installed executable or configuration hashes, recover against the original inputs before changing them. Hold the runner exclusion across the approved retained-lock release and installation so no sync starts between those operations. Preserve private runtime capabilities and generated/local-only files through repository ignore rules before allowing synchronization to resume.

For a fetch failure, the cycle attempts both fetches, logs their outcomes, and stops that repository before local commits, merges, or pushes. Restore connectivity or credentials; a later cycle retries. For a signing or hook failure, restore the existing policy or agent; the tool never bypasses it. For overlapping staged and unstaged versions, review and explicitly commit or restage those paths before retrying.

For a merge conflict or an in-progress Git operation, stop the scheduler and inspect `git status`. Resolve the conflict, stage the reviewed paths, and commit the resolution before retrying. The tool leaves conflict files and merge metadata intact; later cycles refuse to continue an unresolved operation. If you choose to run `git merge --abort` manually instead, first preserve any wanted edits made since the merge began: Git may not restore those edits. The syncer never makes that choice for you. A merge hook or signing failure can also leave an operation requiring manual completion. Already completed local or merge commits remain available for the next cycle.

Avoid concurrent manual Git writes during a sync cycle. Git's own locks protect its index, but this tool's lock coordinates only instances of this tool. A remote advance after the fetch phase produces an ordinary push rejection and is reconciled on a later run.

Logs append locally. Archive older log files during host maintenance if they grow large.


See the [README](../../README.md) for development and the [release contract](../spec/tech-release.md) for deployment gates.
