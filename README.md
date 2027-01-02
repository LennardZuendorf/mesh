# Mesh

<img src="docs/assets/icon.svg" alt="" width="96" align="right">

**Sync folders and Git checkouts in both directions.**

[![release](https://img.shields.io/github/v/release/LennardZuendorf/mesh?sort=semver&label=release&labelColor=2A2A30&color=5B8DEF)](https://github.com/LennardZuendorf/mesh/releases/latest)
[![ci](https://img.shields.io/github/actions/workflow/status/LennardZuendorf/mesh/ci.yml?branch=main&label=ci&labelColor=2A2A30)](https://github.com/LennardZuendorf/mesh/actions/workflows/ci.yml)
[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5C5C66?labelColor=2A2A30)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Restore](#restore) · [GitHub App](docs/github-app.md) · [Repository sync](#repository-sync) · [Docs](#documentation)

Mesh keeps your files in their usual folders. Save a note on your laptop or push an
edit from another clone. Mesh tracks both changes and shows which version reached
each destination. For a plain folder, Mesh stores Git history separately.
For an existing checkout, Mesh uses the history already in the repository.

## How Mesh works

Each folder you add is a **source** with its own history and destinations.
A single daemon registry supports **up to 32 folders and repositories combined**.
Each folder can sync with **one primary and up to 31 copies**. Changes can
arrive from any of those Git branches.

```mermaid
flowchart LR
    subgraph Local["Source folders"]
        N["Notes"]
        P["Photos"]
    end
    subgraph Daemon["Mesh daemon"]
        NH[("Notes history")]
        PH[("Photos history")]
    end
    subgraph Git["Git destinations"]
        NP["Notes primary"]
        A["Notes copy A"]
        B["Notes copy B"]
        PP["Photos primary"]
    end
    N <--> NH
    NH <--> NP
    NH <--> A
    NH <--> B
    P <--> PH
    PH <--> PP
```

For each folder, Mesh saves changes locally, fetches the primary and then the
copies in your chosen order, and verifies delivery at each location. Pending
changes stay local during an outage. [Review incoming deletions and conflicts](docs/operators/folder-backup.md#review-incoming-changes)
before they change your files.

Mesh gives each source one writer. If a scheduled job already syncs your
[Git checkout](#repository-sync), the installer leaves that job in charge.
You can inspect it with `mesh status` in the development build without
enrolling the checkout again.

## Install

Use **Apple silicon macOS** or **Linux on arm64 or x86_64** with Git at
`/usr/bin/git`. Intel Mac builds ended with v0.2.1. Folder sync requires
v0.3.1 or later. Choose one CLI installation method per shell.

| Method | When to use it |
| --- | --- |
| [Homebrew](#homebrew) | Install or update the stable CLI when the tap has the version you need. |
| [Release archive](#release-archive) | Select an exact version or try a release before the tap updates. |
| [Build from source](#build-from-source) | Test a checkout or build the separate [macOS menu bar](packaging/macos/README.md). |

> [!WARNING]
> Running `meshed` without arguments starts a live sync. Use `mesh help` to explore.
> Before upgrading, reinstalling or removing a CLI used by a service, check the
> executable path in its job definition. Follow the [writer handoff](docs/operators/operations.md#upgrade-an-existing-writer)
> if the job uses that path. A separate copy at `~/.local/share/repo-sync/meshed`
> stays on its existing version when you update Homebrew.

### Guided setup in the development build

The new installer is under development. The released CLI and menu preview do not include the full isolation package. Keep any existing writer at its current path.

```sh
mesh install --preview --json
mesh install
```

The preview is passive. On a terminal the wizard offers private storage, a local trial or GitHub setup, a folder, a first delivery and a restore trial. Approve the temporary writer, optional launcher, agent skill and login startup separately. After publishing the login job, you can separately approve immediate startup. Check live delivery status after the daemon starts. Check the [candidate transfer limits](docs/operators/install.md#transfer-limits-in-this-candidate) before selecting a branch. On a clean Mac, use the [absolute command inside the signed package](docs/operators/install.md) until you have verified which executable your shell selects.

[First run and upgrades](docs/operators/install.md) · [SSH and private GitHub CLI](docs/operators/ssh-handover.md) · [Agent skill](docs/operators/agents.md)

### Inspect a development build

These commands target this source revision. Check the installed version before using them with a release.

```sh
mesh doctor --json
mesh status --json --require-healthy
```

Both commands are read-only. Status discovers the standard scheduled job and the default daemon runtime. For a custom runtime use `mesh status show --runtime "$RUNTIME" --json`. A successful inspection can report unhealthy sources. With `--require-healthy`, exit 6 means the inspection could not confirm healthy sync. Older push-only logs cannot prove branch readback.

For a new folder installation, run `mesh init`, then `mesh service preview`. Review the [login job](docs/operators/folder-backup.md) before installing it. Initialization does not enroll folders. Keep existing Git checkouts on their current writer until a separately reviewed handoff. **`mesh run` can commit and push.** The exact older job invocation with absolute configuration, state and log paths still runs for compatibility.

| Observation | Next check |
| --- | --- |
| Missing runtime or incompatible writer | Compare the package and job fingerprints in `mesh doctor --json`. |
| Authentication failed | Check the selected profile, host and transport. Avoid changing the personal agent. |
| Signing failed | Check the local commit signer independently of the remote login. |
| GH007 | Review the commit author address and the account’s email privacy policy. |
| Verification failed or stale | Compare the exact remote branch with the intended commit. Keep the current writer and pending changes. |

### Homebrew

```sh
brew tap LennardZuendorf/tap
brew update
brew info LennardZuendorf/tap/mesh
```

Check the formula version first. The v0.2.1 formula provides only `meshed`.
If the tap is behind the [latest release](https://github.com/LennardZuendorf/mesh/releases/latest),
use the archive for the newer version. Otherwise choose **one** command.

| Goal | Command |
| --- | --- |
| First install | `brew install LennardZuendorf/tap/mesh` |
| Upgrade an older install | `brew upgrade LennardZuendorf/tap/mesh` |
| Repair the current install | `brew reinstall LennardZuendorf/tap/mesh` |

### Release archive

Download `SHA256SUMS` and **one** archive from the
[same release](https://github.com/LennardZuendorf/mesh/releases/latest).
Check `uname -s` and `uname -m` to select the filename ending.

| System | Archive ending |
| --- | --- |
| macOS arm64 | `aarch64-apple-darwin.tar.gz` |
| Linux arm64 | `aarch64-unknown-linux-musl.tar.gz` |
| Linux x86_64 | `x86_64-unknown-linux-musl.tar.gz` |

In the download directory, set `archive` to the exact filename. This example
checks only the selected archive and extracts it into a fresh directory.

```sh
archive=mesh-0.3.2-aarch64-apple-darwin.tar.gz
(
  set -eu
  if command -v sha256sum >/dev/null; then
    actual=$(sha256sum "$archive")
  else
    actual=$(shasum -a 256 "$archive")
  fi
  grep -Fxq "$actual" SHA256SUMS || { echo "Checksum mismatch" >&2; exit 1; }
  dest=$(mktemp -d "$HOME/mesh-bin.XXXXXXXX")
  tar -xzf "$archive" -C "$dest"
  printf 'Installed in %s\n' "$dest"
)
```

Change into the printed directory and run `export PATH="$PWD:$PATH"` in
each terminal that needs this version. Keep the directory for as long as
you use it. The [online documentation](https://github.com/LennardZuendorf/mesh#documentation)
also includes the developer references and configuration examples.

### Verify the installation

```sh
for tool in mesh meshed-daemon mesh-identity meshed; do
  command -v "$tool" && "$tool" --version
done
mesh help
```

All four commands should resolve to the same installation and report the same
version. Keep the identity helper beside the daemon. Installation alone starts
no writer and creates no schedule. Local Git trials need no provider account.
For remote sync, check the [provider prerequisites](docs/operators/cli.md#provider-prerequisites).

<a id="folder-backup"></a>
<a id="data-mesh"></a>

## Quick start

Try Data Mesh with a disposable `Notes` folder and three local Git repositories.
No GitHub account is needed. The repositories are on the same disk, so this
example cannot protect against device loss.

**1. Start the daemon.** Follow [Start a local daemon](docs/operators/folder-backup.md#start-a-local-daemon)
in an isolated account. Leave it running. In your second terminal, set `RUNTIME`
to the printed path and run the remaining commands there.

**2. Preview a local destination profile.** The profile named `disk` can be
reused for different locations.

```sh
umask 077
trial=$(cd "$(mktemp -d)" && pwd -P) || exit 1
git init -q --bare -b main "$trial/notes.git"
git init -q --bare -b main "$trial/copy-a.git"
git init -q --bare -b main "$trial/copy-b.git"
mkdir "$trial/Notes"
echo hello > "$trial/Notes/note.md"
mesh destination preview disk --local --runtime "$RUNTIME"
```

Check the account and access policy. The first line reads `Preview <ID> · revision <REV>`.
Set `ID` and `REV` to those values, then confirm the profile.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key add-disk --runtime "$RUNTIME"
```

**3. Choose the folder and its destinations.** Use one `--primary` and repeat
`--copy` for each additional destination. Omit both copies to try just the primary.

```sh
mesh sync preview "$trial/Notes" --runtime "$RUNTIME" \
  --primary "disk=$trial/notes.git" \
  --copy "disk=$trial/copy-a.git" \
  --copy "disk=$trial/copy-b.git" --reviewed-access
```

**4. Review and enable sync.** Replace `ID` and `REV` with the **new** values from
the folder preview. Check the paths, readers, exclusions and branches. Enabling
sync lets changes from those branches modify the folder.

```sh
mesh sync details --preview "$ID" --runtime "$RUNTIME"
```

Stop here to cancel. If the preview matches what you intended, run

```sh
mesh sync enable --preview "$ID" --revision "$REV" --key add-notes --access --runtime "$RUNTIME"
mesh sync list --runtime "$RUNTIME"
mesh status show --runtime "$RUNTIME"
```

The first save may show `Pending`. Repeat the status command until the primary
and each copy show `Verified` with the same version. Set `SOURCE` to the ID in
parentheses next to `Notes` in the folder list.

To add another folder, repeat steps 3 and 4 with a separate folder, fresh Git
locations and a new `--key`. For remote storage, see [GitHub App setup](docs/github-app.md)
or [other destinations](docs/operators/cli.md#choose-a-destination-once).
The v0.3.1 provider tests used fixtures. Verify delivery and restore with test
files before relying on a live account.

### Status

Check for [capture limits](docs/operators/folder-backup.md#capture-limits) and held files. Press Ctrl-C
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

Check that `$trial/Notes-restored/note.md` contains `hello` if you chose the first save.
Keep a [recovery record](docs/operators/folder-backup.md#prepare-for-device-loss)
for each location on another device. See [recovery and restore](docs/operators/folder-backup.md#recovery-and-restore)
to recover from a copy or restore in place.

## Repository sync

For a checkout with exactly two remotes, `origin` and `mirror`, use
`mesh run` in the development build. It reads your version 1 configuration and preserves
Git signing, hooks and ignore rules. Mesh stops on conflicts and never
force-pushes or rebases.

Existing jobs and scripts can keep calling `meshed`. It runs the same
repository sync as `mesh run` and keeps the original command-line defaults.
On v0.3.2, use `meshed` in place of `mesh run` in the trial below.

> [!WARNING]
> Both `mesh run` and bare `meshed` can commit and push every repository in
> `~/.config/repo-sync/repos.json`. Use `--check` and `--dry-run` first.

<details>
<summary>Try repository sync with two disposable local remotes</summary>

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
mesh run --config "$root/repos.json" --check

# 3. Edit a file and preview the sync.
echo "hello" > note.md
mesh run --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs" --dry-run

# 4. Sync to the two disposable remotes.
mesh run --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs"
MESH_TRIAL
```

Look for `Configuration OK: trial`, then `1 changed paths`. A dry run skips remote
access and signing. The final command runs the sync against the local remotes.

The last two lines should show the same commit on both remotes.

```text
trial: origin OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
trial: mirror OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
```

</details>

### How a run works

1. **Fetch** the branch from both remotes. If either fetch fails, that repository stops before
   anything is committed.
2. **Commit** your local changes. A file with both staged and unstaged edits stops the run, so
   you can choose what to keep.
3. **Merge** `origin`, then `mirror`. On a conflict, Mesh leaves the files and the merge state
   for you to resolve and pushes nothing.
4. **Push** the same commit to each remote on its own. If one rejects it, the other keeps the
   work and the next run tries again.

A problem in one repository does not stop the others, but the exit status is then nonzero.

### Configuration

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

### Run it on a schedule

On macOS, a LaunchAgent can run Mesh every 15 minutes while you are logged in and the Mac is
awake. `mesh --render-launch-agent` prints the file. Start it only after a manual run has
succeeded. Follow
[the operations guide](docs/operators/operations.md#enable-the-shared-fifteen-minute-schedule).

A read-only [menu bar app](packaging/macos/README.md) shows the last result of that schedule. It
is built from source on a Mac.

### Good to know

- **Exit status 0 is not proof of a sync.** A run that finds the lock taken is skipped and still
  succeeds. Look for an `OK` line for each remote.
- **Untracked files are committed too**, unless your ignore rules exclude them. Check
  `git status` before the first run on a real folder.
- **Unattended runs need unattended credentials.** If your signing or SSH agent is locked, the
  run fails. Mesh never falls back to an unsigned commit.
- **Do not delete a lock by hand.** See
  [logs and recovery](docs/operators/operations.md#logs-and-recovery) first.
- **Submodules are refused.**

<a id="development"></a>
<a id="build-and-verify"></a>

## Build from source

Use the [pinned Rust toolchain](rust-toolchain.toml) and `/usr/bin/git`.
For the four CLI tools alone, run the release build from the repository root.
This path needs no frontend build.

```sh
cargo build --release --locked -p meshed-cli -p meshed-daemon
export PATH="$PWD/target/release:$PATH"
mesh help
```

These paths assume Cargo's default target directory. [Verify the installation](#verify-the-installation)
before starting a daemon. To build the full workspace on macOS, install the
Xcode command line tools and Node.js 24 with npm. Build the embedded frontend
first. See [macOS packaging](packaging/macos/README.md) for the separate
preview ZIP and scheduled status DMG.

```sh
npm --prefix crates/meshed-menu-bar/ui ci --ignore-scripts
npm --prefix crates/meshed-menu-bar/ui run build
cargo build --workspace --locked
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

For optional local code search, [Indexed](https://github.com/LennardZuendorf/indexed)
reads [indexed.toml](indexed.toml) at the root of the Mesh checkout.
Mesh runs without Indexed. To search the source code, run
`indexed index update` from the checkout, then `indexed index search "folder sync"`.

You need Node.js 24 or later and the Rust toolchain in `rust-toolchain.toml`. Run `task check`
before you open a pull request. It selects the CI checks for your changes. The full suite
needs macOS. Run `node scripts/check.mjs --all` to run it. The sync engine
exists in Rust and in Node.js, and one test suite runs against both. See
[parity checks](docs/operators/rust-parity.md). Conventions are in [AGENTS.md](AGENTS.md).

## License

[Apache-2.0](LICENSE)
