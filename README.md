# Mesh

<img src="docs/assets/icon-512.png" alt="Mesh icon" width="96" align="right" />

Mesh keeps a local Git folder and two remotes in sync. You can edit files locally while someone else merges a pull request on either remote. On the next successful cycle, the local branch, `origin`, and `mirror` all contain that work at the same commit.

## How syncing works today

The Node.js CLI and the native Rust CLI implement the same version 1 sync workflow. A normal sync invocation runs one cycle. On macOS, a per-user LaunchAgent can run it every 15 minutes while you’re logged in and the Mac is awake.

1. Fetch the configured branch from both remotes and validate both tips. If either fetch fails, the cycle stops for that repository before creating a commit.
2. Save eligible local changes using the repository’s ignore rules, commit hooks, and signing policy. If a file has overlapping staged and unstaged changes, Mesh stops so you can choose what to keep.
3. Merge the captured `origin` tip, then the captured `mirror` tip. If a merge conflicts, Mesh leaves the files and Git merge state available for resolution and skips both pushes.
4. Push the resulting commit to each destination independently. If `origin` accepts it and `mirror` rejects it, Mesh reports the failure and keeps the accepted work. The next cycle fetches both tips again.

If one repository fails, Mesh continues with the others and exits with a nonzero status. An occupied sync lock can produce a successful exit with a skipped run. Check the per-destination results to confirm delivery. [Operations and recovery](docs/operators/operations.md)

## Planned status clients

The next architectural step after Rust parity is one long-running, per-user Rust daemon. It will own the repository registry, Git work, and schedule. Its first clients will be two read-only views of the same status feed.

| Surface | What you’ll see |
| --- | --- |
| macOS menu bar (Tauri) | An icon signals that a repository needs attention. Open the menu to see the affected repository and destination, and when delivery was last verified. |
| Terminal UI | Select a repository to see its current sync phase, the result for each destination, and the reason a delivery failed. |

If only `mirror` rejects a push, the menu bar will flag the repository and the terminal will show which push succeeded. After sleep or a lost connection, both views will mark the previous observation as stale until the daemon supplies a fresh snapshot. Closing both clients will leave the current run and the next scheduled cycle intact.

The status clients come immediately after the daemon and registry. Daily history, file-management MCP, desktop controls, and a reviewed cutover follow in that order. [Delivery milestones](docs/spec/plan.md#feature-sequence) · [Technical contract](docs/spec/tech.md#planned-application-architecture) · [Design language](docs/spec/design.md)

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

**Running either CLI without arguments loads the default configuration at `~/.config/repo-sync/repos.json` and can commit, merge, and push every configured repository.** Review the pending changes and destinations before a normal run. Pass `--repo ID` to select one repository. Both CLIs support the same options. The operations guide covers LaunchAgent setup, SSH-agent selection, logs, and recovery. [Operator guide](docs/operators/operations.md)

<a id="development"></a>

## Install

```sh
brew install LennardZuendorf/tap/mesh
```

This installs the native `meshed` CLI on macOS and Linux. Release archives and `SHA256SUMS` are on the [releases page](https://github.com/LennardZuendorf/mesh/releases). Installing changes nothing else: run `meshed --config PATH --check` before the first sync, because `meshed` without a mode fetches, commits, merges and pushes every configured repository.

## Build and verify

The full checks use macOS, Node.js 24 or newer, `/usr/bin/git`, and the toolchain pinned in `rust-toolchain.toml`. Run these commands from the repository root. Cargo uses the checked-in lockfile. The Node CLI uses only built-in modules.

```sh
node --check repo-sync.mjs
node --check repo-sync.test.mjs
env -u MESHED_ENGINE -u MESHED_BIN node --test repo-sync.test.mjs
cargo build --workspace --locked
MESHED_ENGINE=rust node --test repo-sync.test.mjs
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The shared tests use disposable working folders and local bare remotes. The Rust run uses `target/debug/meshed` by default. Set `MESHED_BIN` to the absolute executable path if you use a custom Cargo target directory. You can also use the built executable in place of `node repo-sync.mjs` in the configuration examples above. [Parity checks and platform limits](docs/operators/rust-parity.md)

**When GitHub Actions is unavailable.** `task verify -- --pr <n>` ([docs/verification.md](docs/verification.md)) runs the gate on the machine that invokes it and publishes `vm/lint`, `vm/tests`, `vm/cli`, `vm/homebrew` and `vm/secret-scan` as commit statuses on a pull request's head SHA. A check that did not run posts `pending`, never `success`.

## Repository guide

| Path | Contents |
| --- | --- |
| [meshed-core](crates/meshed-core) | Rust configuration, Git processes, locks, change validation, and reconciliation |
| [meshed-cli](crates/meshed-cli) | Rust command-line entry point and LaunchAgent rendering |
| [repo-sync.mjs](repo-sync.mjs) and [repo-sync.test.mjs](repo-sync.test.mjs) | Node engine and shared integration suite |
| [Product spec](docs/spec/product.md) and [operations contract](docs/spec/tech-operations.md) | Product direction, sync guarantees, recovery, and release gates |

The durable spec lives in `docs/spec/`. Run `vibe-spec root` to locate it and `vibe-spec validate` to check it. Feature designs and implementation plans live under `docs/superpowers/{specs,plans}/` on their implementation branches. [Spec entry point](SPEC.md)
