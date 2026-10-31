# Historical delivery and authorization contract

Preserved during root-spec consolidation on 2026-10-31. The text below records earlier decisions and approvals; [the root spec](../spec/product.md) now owns the current contract. Historical approval text is not fresh operational authority.

# Central repository sync

The approved [Meshed product description](../spec/product.md) and [implementation architecture](../spec/tech.md) describe a future Rust application. The [detailed plan](../spec/plan.md) awaits implementation approval. At the time of this historical record, the requirements below served as the implemented contract. The current authority is [the root technical spec](../spec/tech.md).

## Development project context (2026-10-26)

The source project is `/Users/lennarddib/Development/repo-sync`. The running installation is `~/.local/share/repo-sync/`. Requirements R1-R6 below define the behavior contract; R4 is updated by the approved 2026-10-26 fetch-and-merge plan. The original delivery scope and turn-specific approval text below are historical records, not new authorization to operate live repositories. Both Brain and Agents are now registered in the installed configuration; see README for current commands.

## Original delivery and activation record

Updated: 2026-10-22. Implementation approved by: "Just write the central script and then write me instructions on how to integrate into agents".

The tool lives outside target repositories at `~/.local/share/repo-sync/`. It uses one strict JSON configuration and one optional macOS LaunchAgent. Brain receives a prepared configuration. Agents integration is documented only; its current files, staged gitlinks, histories, and configuration remain untouched. Another session owns its repairs.

Requirements:

- R1: Validate config, exact canonical repository root, branch, expected fetch/push URLs, identity, operation state, and gitlinks before staging.
- R2: Acquire global exclusion before reading configuration for writes, then per-repository exclusion before reading Git state. Release only owned locks. Never clear Git locks or stale locks automatically.
- R3: Commit eligible additions/edits/deletions with existing ignore rules and signing/hooks. Optional path groups create separate commits and preserve other groups' staged state. Use NUL-delimited literal pathspecs.
- R4 (updated 2026-10-26): Fetch and capture the configured branch from origin and mirror in that order. Both fetches must succeed before local commits, merges, or pushes. Reject unsafe fetched trees and unrelated histories. Save local groups, require a clean tree, and integrate both captured tips with fast-forwards or normal nonconflicting merges. Preserve ignored files and signing/hooks. Disable saved conflict-resolution replay for each syncer merge and refuse custom per-branch mergeOptions that could select an automatic conflict winner. A conflict or failed merge preserves state and blocks both pushes; never auto-abort, stash, rebase, reset, force-push, or choose a conflict winner. Capture one verified final SHA and push it independently to both remotes. One repository failure must not stop other repositories.
- R5: Disable interactive credential prompts, bound commands and terminate process groups on timeout. Keep logs outside Git. Provide config check, a local dry run with no fetch/ref/object changes, repository selection, and LaunchAgent rendering with a 900-second interval.
- R6: Test with disposable repositories and two local bare remotes. Deliver an operating guide with exact Agents registration, checks, schedule commands, log locations, and recovery instructions.
- R7: No real commits, pushes, Agents edits, or scheduler activation in this implementation turn. Those remain behind the supplied verify-to-ship gate.

## Activation authorized 2026-10-22

The operator requested: "Okay well fix it and let's get doing on this stuff! Bitwarden is installed an active!" This authorizes the first real Brain commit/push and the shared 900-second LaunchAgent. Agents remains owned by the other session.

The SSH-agent fix adds optional global `sshAuthSock`. It pins SSH_AUTH_SOCK for signing and LaunchAgent execution, plus an explicit SSH IdentityAgent option for Git transport. Keep all existing signing and credential policies. No private keys are exported. Activation requires passing regression tests, a signed Brain snapshot pushed to both remotes, and a successful scheduled run with central logs.

## Reconciliation approved 2026-10-26

The user requested “Always also do a fetch & pull before we push” and approved the concrete plan with “sounds good”. This authorizes implementation in the development project. Installing it or merging live Brain/Agents remains behind the verification-to-ship gate.

Given a failed fetch, the other fetch is still attempted, but neither remote receives a push and no local commit is created. Given a failed push after successful reconciliation, the second push is still attempted and a later cycle retries. Given a staged or fetched gitlink, the tool refuses before changing the real index or local HEAD. Given grouped changes, each group gets its own local save commit, followed by any required merges, and both remote pushes use the same final SHA. Given no local changes, no local save commit is created; remote histories may still fast-forward or merge before pushing. Given an unresolved merge, the next run stops for manual recovery. Resumption uses persisted Git commits and operation markers, without a separate migration state file.


## Deployment approved and verified 2026-10-27

The operator requested “Yes, do all the updates” and “Fix the issue”. This authorizes installation and the configured Brain/Agents fetch, commit, merge, and push cycle. The installed fetch-and-merge release reconciled the Agents mirror-only work while preserving local history. Both repositories' local and remote branch tips matched, their working trees were clean, and the scheduler exited 0. Exact hashes, commits, and rollback location are recorded in `docs/releases/2026-10-26-fetch-merge.md` and its deployment evidence.
