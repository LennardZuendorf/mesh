<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/icon-light.svg">
  <img src="docs/assets/icon.svg" width="72" height="72" alt="">
</picture>

# Mesh

**Keep your files where you work. Choose where their history lives.**

[Start](#quick-start) · [Data Mesh](#data-mesh) · [Status](#status) · [Restore](#restore) · [Repository sync](#repository-sync) · [Build](#build-from-source)

</div>

Your **Data Mesh** brings together the folders and repositories you choose,
their history and the tools you authorize. In the development build, you can
save your notes and a project to the same destination, compare versions and
restore either folder independently. Mesh keeps Git metadata outside ordinary
folders and leaves an existing repository’s Git setup alone.

Two planned features will work with those same folders.

- [**File MCP**](https://github.com/LennardZuendorf/mesh/issues/8) will let you give a local tool permission to search your notes without giving it access to your project.
- [**File Bridge**](https://github.com/LennardZuendorf/mesh/issues/12) will connect authorized remote clients to your live files. When your computer is offline, they’ll be able to read the primary copy.

<p align="center">
  <img src="docs/assets/backup.svg" width="520" alt="Mesh saves working files locally even while offline, then sends each version to the primary and any copies. It verifies each destination separately.">
</p>

**Private backups are readable by the provider and anyone with access.**
Adding a copy can share old versions of files you’ve since deleted.
Review the destination and the history it will receive before confirming.

## Quick start

**[Homebrew v0.2.1](https://github.com/LennardZuendorf/mesh/releases/tag/v0.2.1) · Repository sync · macOS and Linux**

For ordinary folders, start with [Data Mesh](#data-mesh). It needs
the development build. The released CLI is called `meshed`.

**1. Install Mesh.** Installation leaves your repositories and schedule alone.

```sh
brew install LennardZuendorf/tap/mesh
meshed --version
```

Look for `meshed 0.2.1`. See the [release verification](docs/releases/2026-12-25-backup-prerequisites.md)
or download the [release archives and checksums](https://github.com/LennardZuendorf/mesh/releases).

**2. Check the example.** From this checkout, validate the [sample configuration](repos.brain.json).
This checks the file without contacting either remote.

```sh
meshed --config ./repos.brain.json --check
```

**3. Try a dry run.** Copy the example to a private directory. Set the ID,
absolute path to a disposable repository, checked-out branch, commit message
and expected URLs for `origin` and `mirror`. Substitute your own paths below.

```sh
meshed --config /absolute/path/repos.json \
  --state-dir /absolute/path/state --log-dir /absolute/path/logs --dry-run
```

Check the proposed changes and destinations. A dry run uses temporary locks,
validation storage and logs. It leaves network access, signing and authentication
untested. **Running `meshed` without arguments can commit, merge and push every
repository in `~/.config/repo-sync/repos.json`.** See [repository sync](#repository-sync)
before running a live cycle.

<a id="folder-backup"></a>

## Data Mesh

Start with version history and backup. Adding a folder lets Mesh save its
files. File MCP and File Bridge will each require separate permission.

[Build from source](#build-from-source) and follow the [local daemon setup](docs/operators/folder-backup.md).
Keep `RUNTIME` set in the shell where you run `mesh`. This example uses a GitHub
owner called `alex`. Substitute your own owner.

**1. Choose a destination.** Give it a name, choose the GitHub owner and check
the account from your existing GitHub CLI sign-in. Credentials stay in the
credential store or SSH agent.

```sh
mesh destination preview home --owner alex --runtime "$RUNTIME"
```

Check the owner and account. Set `ID` and `REV` to the preview ID and revision
shown by Mesh. Each change needs its own retry key.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key add-home --runtime "$RUNTIME"
```

**2. Preview the folder.** Select `~/Documents/Notes`, a primary destination
and any copies. Check the exact storage locations, who can read them and which
files Mesh will exclude or hold back. Stop after the preview to cancel.

```sh
mesh backup preview "$HOME/Documents/Notes" --primary home --exclude cache --runtime "$RUNTIME"
```

Update `ID` and `REV` from **this folder preview**. Inspect the file list
before accepting access.

```sh
mesh backup details --preview "$ID" --runtime "$RUNTIME"
```

**3. Enable backup.** After confirmation Mesh can create a private GitHub
repository for Notes. Select the same destination for your next folder to
give it separate storage. File backup never applies incoming changes to your
working files.

```sh
mesh backup enable --preview "$ID" --revision "$REV" --key add-notes --access --runtime "$RUNTIME"
mesh backup list --runtime "$RUNTIME"
```

<details>
<summary>What does a backup preserve?</summary>

Mesh saves file contents, names and executable flags. It skips Git metadata
and excluded paths. For an existing repository, select its working tree root.
A file held back by a size limit can still have an older saved version.
Run `mesh backup issues "$SOURCE" --runtime "$RUNTIME"` to see affected paths.
You can [change exclusions](docs/operators/cli.md#change-exclusions) later
without losing history.
Empty directories, ownership, timestamps and extended attributes are outside
the backup. See [capture limits](docs/operators/folder-backup.md#capture-limits).

</details>

## Status

The [macOS menu bar beta](packaging/macos/README.md) shows delivery reports
from the existing 15-minute schedule. Build the local DMG with
`python3 packaging/macos/build.py --scheduled`. The app reads local reports
and never runs sync. The separate daemon preview is for isolated testing.

Use the private runtime directory from setup. Check once, watch for changes
or open the read-only dashboard.

```sh
mesh status show --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME"
mesh tui --runtime "$RUNTIME"
```

**Saved locally** means a version is on this computer. **Verified** means
Mesh read the expected version back from that destination. Compare the time
and version for each. A copy can be current while the primary needs a new
sign-in. Reconnect the same account to resume delivery.

Closing the dashboard leaves the daemon running. See the [CLI guide](docs/operators/cli.md)
for keyboard shortcuts, JSON output and reconnect behavior, or try the
[macOS menu bar preview](packaging/macos/README.md).

## Restore

Choose a source, version and location. Compare the files first, then restore
into a new directory so you can inspect the result. Keep an up-to-date recovery
record away from this computer. It identifies the storage and version you can
recover if you lose the local history. Use the source ID from `mesh backup list`
and a full version ID from the history.

```sh
mesh backup history "$SOURCE" --runtime "$RUNTIME"
mesh backup compare "$SOURCE" --other "$VERSION" --runtime "$RUNTIME"
mesh backup restore "$SOURCE" --version "$VERSION" --to "$HOME/Notes-restored" --key restore-notes --runtime "$RUNTIME"
```

See [Recovery and restore](docs/operators/folder-backup.md#recovery-and-restore)
for restoring from a copy, recovering on a new computer or undoing an edit in place.

## Repository sync

Use sync when you want incoming changes applied to your working tree. Review
the [dry run](#quick-start) before removing `--dry-run`. Pass `--repo ID` to
select one repository. You can [group changes by directory](repos.agents.example.json).

<details>
<summary>What happens during a sync?</summary>

1. Mesh fetches and validates both configured branch tips. If either fetch fails, it stops before committing.
2. It saves eligible changes using the repository’s ignore rules, hooks and signing policy. Overlapping staged and unstaged edits require your attention.
3. It merges the captured `origin` tip, then `mirror`. A conflict leaves Git’s merge state intact for you to resolve and blocks both pushes.
4. It pushes to each remote independently. If one fails, the other keeps its accepted work. The next cycle fetches both tips again.

</details>

Other repositories can still succeed when one fails. A busy lock can skip a
cycle with a successful exit. Check individual results in the [operations and
recovery guide](docs/operators/operations.md). The Node.js CLI uses the same
version 1 workflow. Substitute `node repo-sync.mjs` for `meshed` in the checks above.

<a id="development"></a>
<a id="build-and-verify"></a>

## Build from source

Use the [pinned Rust toolchain](rust-toolchain.toml) and `/usr/bin/git`.
From the repository root, build and check the command list.

```sh
cargo build --workspace --locked
export PATH="$PWD/target/debug:$PATH"
command -v mesh
mesh --help
```

The full checks require macOS and Node.js 24 or newer. Run `task check` to
select checks for your changes or `node scripts/check.mjs --all` for the
complete suite. See the [selection rules](scripts/changes.mjs) and
[parity checks](docs/operators/rust-parity.md) for platform limits.

The [roadmap](https://github.com/LennardZuendorf/mesh/issues/14) tracks planned
work. The [project spec](SPEC.md) covers [product decisions](docs/spec/product.md)
and [delivery gates](docs/spec/plan.md#feature-sequence).
