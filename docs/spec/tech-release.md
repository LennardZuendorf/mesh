---
type: tech-topic
parent: tech.md
scope: release
covers: source verification, binary distribution, installation, scheduler handoff, live Git access, rollback
updated: 2026-12-17
---

# Mesh — Release and cutover

This topic defines how Mesh verifies source, changes an installed service, and proves the result. It applies to releases of sync writers and their clients. The [technical root](tech.md) defines the engine contract. The [operations spec](tech-operations.md) defines exclusion, privacy and inspected recovery.

## Contract

### Source verification

Verify the exact publication tree. Run both Node syntax checks and the complete shared suite against Node and Rust with disposable repositories, two bare remotes, and isolated configuration, state and logs. Verify the selected executable and its CLI output. Run the Rust workspace tests, formatting, Clippy and a locked build. Check whitespace, spec validation and pre-merge drift on the publication tree. Run history-aware validation in the signed checkout.

Rehearse scheduler changes with a disposable job. Record the candidate artifact identity, a completed scheduled run, preservation after a failed required fetch, and rollback. Keep fixtures separate from installed configuration. A checked plist and a successful disposable rehearsal establish source and deployment evidence for that candidate. Live verification has its own acceptance criteria below.

### Binary distribution

A `vX.Y.Z` tag equal to the Cargo workspace version publishes the native `meshed` CLI as a GitHub release: `mesh-<version>-<triple>.tar.gz` for `aarch64`/`x86_64` macOS and static musl Linux, plus `SHA256SUMS` (`.github/workflows/release.yml`). A tag with a prerelease suffix publishes a prerelease. Published assets are immutable; a broken release gets a new patch version. Stable releases notify the shared Homebrew tap through its `notify.yml`; the tap renders `packaging/homebrew/render` at the tag into `Formula/mesh.rb` (`brew install LennardZuendorf/tap/mesh`). The formula's test runs only `--version` and `--check` against a throwaway configuration.

Distribution is not installation. Publishing or `brew install` changes no configured repository, installed service or scheduler; Live admission below still governs any installed writer.

### Live admission

Implementation approval precedes code. Obtain separate, explicit ship approval for a reviewed preview. Bind it to the candidate executable, installed inputs, configured roots and targets, scheduler change, and rollback. At apply time recheck those identities. A change to a configured destination or the Git credential policy needs its own reviewed scope and approval. Keep credentials, runtime state, rollback copies and private recovery helpers outside the published tree.

Verify the exact branch of every required destination through the configured Git transport and credential path before changing the installed service. Check the scheme first. HTTPS uses the effective Git credential helper. SSH uses the configured agent where applicable, with the existing signing policy preserved. Connector access, cached refs and an idle scheduler provide separate observations. A failed required branch probe blocks the handoff and leaves the current installation and scheduler in place.

### Scheduler handoff

Acquire and retain owned runner exclusion for installation and handoff. Inspect pending paths and operation markers under the applicable exclusions. Preserve the original executable and scheduler definition with verified private rollback copies. Confirm the old writer has exited before enabling the replacement. Never interrupt a writer in the middle of a Git operation.

An engine swap preserves the version 1 configuration, enrolled roots, branches, remotes, credential and signing policy, state and log paths, launchd label, and cadence. The approved change replaces the executable and its scheduler arguments. Release only the operation's own exclusion before observing a real cycle. If launchd starts a gated invocation that reports an occupied lock, confirm it exits and observe a separate cycle after releasing the gate.

### Acceptance and rollback

| Evidence | Acceptance |
|---|---|
| Installed artifact and scheduler | Installed hashes match the approved preview, and the intended job invokes the installed program. |
| Completed run | Observe a new terminal scheduler exit and inspect both output streams and per-repository outcomes for that run. An exclusion skip does not establish sync. |
| Delivery | Independently query each required live branch and compare its head with the expected local publication tip. Check pending work and applicable commit signatures. |
| Failure and recovery | Record each destination outcome. Preserve accepted commits and pending work. Restore the previous writer only after checking later edits, branch layout, remote advances and exclusion ownership. |

Record dated outcomes and limits in release evidence. Rollback preserves Git history, pending files and foreign locks. If an identity, branch layout or exclusion is ambiguous, preserve the evidence for inspected recovery.

## File layout

| Place | Responsibility |
|---|---|
| [Operator guides](../operators/operations.md) | Installation paths, job management and recovery procedures |
| [Parity checks](../operators/rust-parity.md) | Source commands, tested binary identity and test limits |
| [Release records](../releases/2026-11-21-rust-parity.md) | Dated verification and published release evidence |
| Private runtime storage | Installed executable, configuration, scheduler definition, logs and rollback material |

## Integration points

| Surface | Release obligation |
|---|---|
| Sync engine and scheduling | Prove one writer, exact installed identity and a completed cycle with verified delivery. |
| Daemon and history, when implemented | Verify mode and ownership transitions and expected branch heads before resuming the writer. |
| Desktop and MCP, when implemented | Verify the client talks to the intended installed service and leaves scheduler ownership with that service. |
