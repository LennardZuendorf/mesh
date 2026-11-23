# Meshed

Meshed synchronizes a Git working folder with two configured remotes. It fetches both histories, saves eligible local edits, reconciles the captured tips, and pushes the same resulting commit to `origin` and `mirror`.

The native Rust CLI now implements the version 1 sync engine alongside the existing Node CLI. The daemon, daily checkpoint history, file MCP and Tauri menu bar application remain planned. The installed service remains a separate Node deployment.

## Safety

Meshed preserves hooks, signing, ignored files and independent remote history. It refuses ambiguous staged/unstaged versions, unsafe repository state and custom branch merge strategies. Conflicts preserve files and Git operation state for manual recovery. Failed pushes retain accepted commits for the next cycle.

**Running either CLI without explicit options loads the installed configuration and can create commits, merge histories and push real repositories. Use disposable repositories for development.**

<a id="development"></a>

## Build and verify

The combined checks below require macOS (the shared LaunchAgent tests use `/usr/bin/plutil`), Node.js 24 or newer, `/usr/bin/git`, and the Rust toolchain pinned in `rust-toolchain.toml`. Cargo uses the checked-in lockfile; no npm packages are required.

```sh
git clone https://github.com/LennardZuendorf/meshed.git
cd meshed
node --check repo-sync.mjs
node --check repo-sync.test.mjs
node --test repo-sync.test.mjs
cargo build --workspace --locked
MESHED_ENGINE=rust node --test repo-sync.test.mjs
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The shared integration suite runs against disposable repositories and local bare remotes. JavaScript is the default; `MESHED_ENGINE=rust` selects `target/debug/meshed`. Set `MESHED_BIN` to an absolute executable path for a custom Cargo target directory. See [parity verification and filesystem limits](docs/operators/rust-parity.md).

## Configure and run

Use the version 1 schema in [repos.brain.json](repos.brain.json) and [repos.agents.example.json](repos.agents.example.json) as installation references. Replace their machine-specific paths, identity and remote URLs with reviewed values. Keep active configuration and credentials outside this repository.

Both CLIs accept `--config`, `--state-dir`, `--log-dir`, `--repo`, `--check`, `--dry-run` and `--render-launch-agent`.

```sh
# Validate an explicitly selected configuration.
./target/debug/meshed --config /absolute/path/repos.json --check

# Inspect local eligibility without contacting remotes.
./target/debug/meshed --config /absolute/path/repos.json \
  --state-dir /absolute/path/state --log-dir /absolute/path/logs --dry-run
```

`--check` validates configuration only. `--dry-run` checks local repository state and candidate eligibility. It writes diagnostic logs, owned locks and disposable validation storage, but does not fetch, merge, commit or push. Neither mode proves remote reachability, authentication or signing.

A normal run omits `--check` and `--dry-run`. Review pending changes and configured destinations before enabling it. One repository failure does not prevent other entries from running; any repository or remote failure yields a nonzero exit. An occupied coordination lock reports a successful skip, which does not prove synchronization.

See the [operations guide](docs/operators/operations.md) for the Node installation, fifteen-minute LaunchAgent, SSH-agent pinning, logs and recovery. Installation, scheduler changes and live migration require separate release approval. Source publication does not activate the Rust engine.

## Architecture and direction

- [Product](docs/spec/product.md), [technical contract](docs/spec/tech.md) and [operations contract](docs/spec/tech-operations.md) define current behavior and safety requirements.
- [Delivery state](docs/spec/plan.md) separates implemented source from future features and live release gates.
- [Design language](docs/spec/design.md) defines the approved cyberpunk direction for the planned desktop. The circuit M concept is reference material; production icons and accessibility acceptance remain future work.
- [Rust source release](docs/releases/2026-11-21-rust-parity.md) records this publication scope. [Recovery evidence](docs/releases/2026-10-30-sync-recovery.md) records the earlier Node deployment.

`repo-sync.mjs` is the Node engine. `crates/meshed-core` owns native configuration, Git processes, exclusion, candidate validation and reconciliation. `crates/meshed-cli` owns native CLI orchestration and LaunchAgent rendering. `repo-sync.test.mjs` exercises both engines.

## Specification workflow

The existing `.vibe/spec.json` selects the flat root at `docs/spec/`. Resolve it with `vibe-spec root`; use `vibe-spec lessons-for <tags>`, `vibe-spec validate` and `vibe-spec check-drift --pre-merge`. Existing workflow defaults remain unchanged.

Durable decisions live in the root spec. Detailed feature designs/plans belong in `docs/superpowers/{specs,plans}/` on their implementation branches. Six unfinished proposal pairs remain preserved locally outside this publication; their stable feature/unit IDs and approval state remain authoritative. [SPEC.md](SPEC.md) is the compatibility entrypoint. Earlier root plans, activation and integration notes remain historical evidence.
