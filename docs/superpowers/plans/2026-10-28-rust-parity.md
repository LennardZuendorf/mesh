---
type: feature-plan
feature: rust-parity
sibling: ../specs/2026-10-28-rust-parity-design.md
parent: ../../spec/plan.md
updated: 2026-11-20
units:
  - {id: "rust-parity/1", title: "Workspace and parity selector", status: done, requires: []}
  - {id: "rust-parity/2", title: "Strict config and CLI", status: done, requires: ["rust-parity/1"]}
  - {id: "rust-parity/3", title: "Process, lock and byte-path candidate safety", status: done, requires: ["rust-parity/2"]}
  - {id: "rust-parity/4", title: "Legacy reconciliation engine", status: done, requires: ["rust-parity/3"]}
  - {id: "rust-parity/5", title: "Dual-engine conformance", status: done, requires: ["rust-parity/4"]}
---
# Rust Parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver a Rust CLI/core that preserves all existing behavior and handles Unix filename bytes losslessly.  
**Architecture:** Focused Rust modules use Git CLI; the disposable suite selects JS by default or Rust explicitly.  
**Tech Stack:** Rust, serde/serde_json, Tokio, Git CLI, Node harness.  
**Spec:** [feature design](../specs/2026-10-28-rust-parity-design.md).

## Global Constraints

- Preserve root safety rules; use explicit fixture paths/private HOME, never live defaults.
- Preserve the JS default and every scenario in the current suite; add selector and byte-path tests without skips. Adapt only executable-identity assertions for the selected engine. Include the ignored-parent deletion, recreated deletion, grouped-index and two-parent PR regressions now on `main`.
- Use edition 2024 and resolver 3. During the approved scaffold, resolve a supported stable Rust release and dependencies from official documentation, pin `rust-toolchain.toml`/`Cargo.lock` and record the verified `rust-version`. Historical machine versions are not requirements.
- Preserve `OsString` paths through Git `-z`, candidate validation and pathspec. Do not commit, install, activate scheduling or download dependencies during planning.

## Review Focus

1. Unix filename bytes survive candidate preparation and reconciliation exactly — `unix_non_utf8_filename_survives_candidate` in `crates/meshed-core/tests/safety.rs` and `unix_non_utf8_filename_survives_reconcile` in `crates/meshed-core/tests/reconciliation.rs`.
2. Failure of either v1 fetch prohibits local commits and pushes while still attempting the other fetch — `both fetches finish before any local commit` and `failed fetch leaves local state and both remotes untouched while attempting the other fetch` in `repo-sync.test.mjs`.
3. Ignored-parent deletion and hook-created replacement preserve the staged snapshot — the `ignored parent deletion commits without including ignored siblings`, `recreated ignored staged deletion refuses overlapping versions`, `tracked ignored edits and prestaged additions preserve grouped snapshots` and `recreated deletion between groups blocks the later commit and both pushes` test families in `repo-sync.test.mjs`; port-specific assertions in rust-parity/3 and rust-parity/4.
4. Trained rerere data cannot replace conflict contents — `saved rerere resolution cannot replace conflict contents during sync` in `repo-sync.test.mjs`.
5. The Git child environment contains the configured socket and explicit SSH IdentityAgent — `Git children receive the configured socket and an explicit SSH IdentityAgent option` in `repo-sync.test.mjs`.

## Units

### rust-parity/1 — Workspace and parity selector

**Requirements:** R1. **Dependencies:** —.

**Files:** `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`; `crates/meshed-core/Cargo.toml`; `crates/meshed-cli/Cargo.toml`; `crates/meshed-core/src/lib.rs`; `crates/meshed-cli/src/main.rs`; `repo-sync.test.mjs`. **Interfaces:** `engineCommand() -> { executable, prefixArgs }`; unset/`MESHED_ENGINE=js` selects canonical Node plus script, `rust` selects canonical `MESHED_BIN` or the workspace CLI, unknown/missing selections fail without fallback. Fixture `invokeWithEnv(args, overrides = {})` owns argv/env construction; `invoke(...args)` delegates to it. The inherited-routing test also uses it.

