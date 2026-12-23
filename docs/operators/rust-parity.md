# Rust sync engine parity

The native `meshed` CLI implements the version 1 Git sync workflow. It replaced the Node CLI in the [installed macOS service](../releases/2026-12-09-rust-cli.md). The Node CLI remains in source as the parity reference. Both engines use the same Git executable, configuration shape, repository checks and reconciliation order.

## Run the checks

From the repository root, use Node 24 or newer, `/usr/bin/git` and the Rust toolchain pinned in `rust-toolchain.toml`.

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

The test harness selects JavaScript by default and looks for Rust at `target/debug/meshed`. Set `MESHED_BIN` to the absolute binary path when building into a custom Cargo target directory. Unknown engines and missing Rust binaries fail before fixture setup. The harness supplies an isolated home, explicit configuration, state and log paths, and disposable local Git remotes.

LaunchAgent tests parse the program arguments. JavaScript uses the canonical Node executable and script. Rust uses the canonical native executable. Both retain the config, state and log arguments, the 900-second interval and the configured SSH socket.

## Verification on 2026-11-20

Source baseline `dd7cf68014ffa5f75657140fbfb3b2ace938867c`. Tested on arm64 macOS with Node 24.15.0, Apple Git 2.54.0 and Rust 1.99.1. Cargo's edition 2024 workspace uses resolver 3 and the dependency versions in `Cargo.lock`. See the [Rust release](https://blog.rust-lang.org/2026/10/15/Rust-1.99.1/) and [Cargo resolver documentation](https://doc.rust-lang.org/stable/edition-guide/rust-2024/cargo-resolver.html).

| Check | Result |
|---|---|
| Untouched Node baseline | 55 passed |
| Shared suite, JavaScript default | 58 passed, 0 failed, 0 skipped |
| Shared suite, Rust selected | Same 58 cases, 0 failed, 0 skipped |
| Rust workspace tests | 41 passed |
| Node syntax, Cargo build, formatting and Clippy with warnings denied | Exit 0 |

The shared suite preserves all 55 pre-port scenarios and adds three selector tests. The Rust-specific checks exercise config and LaunchAgent output, owned locks, process group cleanup, dry-run immutability, byte-preserving Git I/O, grouped index protection and upstream PR ancestry. An added regression proves that a path with a symlink and a parent segment cannot silently select a different checkout.

The selector, config, runtime and reconciliation tests recorded failures before their implementations were wired. The ambiguous-root test reproduced a dry run accepted in a different checkout in the first port and verified rejection after the guard.

The final Rust run used `MESHED_ENGINE=rust` and `MESHED_BIN=/private/tmp/meshed-parity-bin.RaB2ie/meshed`. This snapshot of the locked offline build had SHA-256 `642f90d0422b02c46e5ea7ca24cb73f8d830b13806c97a8f6a7db2399b047753` before and after the run. The JavaScript run used `repo-sync.mjs` from the source baseline. Both ran the exact same ordered set of test names. A separate build and two smoke tests verified selection from `target/debug/meshed`.

APFS returned `EILSEQ` when the two native worktree cases tried to create invalid UTF-8 filenames. Those branches returned early. The real Git `mktree -z` and `ls-tree -rz` round trip and raw candidate parsing verified byte preservation on this host. Run the Rust workspace suite on a filesystem that permits those filenames to exercise the full worktree cases.

Deployment and scheduled execution require the separate [release verification](../spec/tech-operations.md#release-and-observed-status).

## Publication verification on 2026-11-21

The publication candidate retained the same source baseline and ran both Node syntax checks, the full shared suite with JavaScript selected (58 passed, 0 failed, 0 skipped), and the same ordered 58 case names with Rust selected (58 passed, 0 failed, 0 skipped). The Rust shared suite ran from the exact publication snapshot with an explicit native executable path.

The locked offline workspace build, all 41 Rust tests, formatting and Clippy with warnings denied exited 0. The shared native executable SHA-256 was `156863aa45ba4ba3d1720e812f8ff293c1e06767939696b8ed81e788a50adb87`. The filesystem limitations described above still apply. Snapshot spec validation, pre-merge drift, local Markdown links and whitespace checks passed. The development checkout retains unfinished proposals, so its own pre-merge drift gate continues to reject those artifacts; the validated publication excludes them without promotion or deletion.
