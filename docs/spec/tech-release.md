---
type: tech-topic
parent: tech.md
scope: release
covers: source verification, binary distribution, installation, scheduler handoff, live Git access, rollback
updated: 2027-01-01
---

# Mesh — Release and cutover

This topic defines how Mesh verifies source, changes an installed service, and proves the result. It applies to releases of sync writers and their clients. The [technical root](tech.md) defines the engine contract. The [operations spec](tech-operations.md) defines exclusion, privacy and inspected recovery.

## Contract

### Source verification

Verify the exact publication tree. Run both Node syntax checks and the complete shared suite against Node and Rust with disposable repositories, two bare remotes, and isolated configuration, state and logs. Verify the selected executable and its CLI output. Run the Rust workspace tests, formatting, Clippy and a locked build. Check whitespace, spec validation and pre-merge drift on the publication tree. Run history-aware validation in the signed checkout.

Rehearse scheduler changes with a disposable job. Record the candidate artifact identity, a completed scheduled run, preservation after a failed required fetch, and rollback. Keep fixtures separate from installed configuration. A checked plist and a successful disposable rehearsal establish source and deployment evidence for that candidate. Live verification has its own acceptance criteria below.

### Binary distribution

A `vX.Y.Z` tag equal to the Cargo workspace version publishes the native `meshed` CLI as a GitHub release: `mesh-<version>-<triple>.tar.gz` for Apple silicon macOS and static musl Linux on `aarch64` and `x86_64`, plus `SHA256SUMS` (`.github/workflows/release.yml`). A tag with a prerelease suffix publishes a prerelease. Published assets are immutable; a broken release gets a new patch version. Stable releases notify the shared Homebrew tap through its `notify.yml`; the tap renders `packaging/homebrew/render` at the tag into `Formula/mesh.rb` (`brew install LennardZuendorf/tap/mesh`). The formula's test runs only `--version` and `--check` against a throwaway configuration.

Distribution is not installation. Publishing or `brew install` changes no configured repository, installed service or scheduler; Live admission below still governs any installed writer.

### macOS isolated sync package

