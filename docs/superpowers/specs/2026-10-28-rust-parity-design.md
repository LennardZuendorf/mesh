---
type: feature-design
feature: rust-parity
parent: ../../spec/product.md
updated: 2026-11-01
---

# Rust parity — Design

**Plan:** [rust-parity implementation plan](../plans/2026-10-28-rust-parity.md).

## Product intent

**Parent:** [../../spec/product.md](../../spec/product.md)  
**Architecture:** [#technical-design](#technical-design)  
**Plan:** [../plans/2026-10-28-rust-parity.md](../plans/2026-10-28-rust-parity.md)

## Scope

| | |
|---|---|
| **Owns** | `crates/meshed-core`, `crates/meshed-cli`, Rust core and CLI tests, parity adapter in `repo-sync.test.mjs`, workspace manifest/lockfile and Rust CLI documentation |
| **Does not own** | Daemon scheduling, registry or IPC, ordered v2 targets, checkpoint/daily-history mode, MCP, Tauri, installation, live configuration or scheduler cutover |

## Requirements

### Requirement: R1 — Engine selection MUST preserve JavaScript as the default and expose explicit Rust selection.

#### Scenario: Select an engine

- **GIVEN** the existing disposable test fixture.
- **WHEN** the suite runs without `MESHED_ENGINE`, it selects JavaScript; when `MESHED_ENGINE=rust`, it selects the compiled Rust CLI with the same fixture/config/state/log paths.
- **THEN** it reports engine-specific failures without fallback.

Every service invocation uses the selected engine, including tests with custom Git environment variables. Unknown selectors and missing Rust binaries fail before a fixture operation. Preserve every scenario in the current suite; its size is not a fixed historical target.

### Requirement: R2 — Rust MUST strictly validate v1 configuration and support Unix filename bytes end to end.

#### Scenario: Validate configuration and paths

- **GIVEN** invalid configuration, unsafe roots, or NUL in a configured path.
- **WHEN** Rust validates invalid input.
- **THEN** it rejects before Git writes.
- **GIVEN** a valid Unix filename with non-UTF-8 bytes.
- **WHEN** Rust discovers, validates, commits or reconciles it.
- **THEN** it preserves exact bytes through `OsString` and literal NUL-delimited protocols; NUL cannot occur in a POSIX filename.

### Requirement: R3 — Candidate saves MUST preserve staged content and validate the whole candidate before repository mutation.

#### Scenario: Prepare a candidate

- **GIVEN** staged, unstaged, untracked, ignored, grouped or nested-repository content.
- **WHEN** Rust plans a save.
- **THEN** it rejects staged/unstaged overlap, preserves staged versions/ignored files, uses exclusive regular temp files/private index/object storage, and rejects gitlinks before changing the real index or HEAD.

Partition tracked updates into `git add -u` and eligible additions into `git add -A`, using the relevant private or real index. Preserve already-staged deletions and tracked changes beneath ignored parents. Use `lstat` to refuse recreated staged deletions, including dangling symlinks, before candidate validation, before each group's staging and immediately before its selected commit. An earlier hook may recreate a later group's path. Preservation assertions inspect the actual index separately from Git's `commit --only` temporary index.

### Requirement: R4 — The v1 engine MUST preserve configured Git policy and reconciliation order.

#### Scenario: Reconcile v1 remotes

- **GIVEN** a configured repository.
- **WHEN** Rust syncs.
- **THEN** it removes inherited Git routing, locks before planning reads, preserves hooks/signing/SSH agent, attempts both fetches before saving/merging, validates captured tips, merges origin then mirror, disables rerere replay, rejects unsafe `mergeOptions`, protects ignored files and fast-forward pushes only.

### Requirement: R5 — Failures MUST preserve work and block unsafe publication.

#### Scenario: Preserve failed operations

- **GIVEN** a hook, signing, fetch, merge, push, conflict or concurrent-edit failure.
- **WHEN** Rust returns.
- **THEN** it preserves work, index, Git operation markers and created commits; it never auto-aborts, resets, rebases, autostashes, chooses conflict content or pushes after an incomplete barrier.

### Requirement: R6 — The Rust CLI MUST preserve v1 observable behavior without reading live defaults in tests.

#### Scenario: Run compatible CLI commands

- **GIVEN** `--help`, `--check`, `--dry-run`, repository selection, launch-agent rendering or normal invocation.
- **WHEN** the Rust CLI runs with explicit fixture paths.
- **THEN** exit status/output preserve the current v1 contract and tests never read the live default config.

LaunchAgent `ProgramArguments` names the selected engine: canonical absolute Node plus script for JavaScript, or the canonical absolute Rust CLI alone for Rust, followed by the same explicit config/state/log flags. Preserve label, 900-second interval, log destinations, SSH environment and valid plist output. Adapt only the executable-specific harness assertion; do not introduce a Node shim for Rust.

## Technical design

**Parent:** [../../spec/tech.md](../../spec/tech.md)  
**Requirements:** [#product-intent](#product-intent)  
**Plan:** [../plans/2026-10-28-rust-parity.md](../plans/2026-10-28-rust-parity.md)

### Owned layout

| Path | Contract |
|---|---|
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | Edition 2024, resolver 3; resolve a supported stable toolchain and compatible dependencies from official documentation in the first approved scaffold, record the verified `rust-version` and pin the toolchain/lockfile |
| `crates/meshed-core/src/config.rs` | `validate_config(Value) -> Result<Config, ConfigError>`; strict v1 allowlists and path/config validation |
| `crates/meshed-core/src/types.rs` | Core newtypes `CanonicalRoot(PathBuf)`, `DeviceId(String)`, `OperationId(String)`, `TargetId(String)` |
| `crates/meshed-core/src/locks.rs` | `acquire_lock(path: &Path) -> Result<LockGuard, LockError>`; exclusive regular lock creation and owned cleanup |
| `crates/meshed-core/src/git.rs` | Public `GitRunner`, `ProcessGitRunner`, `OperationContext`, `GitOutput`, `GitError`, and `run_git` APIs below; clean inherited Git routing, bounded child lifecycle, process-group kill and reap |
| `crates/meshed-core/src/preflight.rs` | `preflight(repo, git) -> Result<RepoSnapshot, PreflightError>`; canonical root, index/operation/branch/remote checks under lock |
| `crates/meshed-core/src/candidate.rs` | `changed_paths(...) -> Result<Vec<OsString>, PathError>` and `validate_candidate(...)`; lossless Unix filename bytes, NUL protocol, stable byte ordering, private index/object validation |
| `crates/meshed-core/src/legacy.rs` | `sync_repository(config, options) -> Result<SyncReport, SyncError>`; v1 save, origin-then-mirror reconcile, and push behavior |
| `crates/meshed-core/tests/{safety,reconciliation}.rs` | Disposable core conformance and Unix-byte filename tests |
| `crates/meshed-cli/tests/cli.rs` | Rust CLI integration tests with explicit fixture configuration |
| `crates/meshed-cli/src/main.rs` | Parse compatible flags, resolve explicit config/state/log overrides, expose check/dry-run/render/run |
| `repo-sync.test.mjs` | Preserve every current scenario with JS as default; route every invocation through explicit `MESHED_ENGINE=rust` selection; adapt engine identity assertions only, without safety weakenings or skips |

### Decisions and boundaries

- Use the installed Git CLI for every Git operation. Keep hooks, signing, credential helpers, SSH transport, and agent socket behavior in actual child processes.
- Use serde/serde_json, Tokio/tokio-util, and process/runtime crate families; resolve exact compatible versions in the first approved scaffold after checking official docs. Do not add a Git library or download dependencies during planning.
- Carry raw `OsString` bytes from Git `-z` through sorting, candidate staging, commit/tree verification and pathspec input; render diagnostics as hex, never UTF-8 decode. NUL is the separator, not a POSIX filename byte, and is forbidden in config paths. Sort by raw bytes, use literal pathspec mode where supported, and filter the final empty field. Pass NUL-delimited stdin directly to `check-ignore` without global literal-pathspec mode. Rust-only fixtures prove invalid-UTF-8 names survive; shared safety assertions remain intact.
- Tokio `Command` uses a Unix process group; timeout kills and reaps descendants. Candidate index is exclusive mode `0600`; private object dir is `0700`; cleanup removes owned files only. Checks use explicit config, never live defaults. JS stays default; missing selected Rust binary fails without fallback.
- Preserve the configured timeout default of 120 seconds and integer range 1–300, the 16 MiB combined child-output bound, and SIGINT/SIGTERM child cleanup with exits 130/143. Occupied locks remain reported skips; command failures remain failures even when diagnostics use stdout.

### Version-1 acceptance contract

The current [running contracts](../../spec/tech.md) and [operations rules](../../spec/tech-operations.md) are the parity baseline. Keep strict key allowlists: top level `version`, `repos`, `commandTimeoutSeconds`, `sshAuthSock`; repository `id`, `path`, `branch`, `commitMessage`, `remotes`, `groups`; remote `name`, `url`; group `path`, `commitMessage`. Preserve duplicate/path/group validation and credential-free HTTPS URLs.

Acquire runner exclusion before reading write configuration and repository exclusion before planning reads. Preserve original lock device/inode/token authority on cleanup. Capture and validate both fetched histories before local commits; merge origin then mirror; preserve two-parent PR history from either destination. Attempt the second push after the first fails and retain accepted commits for retry. Dry-run may write external logs/locks/private candidate storage, but cannot fetch or change real refs, index, objects or destinations. Keep repository continuation, exit statuses and the existing check/skip/dry-run diagnostic phrases.

### Interfaces

`GitRunner::run`, `run_git`, and sync orchestration are asynchronous and awaited by callers. Define one Send-capable async trait boundary for Tokio tasks in core and reuse it rather than redeclaring it in later crates.

Core exports `Config`, `SyncOptions`, `SyncReport`, `validate_config`, `sync_repository`, `render_launch_agent`, `CanonicalRoot(PathBuf)`, `DeviceId(String)`, `OperationId(String)`, and `TargetId(String)`. `OperationContext { operation_id: OperationId, cancellation: CancellationToken }` is core-owned. `GitRunner::run(&self, repo: &Path, args: &[OsString], timeout: Duration, input: Option<&[u8]>, env: &[(OsString, OsString)], context: &OperationContext) -> Result<GitOutput, GitError>` and `run_git(runner: &impl GitRunner, repo: &Path, args: &[OsString], timeout: Duration, input: Option<&[u8]>, env: &[(OsString, OsString)], context: &OperationContext) -> Result<GitOutput, GitError>` retain raw output bytes/status; `ProcessGitRunner` implements the trait. Daemon holds its FIFO common-directory queue permit across the call, then passes operation ID and cancellation; CLI creates a local context. CLI accepts `--config`, `--state-dir`, `--log-dir`, `--check`, `--dry-run`, `--repo ID`, and `--render-launch-agent`. The harness uses `MESHED_ENGINE=js|rust` and one fixture argv; Git paths never pass through lossy decoding.

### Spec gaps

The feature does not implement `~/.config/meshed/registry.json`, daemon scheduling/IPC, checkpoint epochs, daily publication, MCP, Tauri, or deployment. Those belong to later whole features in the root sequence.