- [x] Add `engine_selector_preserves_js_default_and_runs_selected_rust_binary`, `engine_selector_routes_custom_environment_invocations`, and `engine_selector_rejects_unknown_or_missing_binary` to `repo-sync.test.mjs`; use a controlled fixture executable that records argv/environment. Prove both ordinary and inherited-routing launches use the selected executable and explicit fixture paths.
- [x] Run `node --test --test-name-pattern='selector' repo-sync.test.mjs`; expect the new selector case to fail before adapter wiring.
- [x] Resolve/pin the supported toolchain and dependency set, add the two-crate workspace and selector argument passthrough, and replace every direct service spawn with `invokeWithEnv`. Keep existing Git subprocess helpers intact. Do not claim the reconciliation suite passes while the Rust CLI remains a scaffold.
- [x] Run `node --test --test-name-pattern='selector' repo-sync.test.mjs`; expect the additive selector case to pass and original suite cases to remain registered.

### rust-parity/2 — Strict config and CLI

**Requirements:** R2, R6. **Dependencies:** rust-parity/1.

**Files:** `crates/meshed-core/src/config.rs` (unit tests); `crates/meshed-cli/src/main.rs`; `crates/meshed-cli/tests/cli.rs`; launch-render assertion in `repo-sync.test.mjs`. **Interfaces:** `validate_config(Value) -> Result<Config, ConfigError>` and CLI flags from the [feature design](../specs/2026-10-28-rust-parity-design.md#interfaces); strict fields and observable behavior from its [v1 acceptance contract](../specs/2026-10-28-rust-parity-design.md#version-1-acceptance-contract).

- [x] Add `config::tests::rejects_unknown_key_before_writes`, a valid-fixture-then-single-mutation matrix for every v1 allowlist, duplicate/overlapping paths, credential URLs and timeout bounds 1/300/default 120; add CLI cases `check_requires_explicit_fixture_config`, `help_and_invalid_modes_match_contract` and `render_launch_agent_matches_contract`. Assert exact check text, parsed plist arguments for the selected executable, 900-second interval, label, logs and SSH socket. Full dry-run behavior follows rust-parity/4.
- [x] Run `cargo test -p meshed-core config::tests`; expect the named configuration cases to fail before implementation.
- [x] Run `cargo test -p meshed-cli --test cli`; expect the named CLI cases to fail before implementation.
- [x] Implement strict v1 validation and compatible CLI flags/output with explicit paths. Render the Rust binary directly; adapt the shared plist executable assertion for each engine while retaining all schedule/environment assertions.
- [x] Run `cargo test -p meshed-core config::tests`; expect every configuration case to pass.
- [x] Run `cargo test -p meshed-cli --test cli`; expect every named CLI case to pass.

### rust-parity/3 — Process, lock and byte-path candidate safety

**Requirements:** R2, R3, R4, R5. **Dependencies:** rust-parity/2.

**Files:** `crates/meshed-core/src/{git,locks,preflight,candidate,types}.rs`; `crates/meshed-core/tests/{safety,process}.rs`; `crates/meshed-cli/tests/runtime.rs`. **Interfaces:** `GitRunner`, `OperationContext`, `run_git`, `acquire_lock`, `preflight`, `changed_paths -> Vec<OsString>`, and `validate_candidate` from the [feature design](../specs/2026-10-28-rust-parity-design.md#technical-design).

- [x] Cover candidate byte paths, overlaps, nested repositories, ignored tracked deletions and recreated staged deletions in `safety.rs`. Cover the raw Git tree round trip, original lock identity and combined output cap with descendant cleanup in `process.rs`. Check runner and canonical repository exclusion plus signal exits in `runtime.rs`. The config matrix covers an absolute path containing NUL. The shared suite exercises inherited Git routing against both engines.
- [x] Observe the initial candidate and process fixtures fail against the stubs before implementation. Observe the CLI lock and signal fixtures fail before runtime wiring.
- [x] Implement bounded Git child groups, lock-before-snapshot, byte NUL parsing, raw-byte sorting and private candidate index/object storage. Partition tracked updates (`add -u`) from eligible additions (`add -A`), preserve cached deletions and check recreated paths with `lstat`. Run any `check-ignore` invocation without global literal-pathspecs mode.
- [x] Run the core `safety` and `process` integration suites and the CLI `runtime` suite. Record the exact filename-byte round trip and the APFS worktree capability limit in the [parity evidence](../../operators/rust-parity.md).

### rust-parity/4 — Version-1 reconciliation engine

**Requirements:** R4, R5, R6. **Dependencies:** rust-parity/3.

**Files:** `crates/meshed-core/src/legacy.rs`; `crates/meshed-core/tests/reconciliation.rs`; `crates/meshed-cli/tests/runtime.rs`; CLI `src/main.rs` dispatch. **Interfaces:** `sync_repository(Config, SyncOptions) -> Result<SyncReport, SyncError>`.

- [x] Add `unix_non_utf8_filename_survives_reconcile`, `ignored_parent_deletion_preserves_private_siblings`, `group_hook_recreated_deletion_blocks_staging_and_commit`, `group_preservation_reads_real_index`, and `two_parent_pr_from_either_remote_preserves_ancestry`; add full CLI `dry_run_is_immutable`. Assert ignored and eligible hook-created replacements, no later commit/push, retained earlier commits, exact index bytes and both destination heads. Preserve the shared cases for both-fetch barrier, order, conflicts, hooks/signing/SSH children, rerere, mergeOptions, concurrent edits and independent push failures.
- [x] Run `cargo test -p meshed-core --test reconciliation`; expect new reconciliation cases to fail before implementation.
- [x] Implement v1 reconciliation through the installed Git CLI and retain path bytes through commit and tree verification. Check recreated staged deletions before every group's staging and immediately before its selected commit. Preserve origin-then-mirror ordering, accepted partial pushes, stdout failure diagnostics, repository continuation and nonzero aggregate errors.
- [x] Run `cargo test -p meshed-core --test reconciliation`; expect graph, index, filesystem, hooks and remote assertions to pass.
- [x] Run `cargo test -p meshed-cli --test runtime` for dry-run immutability, root ambiguity, repository selection, exclusion and signal behavior.

### rust-parity/5 — Dual-engine conformance

**Requirements:** R1, R2, R3, R4, R5, R6. **Dependencies:** rust-parity/4.

**Files:** `repo-sync.test.mjs`; `crates/meshed-core/tests/{safety,process,reconciliation}.rs`; `crates/meshed-cli/tests/{cli,runtime}.rs`; `docs/operators/rust-parity.md`. **Interfaces:** Engine selector from `rust-parity/1`; core exports from the [feature design](../specs/2026-10-28-rust-parity-design.md#interfaces).

- [x] Run `node --check repo-sync.mjs`, `node --check repo-sync.test.mjs`, and `node --test repo-sync.test.mjs`; expect every current JavaScript-default scenario plus additive selector coverage to pass. Record actual selected test names/counts and exit status; no fixed historical count is an acceptance threshold.
- [x] Run `cargo build --workspace`; expect the Rust CLI binary to build.
- [x] Run `env MESHED_ENGINE=rust node --test repo-sync.test.mjs`; expect every current service scenario, including inherited-routing, deletion families and both PR-merge cases, to execute against Rust with no skips or weakened safety assertions. Preserve both JS-default and Rust evidence in `docs/operators/rust-parity.md`, including engine executable, main baseline, toolchain, compatibility adaptations and commands. Scaffolding alone cannot complete this feature.
- [x] Run `cargo test --workspace`; expect core byte-path and CLI tests to pass.
- [x] Run `cargo fmt --all -- --check`; expect exit 0.
- [x] Run `cargo clippy --workspace --all-targets -- -D warnings`; expect exit 0.

## Feature gate

`rust-parity` starts after design and this detailed plan are approved. The whole `daemon-registry` feature starts only after `rust-parity` is DONE, as recorded in the root feature sequence.

## Spec vs implementation

The native engine and all five source units have passed [parity verification](../../operators/rust-parity.md). The [root plan](../../spec/plan.md#feature-sequence) retains the separate ship gate. The raw invalid-byte worktree cases require a filesystem that can create those filenames.

## Requirements Trace

| Requirement | Units | Evidence |
|---|---|---|
| R1 | rust-parity/1, rust-parity/5 | JS default, explicit Rust selector across all service launches, entire current suite retained |
| R2 | rust-parity/2, rust-parity/3 | Strict config/NUL validation and byte-path safety |
| R3 | rust-parity/3 | Candidate/index/object and exact filename-byte assertions |
| R4 | rust-parity/3, rust-parity/4 | Fetch barrier, ordering, Git policy, hook, signing and push assertions |
| R5 | rust-parity/3, rust-parity/4 | Failure and conflict preservation assertions |
| R6 | rust-parity/2, rust-parity/5 | CLI behavior and dual-engine integration suite |