Ship the [sandboxed worker](tech.md#macos-isolation-boundary), Git, required Git helpers, libraries and private GitHub CLI as one versioned installation. Record origins, licenses, checksums and update ownership. Sign nested code, verify entitlements and notarization, and test the distributed artifact under Gatekeeper. Report the package, daemon and helper versions independently. Refuse missing, mismatched or untrusted helpers.

Use the same candidate for clean installation and upgrade. Start on a clean Mac without developer tools, Docker, personal logins or an SSH agent.

1. Initialize privately, inspect without starting sync, preview the exact login job and approve it separately. Recheck writer ownership at startup. Verify restart, reboot, upgrade, rollback and removal without loss of history or pending work.
2. Grant one test folder. Prove the worker and its children cannot read an unrelated file or the checkout directly. Withdraw access, move the source and expire its grant in separate trials. Require explicit recovery without broadening access.
3. Exercise all three [identity methods](tech-cloud.md#isolated-github-identity) on both host types, including mixed destinations. Verify network access, principal attribution, protected storage, rotation, revocation, exact branch results and restore. Change personal Git, CLI and agent settings and repeat.
4. Test restart during delivery and preserve each successful copy. Compare CLI and menu evidence for a failed fetch, lock skip, rejected push, stale report and readback mismatch. Measure startup, sustained idle energy, memory and full sync latency under a representative workload.
5. Before existing repository enrollment, prove linked worktree access, staged groups, ignored files, required local hooks and signed commits under the approved grants. A blocked signer or hook must stop publication. Rehearse [single-owner handoff](#repository-handoff) in disposable checkouts.

On a separate upgrade fixture with an existing container login, rehearse successful replacement, cancellation, failure and rollback. Preserve the original routing until the approved switch. Verify that loss of the old runtime pauses the profile and never authorizes an alternative.

### Live admission

Implementation approval precedes code. Obtain separate, explicit ship approval for a reviewed preview. Bind it to the candidate executable, installed inputs, configured roots and targets, scheduler change, and rollback. At apply time recheck those identities. A change to a configured destination or the Git credential policy needs its own reviewed scope and approval. Keep credentials, runtime state, rollback copies and private recovery helpers outside the published tree.

Verify the exact branch of every required destination through the configured Git transport and credential path before changing the installed service. Check the scheme first. Verify the existing schedule through its configured route and every proposed enrollment through its isolated Mesh route. Preserve the local signer. Connector access, cached refs and an idle scheduler provide separate observations. A failed required branch probe blocks the handoff and leaves the current installation and scheduler in place.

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

### Daemon beside the version 1 schedule

Installing the daemon for enrolled folders leaves the version 1 job, its configuration and its repositories unchanged. Verify that no enrolled folder overlaps a configured repository. Observe a completed cycle of each writer and check their destinations independently. Rolling back stops the daemon and leaves folders, managed history and backups in place.

Never automatically enable incoming writes for #41 storage. Require a reviewed preview of the source and Git directories, branch, pending work, expected history, permissions and recovery copy. Stop the prior writer under exclusion. Verify that only the approved owner can run. Exercise incoming changes on disposable copies before live approval.

### Repository handoff

Moving a repository from the version 1 job to the daemon needs ship approval for that repository. Verify every configured remote first. After the handoff, confirm that the version 1 configuration no longer names it, observe a completed daemon cycle, and compare each live branch and its signature with the local tip. Hand over one repository and observe it before the next.

Version 1 rejects an empty repository list. For the last entry require explicit scheduler shutdown approval. Under runner exclusion confirm job exit and archive the last valid configuration and job definition before withdrawing the active configuration. Never emit an empty list. Journal each step. After interruption keep one paused owner. To reverse, verify there is no later work at risk, pause the daemon source, restore the valid configuration and return ownership before enabling the job.

### Gateway

Deploying the gateway needs its own ship approval bound to the image identity, public address, client permissions and repository credential scope. Verify sign-in, refusal without permission, revocation and replacement of the instance before it serves a real folder. Rolling back removes public access without affecting local backup.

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
| Enrolled sources | Verify exclusive local ownership and incoming commits, merged PRs and exact read-back on every synchronized branch, using the same cases for either Git directory location. |
| Gateway, when implemented | Verify the deployed image, access rules and routing from a real remote client. |
| Desktop and MCP, when implemented | Verify the client talks to the intended installed service and leaves scheduler ownership with that service. |

## Distribution: the Homebrew tap

`mesh#26` added the two pieces the tap contract requires, and `v0.2.0` shipped through them.

- **`packaging/homebrew/render <release-dir> <out-dir>`** — POSIX `sh`, writes only `<out>/Formula/mesh.rb`, no
  network and no token; it refuses a `SHA256SUMS` that does not name exactly one mesh version.
  `packaging/homebrew/render.test.sh` executes it against seeded release directories, including the refusal.
- **`.github/workflows/release.yml`**, on tag `vX.Y.Z`: `plan` (version, prerelease flag) → `build` ×3
  (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, and `aarch64-apple-darwin`. Each runs
  `cargo test --workspace --locked` for its target) → `assemble` → `publish` (drafts, then publishes — assets
  may only be replaced while the release is a draft) → `notify-tap`, which calls the tap's shared
  `LennardZuendorf/homebrew-tap/.github/workflows/notify.yml@main`.

The operator procedure is the same four steps as any product on the tap: a version PR touching only
`Cargo.toml`/`Cargo.lock`, merge on green CI, tag the **merged** commit `vX.Y.Z`, and let the workflow run. The
tap then renders the formula from the release tag and opens its own PR.

**The coupling that breaks silently:** the tap's formula test asserts `meshed --version` prints exactly
`meshed <version>`. Change that banner and the render script's formula and the tap test must move in the same
release, or every subsequent release is red for a reason nobody will look for.

**Two infrastructure failure modes, both measured:** the arm64 build job failed runner acquisition twice before
succeeding, and the tap's release PR waits at `action_required` (bot-authored push, no collaborator PAT) until a
human approves it. Neither is a defect — re-run the job once, approve the PR once.
