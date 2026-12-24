# Mesh

<img src="crates/meshed-menu-bar/ui/icon.svg" alt="Mesh icon" width="96" align="right" />

Mesh keeps a local Git folder and two remotes in sync. You can edit files locally while someone else merges a pull request on either remote. On the next successful cycle, the local branch, `origin`, and `mirror` all contain that work at the same commit.

## How syncing works today

The Node.js CLI and the native Rust CLI implement the same version 1 sync workflow. A normal sync invocation runs one cycle. On macOS, a per-user LaunchAgent can run it every 15 minutes while you’re logged in and the Mac is awake.

1. Fetch the configured branch from both remotes and validate both tips. If either fetch fails, the cycle stops for that repository before creating a commit.
2. Save eligible local changes using the repository’s ignore rules, commit hooks, and signing policy. If a file has overlapping staged and unstaged changes, Mesh stops so you can choose what to keep.
3. Merge the captured `origin` tip, then the captured `mirror` tip. If a merge conflicts, Mesh leaves the files and Git merge state available for resolution and skips both pushes.
4. Push the resulting commit to each destination independently. If `origin` accepts it and `mirror` rejects it, Mesh reports the failure and keeps the accepted work. The next cycle fetches both tips again.

If one repository fails, Mesh continues with the others and exits with a nonzero status. An occupied sync lock can produce a successful exit with a skipped run. Check the per-destination results to confirm delivery. [Operations and recovery](docs/operators/operations.md)

## Where Mesh is going

These features are planned. They don’t ship in the current release.

- **Folder backup:** back up an ordinary folder to one or more Git locations, with private GitHub as the default. The folder itself needs no Git setup.
- **Your existing repositories too:** repositories that Mesh syncs today can be enrolled in place. They keep their remotes, hooks, signing and pull requests.
- **File access for agents:** read and change granted files in folders and repositories through the CLI and MCP. A public, signed-in gateway will use the live folder when the computer is reachable and the backup otherwise.
- **Automatic conflict resolution:** combine edits where possible and keep both versions where not. This is on for enrolled folders and optional for repositories. Without it, a repository still stops on a conflict.
- **Status at a glance:** a macOS menu bar and a small terminal UI, both read-only. One CLI handles all configuration.

[Product direction](docs/spec/product.md#direction) · [Delivery order](docs/spec/plan.md#feature-sequence) · [Conflict rules](docs/spec/tech-conflicts.md)

The [macOS menu bar preview](packaging/macos/README.md) can be built and tested with a matching daemon in an isolated account. It is separate from the Homebrew CLI.

## Configure and run

From the repository root, validate the included example with Node.js 24 or newer. This command checks the configuration schema without accessing the example repository or contacting its remotes.

```sh
node repo-sync.mjs --config ./repos.brain.json --check
```

For a local trial, copy the example to a private location outside the checkout. Set the repository ID, absolute path to a disposable Git working folder, attached branch, commit message, and expected URLs for its `origin` and `mirror` remotes. The second example shows how to group changes by directory within one repository entry. [Full configuration example](repos.brain.json) · [Grouped repository entry](repos.agents.example.json)

Replace the paths below with your trial configuration and private state and log directories. A dry run checks local state and change eligibility. It uses temporary locks, validation storage, and logs. A dry run leaves remote reachability, authentication, and signing untested.

```sh
node repo-sync.mjs --config /absolute/path/repos.json \
  --state-dir /absolute/path/state --log-dir /absolute/path/logs --dry-run
```

**Running the Node CLI or the compatibility binary `meshed` without arguments loads the default configuration at `~/.config/repo-sync/repos.json` and can commit, merge, and push every configured repository.** Review the pending changes and destinations before a normal run. Pass `--repo ID` to select one repository. Both CLIs support the same version 1 options. The operations guide covers LaunchAgent setup, SSH-agent selection, logs, and recovery. [Operator guide](docs/operators/operations.md)

The Rust source build also supports [local daemon commands](docs/operators/cli.md). Run `mesh` for help or `mesh help repo` for repository actions. Open the read-only terminal dashboard with `mesh tui --runtime "$RUNTIME"`. Press `?` for shortcuts and `q` to quit. Daemon commands require an explicit runtime directory. They leave the version 1 schedule unchanged.

<a id="development"></a>

## Install

```sh
brew install LennardZuendorf/tap/mesh
```

Check the [release notes](https://github.com/LennardZuendorf/mesh/releases) for the commands in your package. Older releases provide only `meshed`. The current source builds both `mesh` and `meshed`. Installing changes nothing else: run `meshed --config PATH --check` before the first sync, because `meshed` without a mode fetches, commits, merges and pushes every configured repository.

## Build and verify

The full checks use macOS, Node.js 24 or newer, `/usr/bin/git`, and the toolchain pinned in `rust-toolchain.toml`. Run these commands from the repository root. Cargo uses the checked-in lockfile. The Node CLI uses only built-in modules.

```sh
node --check repo-sync.mjs
node --check repo-sync.test.mjs
env -u MESHED_ENGINE -u MESHED_BIN node --test repo-sync.test.mjs
cargo build --workspace --locked
MESHED_ENGINE=rust node --test repo-sync.test.mjs
cargo test --workspace --locked
python3 tests/cli-daemon.py target/debug/mesh target/debug/meshed-daemon
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The shared tests use disposable working folders and local bare remotes. The Rust run uses `target/debug/meshed` by default. Set `MESHED_BIN` to the absolute executable path if you use a custom Cargo target directory. You can also use the built executable in place of `node repo-sync.mjs` in the configuration examples above. [Parity checks and platform limits](docs/operators/rust-parity.md)

**When GitHub Actions is unavailable.** `task verify -- --pr <n>` ([docs/verification.md](docs/verification.md)) runs the gate on the machine that invokes it and publishes `vm/lint`, `vm/tests`, `vm/cli`, `vm/homebrew` and `vm/secret-scan` as commit statuses on a pull request's head SHA. A check that did not run posts `pending`, never `success`.

## Repository guide

| Path | Contents |
| --- | --- |
| [meshed-core](crates/meshed-core) | Rust configuration, Git processes, locks, change validation, and reconciliation |
| [meshed-cli](crates/meshed-cli) | Rust CLI, read-only terminal dashboard and LaunchAgent rendering |
| [repo-sync.mjs](repo-sync.mjs) and [repo-sync.test.mjs](repo-sync.test.mjs) | Node engine and shared integration suite |
| [Product spec](docs/spec/product.md) and [operations contract](docs/spec/tech-operations.md) | Product direction, sync guarantees, recovery, and release gates |

The durable spec lives in `docs/spec/`. Run `vibe-spec root` to locate it and `vibe-spec validate` to check it. Feature designs and implementation plans live under `docs/superpowers/{specs,plans}/` on their implementation branches. [Spec entry point](SPEC.md)
