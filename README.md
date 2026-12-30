# Mesh

<img src="docs/assets/icon.svg" alt="" width="96" align="right">

**Keep a local Git folder and two remotes on the same commit.**

[![release](https://img.shields.io/github/v/release/LennardZuendorf/mesh?sort=semver&label=release&labelColor=2A2A30&color=5B8DEF)](https://github.com/LennardZuendorf/mesh/releases/latest)
[![ci](https://img.shields.io/github/actions/workflow/status/LennardZuendorf/mesh/ci.yml?branch=main&label=ci&labelColor=2A2A30)](https://github.com/LennardZuendorf/mesh/actions/workflows/ci.yml)
[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5C5C66?labelColor=2A2A30)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Configuration](#configuration) · [Schedule](#run-it-on-a-schedule) · [Data Mesh](#data-mesh) · [GitHub App](docs/github-app.md) · [Docs](#documentation)

Mesh is for a folder you edit locally while other people, or agents, merge pull requests on
either of its two remotes. Each run commits your changes, merges what is new on both remotes
and pushes the result. After a successful run, the local branch, `origin` and `mirror` are at
the same commit.

It uses your own Git setup, including hooks, signing and ignore rules. It never force-pushes,
rebases or picks a winner in a conflict.

For ordinary folders and repository working files, [Data Mesh](#data-mesh) adds
version history and restore in the development build. Mesh keeps this history
outside the folder.

## Install

Mesh releases support Apple silicon Macs and Linux on arm64 and x86_64.
The sync command `meshed` requires `/usr/bin/git`.

Install the released CLI with Homebrew.

```sh
brew install LennardZuendorf/tap/mesh
```

To install the sync command from `main` with Cargo, run

```sh
cargo install --git https://github.com/LennardZuendorf/mesh --locked --bin meshed meshed-cli
```

Archives and `SHA256SUMS` are on the
[releases page](https://github.com/LennardZuendorf/mesh/releases/latest).

The [v0.2.1 release](https://github.com/LennardZuendorf/mesh/releases/tag/v0.2.1)
covers repository sync. The Data Mesh examples below require a
[matching build of the client and daemon](#build-from-source).

> [!WARNING]
> `meshed` without a mode is a live sync. It reads `~/.config/repo-sync/repos.json` and
> commits, merges and pushes every repository listed there. Try `--check` and `--dry-run` first.

## Quick start

Run this block as a single command. It creates a temporary home, a test folder and
two local remotes. The trial uses its own Git configuration and stops on the first error.

```sh
env -i PATH="$PATH" /bin/sh -eu <<'MESH_TRIAL'
root=$(mktemp -d /tmp/mesh-trial.XXXXXXXX) || exit 1
cd "$root" || exit 1
root=$(pwd -P) || exit 1
export HOME="$root" GIT_CONFIG_NOSYSTEM=1
git config --global user.name "Mesh trial"
git config --global user.email "trial@example.invalid"

# 1. Create a folder with two local remotes.
git init -q --bare -b main "$root/origin.git"
git init -q --bare -b main "$root/mirror.git"
git init -q -b main "$root/work"
cd "$root/work" || exit 1
git remote add origin "$root/origin.git"
git remote add mirror "$root/mirror.git"
git commit -q --allow-empty -m "chore: start"
git push -q origin main
git push -q mirror main

# 2. Describe the trial and check its configuration.
cat > "$root/repos.json" <<EOF
{
  "version": 1,
  "repos": [
    {
      "id": "trial",
      "path": "$root/work",
      "branch": "main",
      "commitMessage": "chore(sync): save changes",
      "remotes": [
        {"name": "origin", "url": "$root/origin.git"},
        {"name": "mirror", "url": "$root/mirror.git"}
      ]
    }
  ]
}
EOF
meshed --config "$root/repos.json" --check

# 3. Edit a file and preview the sync.
echo "hello" > note.md
meshed --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs" --dry-run

# 4. Sync to the two disposable remotes.
meshed --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs"
MESH_TRIAL
```

Look for `Configuration OK: trial`, then `1 changed paths`. A dry run skips remote
access and signing. The final command runs the sync against the local remotes.

The last two lines should show the same commit on both remotes.

```text
trial: origin OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
trial: mirror OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
```

<a id="repository-sync"></a>

## How a run works

1. **Fetch** the branch from both remotes. If either fetch fails, that repository stops before
   anything is committed.
2. **Commit** your local changes. A file with both staged and unstaged edits stops the run, so
   you can choose what to keep.
3. **Merge** `origin`, then `mirror`. On a conflict, Mesh leaves the files and the merge state
   for you to resolve and pushes nothing.
4. **Push** the same commit to each remote on its own. If one rejects it, the other keeps the
   work and the next run tries again.

A problem in one repository does not stop the others, but the exit status is then nonzero.

## Configuration

The default file is `~/.config/repo-sync/repos.json`. Unknown keys are rejected.

| Key | Meaning |
| --- | --- |
| `version` | Always `1` |
| `repos[].id` | Unique name in lower case, used by `--repo` and in logs |
| `repos[].path` | Absolute path of the working folder |
| `repos[].branch` | The branch to sync. It must be checked out |
| `repos[].commitMessage` | A Conventional Commit subject of up to 50 characters |
| `repos[].remotes` | Exactly two, named `origin` and `mirror`, with the URLs Git has for them |
| `repos[].groups` | Optional. A separate commit, with its own message, for each listed directory |
| `commandTimeoutSeconds` | Optional limit for each Git command, 1 to 300, 120 by default |
| `sshAuthSock` | Optional absolute path of the SSH agent socket to use |

[repos.brain.json](repos.brain.json) is a complete file and
[repos.agents.example.json](repos.agents.example.json) is one entry with groups.

| Option | Effect |
| --- | --- |
| `--config PATH` | Use another configuration file |
| `--repo ID` | Sync only this repository |
| `--check` | Validate the configuration and exit |
| `--dry-run` | Check local state and report what a run would do |
| `--render-launch-agent` | Print a macOS LaunchAgent for this configuration |
| `--state-dir PATH`, `--log-dir PATH` | Move the locks and the logs |

## Run it on a schedule

On macOS, a LaunchAgent can run Mesh every 15 minutes while you are logged in and the Mac is
awake. `meshed --render-launch-agent` prints the file. Start it only after a manual run has
succeeded. Follow
[the operations guide](docs/operators/operations.md#enable-the-shared-fifteen-minute-schedule).

A read-only [menu bar app](packaging/macos/README.md) shows the last result of that schedule. It
is built from source on a Mac.

## Good to know

- **Exit status 0 is not proof of a sync.** A run that finds the lock taken is skipped and still
  succeeds. Look for an `OK` line for each remote.
- **Untracked files are committed too**, unless your ignore rules exclude them. Check
  `git status` before the first run on a real folder.
- **Unattended runs need unattended credentials.** If your signing or SSH agent is locked, the
  run fails. Mesh never falls back to an unsigned commit.
- **Do not delete a lock by hand.** See
  [logs and recovery](docs/operators/operations.md#logs-and-recovery) first.
- **Submodules are refused.**

<a id="folder-backup"></a>

## Data Mesh

The development build syncs ordinary folders with Git branches. An edit
pushed from another clone can arrive through the primary or any copy. Mesh
keeps Git metadata outside the folder. It saves pending work locally, fetches
every branch, integrates the selected tips in order and verifies each remote.
Deletions and conflicts wait for [review](docs/operators/folder-backup.md#review-incoming-changes).

**Development build only.** Existing Git repositories keep their installed
writer until the [release and handoff checks](docs/spec/plan.md#verification-and-release-gates)
pass. To sync with a private GitHub repository, follow the
[GitHub App setup guide](docs/github-app.md). Real-account acceptance is pending.

[Build from source](#build-from-source) and [start the local daemon](docs/operators/folder-backup.md#start-a-local-daemon).
Use an isolated account for this disposable example. Keep `RUNTIME` set in
the client shell. Choose a new key for each change.

**1. Create a test location and preview its profile.**

```sh
umask 077
trial=$(cd "$(mktemp -d)" && pwd -P) || exit 1
git init --bare -b main "$trial/notes.git"
mkdir "$trial/Notes"
echo hello > "$trial/Notes/note.md"
mesh destination preview disk --local --runtime "$RUNTIME"
```

Set `ID` and `REV` to the preview ID and revision. Inspect the account
and confirm that only your test user has access.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key add-disk --runtime "$RUNTIME"
mesh sync preview "$trial/Notes" --primary "disk=$trial/notes.git" --reviewed-access --runtime "$RUNTIME"
```

**2. Review the folder preview.** Update `ID` and `REV` from that preview.
Check paths, exclusions, readers and the proposed branch. Stop here to cancel.
Enabling sync allows incoming changes to modify this folder.

```sh
mesh sync details --preview "$ID" --runtime "$RUNTIME"
mesh sync enable --preview "$ID" --revision "$REV" --key add-notes --access --runtime "$RUNTIME"
mesh sync list --runtime "$RUNTIME"
```

Use the listed source ID as `SOURCE`. Review [capture limits](docs/operators/folder-backup.md#capture-limits)
and check for held files after the first save.

### Status

Check for issues, then inspect a snapshot or watch for updates. Press Ctrl-C
to stop watching before opening the terminal dashboard.

```sh
mesh sync issues "$SOURCE" --runtime "$RUNTIME"
mesh status show --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME"
mesh tui --runtime "$RUNTIME"
```

Compare the local version with the last version Mesh verified at each location.
A copy can be current while the primary is waiting for access. If a sign-in
expires or is revoked, restore the reviewed grant. Pending changes stay
local until every required branch can be fetched. Closing the dashboard leaves the daemon running.

### Restore

Choose a full version ID from the history as `VERSION`. Compare it first,
then extract into a new directory outside any enrolled folder.

```sh
mesh sync history "$SOURCE" --runtime "$RUNTIME"
mesh sync compare "$SOURCE" --other "$VERSION" --runtime "$RUNTIME"
mesh sync restore "$SOURCE" --version "$VERSION" --to "$trial/Notes-restored" --key restore-notes --runtime "$RUNTIME"
```

Keep a [recovery record](docs/operators/folder-backup.md#prepare-for-device-loss)
for each location on another device. See [recovery and restore](docs/operators/folder-backup.md#recovery-and-restore)
to recover from a copy or restore in place.

[File MCP](https://github.com/LennardZuendorf/mesh/issues/8) and
[File Bridge](https://github.com/LennardZuendorf/mesh/issues/12) are planned
extensions to Data Mesh. Each will require separate permission.

<a id="development"></a>
<a id="build-and-verify"></a>

## Build from source

Use the [pinned Rust toolchain](rust-toolchain.toml) and `/usr/bin/git`.
On macOS, build the [menu bar frontend](packaging/macos/README.md) first.
Cargo embeds these files when it builds the workspace.

```sh
npm --prefix crates/meshed-menu-bar/ui ci --ignore-scripts
npm --prefix crates/meshed-menu-bar/ui run build
```

From the repository root, build the matching `mesh`, `mesh-identity`, `meshed-daemon` and
`meshed` binaries and check the command list.

```sh
cargo build --workspace --locked
export PATH="$PWD/target/debug:$PATH"
command -v mesh
mesh --help
```

## Documentation

- [Data Mesh](docs/operators/folder-backup.md) — start a writer, sync folders and recover files
- [GitHub App setup](docs/github-app.md) — register the App, choose permissions and verify your first sync
- [Command line](docs/operators/cli.md) — configure destinations and use the terminal dashboard
- [Roadmap](https://github.com/LennardZuendorf/mesh/issues/14)
- [Repository sync operations and recovery](docs/operators/operations.md)
- [Menu bar app setup](packaging/macos/README.md)
- [Pre-release QA](docs/operators/pre-release-qa.md)
- [Product and technical specification](SPEC.md)

## Contributing

You need Node.js 24 or later and the Rust toolchain in `rust-toolchain.toml`. Run `task check`
before you open a pull request. It selects the CI checks for your changes. The full suite
needs macOS. Run `node scripts/check.mjs --all` to run it. The sync engine
exists in Rust and in Node.js, and one test suite runs against both. See
[parity checks](docs/operators/rust-parity.md). Conventions are in [AGENTS.md](AGENTS.md).

## License

[Apache-2.0](LICENSE)
