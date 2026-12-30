# Mesh

<img src="docs/assets/icon.svg" alt="" width="96" align="right">

**Sync folders in both directions, keep file history and restore earlier versions.**

[![release](https://img.shields.io/github/v/release/LennardZuendorf/mesh?sort=semver&label=release&labelColor=2A2A30&color=5B8DEF)](https://github.com/LennardZuendorf/mesh/releases/latest)
[![ci](https://img.shields.io/github/actions/workflow/status/LennardZuendorf/mesh/ci.yml?branch=main&label=ci&labelColor=2A2A30)](https://github.com/LennardZuendorf/mesh/actions/workflows/ci.yml)
[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5C5C66?labelColor=2A2A30)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Restore](#restore) · [GitHub App](docs/github-app.md) · [Repository sync](#repository-sync) · [Docs](#documentation)

Mesh keeps your files in their usual folders. Save a note on your laptop or push an
edit from another clone. Mesh tracks both changes and shows which version reached
each destination. Git stores the history outside your folders.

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

Already syncing a Git working tree with `origin` and `mirror`? Keep using
[repository sync](#repository-sync). Never run two writers on the same folder.

## Install

Download the [release archive and SHA256SUMS](https://github.com/LennardZuendorf/mesh/releases/latest)
for Apple silicon macOS or Linux (arm64 or x86_64). Verify the archive checksum,
extract it into a new directory and keep all four executables together. From
that directory, run the following in each terminal you use for the trial.

```sh
export PATH="$PWD:$PATH"
mesh --version
mesh help
```

Use v0.3.1 or later for folder sync. The archive includes the `mesh` client,
`meshed-daemon` background service, `mesh-identity` helper and `meshed` repository
sync command. You also need Git at `/usr/bin/git`. Installing the files leaves
your existing schedule unchanged.

If you installed with Homebrew, check the version first. The v0.2.1 formula
only supports repository sync. Use the release archive if your tap still
provides that version. The [macOS menu bar](packaging/macos/README.md) is a
separate preview.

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

Use `meshed` for an existing Git working tree with exactly two remotes,
`origin` and `mirror`. This mode uses your Git configuration, signing, hooks
and ignore rules. It never force-pushes, rebases or resolves conflicts for you.

> [!WARNING]
> Running `meshed` without arguments starts a live sync for every repository in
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
awake. `meshed --render-launch-agent` prints the file. Start it only after a manual run has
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
