# Mesh

<img src="docs/assets/icon.svg" alt="" width="96" align="right">

**Keep a local Git folder and two remotes on the same commit.**

[![release](https://img.shields.io/github/v/release/LennardZuendorf/mesh?sort=semver&label=release&labelColor=2A2A30&color=5B8DEF)](https://github.com/LennardZuendorf/mesh/releases/latest)
[![ci](https://img.shields.io/github/actions/workflow/status/LennardZuendorf/mesh/ci.yml?branch=main&label=ci&labelColor=2A2A30)](https://github.com/LennardZuendorf/mesh/actions/workflows/ci.yml)
[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5C5C66?labelColor=2A2A30)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Configuration](#configuration) · [Schedule](#run-it-on-a-schedule) · [Data Mesh](#data-mesh) · [Operations](docs/operators/operations.md)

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

The command is called `meshed`. It runs on macOS and Linux, on arm64 and x86_64, and needs
`/usr/bin/git`.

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

Choose a destination once, then add a folder or the root of a repository.
For example, Notes and Projects can use the same GitHub account. Each gets
its own private repository, history and verification records. Mesh saves
changes locally while offline and sends them to the primary and any copies
when it can reach them.

<p align="center">
  <img src="docs/assets/backup.svg" width="520" alt="Mesh saves working files locally even while offline, then sends each version to the primary and any copies. It verifies each destination separately.">
</p>

Mesh never runs `git init` in an ordinary folder or adds a `.git` directory there.
For a repository, Mesh reads working files, including uncommitted changes,
and leaves the index, branches and remotes alone. To merge incoming changes,
configure [repository sync](#configuration) separately. Keep each source under
one writer.

> [!IMPORTANT]
> **Development build only.** The first Data Mesh release requires the
> [GitHub identity wizard](docs/spec/design.md#github-setup-wizard) and folder
> backup to pass [verification together](docs/spec/plan.md#verification-and-release-gates).
> The wizard will support a GitHub App, a dedicated GitHub CLI account or a
> dedicated SSH key. The example below uses an existing GitHub CLI sign-in.

[Build from source](#build-from-source) and [start a local daemon](docs/operators/folder-backup.md#start-a-local-daemon).
Use an isolated test account and a disposable folder. Keep `RUNTIME` set in
the client shell. Enabling backup can create private GitHub repositories
and upload files. Use real data only after separate approval.

**1. Choose a destination.** Replace `alex` with the GitHub owner. To select a
different sign-in, pass `--context` with the absolute path of an existing
GitHub CLI configuration directory. Mesh stores an account reference.
Keep credentials in the secure store and the GitHub CLI configuration
directory outside all enrolled folders.

```sh
mesh destination preview home --owner alex --runtime "$RUNTIME"
```

Check the account, owner and file limit. Set `ID` and `REV` to the preview ID
and revision. Give each new change a unique retry key.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key add-home --runtime "$RUNTIME"
```

**2. Preview the source.** Create a disposable Notes folder and exclude its
cache. Use `--copy` for each additional destination you have configured.

```sh
trial=$(cd "$(mktemp -d)" && pwd -P) || exit 1
mkdir -p "$trial/Notes/cache"
echo "hello" > "$trial/Notes/note.md"
mesh backup preview "$trial/Notes" --primary home --exclude cache --runtime "$RUNTIME"
```

Update `ID` and `REV` from the **folder preview**. Review the storage locations,
readers, exclusions and held files. Stop here to cancel.

```sh
mesh backup details --preview "$ID" --runtime "$RUNTIME"
```

**3. Enable backup.** The provider and anyone with access can read the files.
Adding a copy shares retained history, including files you have since deleted.

```sh
mesh backup enable --preview "$ID" --revision "$REV" --key add-notes --access --runtime "$RUNTIME"
mesh backup list --runtime "$RUNTIME"
```

Use the listed source ID as `SOURCE`. Review [capture limits](docs/operators/folder-backup.md#capture-limits)
and check for held files after the first save.

### Status

Check for issues, then inspect a snapshot or watch for updates. Press Ctrl-C
to stop watching before opening the terminal dashboard.

```sh
mesh backup issues "$SOURCE" --runtime "$RUNTIME"
mesh status show --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME"
mesh tui --runtime "$RUNTIME"
```

Compare the local version with the last version Mesh verified at each location.
A copy can be current while the primary is waiting for access. If a sign-in
expires or is revoked, reconnect the same account. Local saves and healthy
copies can continue. Closing the dashboard leaves the daemon running.

### Restore

Choose a full version ID from the history as `VERSION`. Compare it first,
then extract into a new directory outside any enrolled folder.

```sh
mesh backup history "$SOURCE" --runtime "$RUNTIME"
mesh backup compare "$SOURCE" --other "$VERSION" --runtime "$RUNTIME"
mesh backup restore "$SOURCE" --version "$VERSION" --to "$trial/Notes-restored" --key restore-notes --runtime "$RUNTIME"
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
From the repository root, build the matching `mesh`, `meshed-daemon` and
`meshed` binaries and check the command list.

```sh
cargo build --workspace --locked
export PATH="$PWD/target/debug:$PATH"
command -v mesh
mesh --help
```

## Documentation

- [Data Mesh setup and recovery](docs/operators/folder-backup.md)
- [CLI and terminal dashboard](docs/operators/cli.md)
- [Roadmap](https://github.com/LennardZuendorf/mesh/issues/14)
- [Repository sync operations and recovery](docs/operators/operations.md)
- [Menu bar app setup](packaging/macos/README.md)
- [Product and technical specification](SPEC.md)

## Contributing

You need Node.js 24 or later and the Rust toolchain in `rust-toolchain.toml`. Run `task check`
before you open a pull request. It selects the CI checks for your changes. The full suite
needs macOS. Run `node scripts/check.mjs --all` to run it. The sync engine
exists in Rust and in Node.js, and one test suite runs against both. See
[parity checks](docs/operators/rust-parity.md). Conventions are in [AGENTS.md](AGENTS.md).

## License

[Apache-2.0](LICENSE)
