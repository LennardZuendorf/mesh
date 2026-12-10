# Rust parity source publication

This source release adds the native version 1 `meshed` CLI and core alongside the Node engine. It preserves the captured-tip origin/mirror reconciliation contract, owned exclusion, grouped-save protection, hook/signing policy and conflict recovery.

The shared integration harness selects the Rust executable explicitly and keeps JavaScript as the default. Native tests cover process cleanup, configuration, exclusion, byte transport and reconciliation. The [parity guide](../operators/rust-parity.md) records the prior 2026-11-20 verification and filesystem limits; current publication checks are recorded in the pull request.

The publication contains Cargo manifests/lockfile, the pinned Rust toolchain, native source/tests, the shared selector, public operator guides, current root specs and the approved visual concept. It excludes live configuration, runtime artifacts, private logs and twelve unfinished feature proposal documents. Those six design/plan pairs remain preserved locally with their content hashes and stable unit IDs. Their approval status and the feature sequence remain unchanged.

The existing `.vibe/spec.json` still resolves the canonical flat `docs/spec/` root. No workflow defaults were changed. The README now separates portable build/configuration instructions from the detailed Node operations guide.

For the subsequent engine handoff, see the [December Mac cutover](2026-12-09-rust-cli.md). This November release published source only. The installed Node runtime, LaunchAgent and live repositories remain unchanged. Rust parity remains IN PROGRESS until its source ship review is accepted. Daemon, registry, daily history, file MCP, desktop and reviewed cutover remain future work. No feature promotion or live migration is claimed.

## Isolated scheduler rehearsal

A disposable macOS LaunchAgent rehearsal on 2026-11-21 verified a Node baseline (exit 0), a Rust five-second interval cycle with `RunAtLoad=false` (exit 0), a Rust fetch failure with the mirror unavailable (exit 1), and rollback to Node (exit 0). Successful phases converged the disposable local/origin/mirror heads and verified signed commits. The fetch failure preserved refs and the pending file. The temporary job was removed afterward.

The rehearsal first passed with the earlier parity-tested executable, then repeated all four phases with the exact current source-check executable, SHA-256 `156863aa45ba4ba3d1720e812f8ff293c1e06767939696b8ed81e788a50adb87`, with the same exit codes, signed convergence, failure preservation and cleanup. It tested only disposable configuration and local bare remotes. It did not install Rust into the production service or establish live migration readiness.
