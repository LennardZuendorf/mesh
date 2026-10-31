# Meshed / Repo Sync

Repo Sync fetches both configured remotes, saves local edits, merges both histories, and pushes one snapshot to `origin` and `mirror`.

## Development

The development project is `/Users/lennarddib/Development/repo-sync`.
Source repository: [LennardZuendorf/meshed](https://github.com/LennardZuendorf/meshed), branch `main`. Add this existing folder to Codex as the `Meshed` project to continue development.
The installed runtime remains in `~/.local/share/repo-sync/` and uses its existing configuration and scheduler.

Requirements: Node.js 24 or newer and `/usr/bin/git`. No npm packages are required.

```bash
cd /Users/lennarddib/Development/repo-sync
node --check repo-sync.mjs
node --check repo-sync.test.mjs
node --test repo-sync.test.mjs
```

The tests use disposable repositories and local bare remotes. They do not sync Brain or Agents.

**Running `node repo-sync.mjs` without explicit options uses the installed configuration and performs real fetches, commits, merges, and pushes against configured repositories. Use the test suite for development verification.**

[Recovery release](docs/releases/2026-10-30-sync-recovery.md) records the repaired version installed and verified live on 2026-10-31. [Earlier reconciliation evidence](docs/releases/2026-10-26-fetch-merge.md) remains historical.

Make changes in this development project, then run the tests. Installing a development version into the running scheduler requires a separate reviewed release and explicit approval. Source publication and pushes require an explicit user request.

The [root product spec](docs/spec/product.md), [technical contract](docs/spec/tech.md), [operations contract](docs/spec/tech-operations.md) and [delivery state](docs/spec/plan.md) own current decisions. [SPEC.md](SPEC.md) is a compatibility entrypoint. [PLAN.md](PLAN.md), [REVIEW.md](REVIEW.md), [ACTIVATION.md](ACTIVATION.md), and [INTEGRATE-AGENTS.md](INTEGRATE-AGENTS.md) preserve historical implementation, activation and integration records. Configuration examples are installation references; the active configuration is outside this project.

## Proposed Meshed application

The approved [application direction](docs/spec/product.md#approved-application-direction), [planned architecture](docs/spec/tech.md#planned-application-architecture), and [feature sequence](docs/spec/plan.md#feature-sequence) describe Rust, daily history with checkpoint branches, file-management MCP, configurable destinations and a Tauri menu bar client. These features are unimplemented and require reviewed implementation plans. The executable and installed service use the Node behavior below.

The spec workflow uses `vibe-spec root`, `vibe-spec lessons-for <tags>`, and `vibe-spec validate`. Durable specs live in `docs/spec/`; active feature designs and plans live in `docs/superpowers/specs/` and `docs/superpowers/plans/`. The root uses a flat layout. Completed feature documents retire after promotion; pending detailed proposals remain preserved locally for their later implementation branch. Resolve the root through the CLI rather than assuming a legacy folder.

## Installed tool reference

The shared tool lives at `/Users/lennarddib/.local/share/repo-sync/repo-sync.mjs`.
Configuration lives at `/Users/lennarddib/.config/repo-sync/repos.json`.
Node.js 24 or newer and `/usr/bin/git` are required. No npm packages are required.

Brain and Agents are registered in the installed configuration. The existing `com.lennarddib.repo-sync` LaunchAgent reads this configuration every 900 seconds.
Verified activation and commit IDs are recorded in [ACTIVATION.md](ACTIVATION.md). The Agents integration guide is [INTEGRATE-AGENTS.md](INTEGRATE-AGENTS.md).

## Commands

```bash
node "$HOME/.local/share/repo-sync/repo-sync.mjs" --check
node "$HOME/.local/share/repo-sync/repo-sync.mjs" --dry-run
node "$HOME/.local/share/repo-sync/repo-sync.mjs" --repo brain --dry-run
node --test "$HOME/.local/share/repo-sync/repo-sync.test.mjs"
```

`--check` validates configuration only. `--dry-run` checks local repository state and reports the changed-path count and planned fetch/merge steps. It does not fetch, contact remotes, merge, change refs, or change the real index, object database, commits, or remote branches. Remote state, authentication, and signing are not tested. It writes diagnostic logs, temporary locks, and a disposable candidate index/object directory outside the repository.

The following command operates on a real repository. The installed CLI fetches, commits local edits, merges remote changes, and pushes. Run it only after approving the pending changes:

```bash
node "$HOME/.local/share/repo-sync/repo-sync.mjs" --repo brain
```

Omit `--repo` to process every configured repository. One repository failure does not prevent another repository from running. The command exits nonzero if any repository or remote failed. An occupied sync lock reports a skipped run and exits successfully. A skipped run does not prove either remote is current.

## What each cycle does

The repaired Node version was installed and verified live on 2026-10-31. Brain and Agents each reached both configured remotes; see the dated recovery release for exact commit IDs and deployment evidence. This is a recorded observation, not a continuing health guarantee.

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

The tool respects hooks and commit signing. Merging updates tracked source files with the incorporated remote work. The tool preserves Git identity, signing configuration, credentials, hooks, and ignored local files; merges use `--no-overwrite-ignore`. It removes inherited Git variables that could route writes into another repository or index. SSH, HTTPS credentials, hooks, and signing must work unattended. Both real repositories currently enable SSH signing. A locked or unavailable signing agent prevents a commit. The tool reports the error and does not fall back to unsigned commits.

Each Git command has a configurable timeout, 120 seconds by default. A timeout kills its process group and reports failure. Reconciliation uses explicit fetches and normal merges of validated captured tips. The tool never rebases, resets, force-pushes, clears Git locks, or automatically aborts a merge. Merge commits use `chore(sync): merge origin` or `chore(sync): merge mirror`. Saved rerere resolutions are disabled for syncer merges without changing the repository configuration. Non-empty `branch.<configured-branch>.mergeOptions` are refused during preflight because they can silently select strategies such as `ours`; review that Git setting before enabling automatic merging.

## Enable the shared fifteen-minute schedule

Enable this schedule only after the verification-to-ship approval and a successful live run. The scheduler processes all entries in `repos.json`. A second scheduler is not needed when adding Agents.

```bash
mkdir -p "$HOME/Library/Logs/repo-sync" "$HOME/Library/LaunchAgents"
node "$HOME/.local/share/repo-sync/repo-sync.mjs" --render-launch-agent > "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
plutil -lint "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.lennarddib.repo-sync.plist"
launchctl print "gui/$(id -u)/com.lennarddib.repo-sync"
```

Rendering records the absolute Node executable and script path. The optional global `sshAuthSock` setting also pins the SSH agent socket in both Git's SSH transport and the LaunchAgent environment. Brain uses `/Users/lennarddib/.bitwarden-ssh-agent.sock`. This keeps background jobs on Bitwarden instead of the empty system agent. No private key is copied or exported.

Re-render and reload the LaunchAgent if that Node installation or socket path changes. The agent runs once on load and then every 900 seconds. It runs while logged in, including screen lock. It does not prevent sleep. Sleeping intervals are skipped. Later awake intervals resume normal attempts. Logging out stops this user agent until the next login.

Bitwarden must remain available and permit SSH-agent use. Unlock or authorization prompts can block a run. The tool reports failures and retries later. It never bypasses approval or falls back to unsigned commits. See [Bitwarden's SSH agent documentation](https://bitwarden.com/help/ssh-agent/).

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

## Files

- `repo-sync.mjs`: the single executable used by every repository.
- `repo-sync.test.mjs`: integration tests using temporary local repositories.
- `repos.brain.json`: Brain configuration example and initial installed registration.
- `repos.agents.example.json`: reference repository entry; Agents is registered in the installed configuration.
- `INTEGRATE-AGENTS.md`: historical Agents registration and handoff instructions.

The current ChatGPT placeholder folders are not sync targets. The canonical paths are `~/Documents/brain` and `~/Development/agents`.
