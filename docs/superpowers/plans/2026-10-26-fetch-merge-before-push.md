# Fetch and Merge Before Push Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Incorporate changes from both configured remotes before pushing each repository snapshot, so commits made remotely can sync back to the local checkout and the other remote.

**Architecture:** Extend the existing locked sync cycle in `/Users/lennarddib/Development/repo-sync`. Fetch and validate captured `origin` and `mirror` branch tips, create the existing grouped local commits, and merge the captured tips in that order before pushing one final SHA. The installed runtime is a separate copy and changes only after the verification-to-ship gate.

**Tech Stack:** Node.js 24 standard libraries, `/usr/bin/git`, existing Node integration tests and disposable local bare remotes. No new dependency, CLI flag, or configuration field.

**Spec:** The user's 2026-10-26 instruction, “Always also do a fetch & pull before we push,” supersedes the push-only prohibition in `/Users/lennarddib/Development/repo-sync/SPEC.md` R4 and the matching AGENTS rule. The proposed contract below governs this change and must be reflected in those files during implementation.

## Scope and proposed contract

Class: **Medium**. This changes one existing sync-cycle algorithm and its tests and documentation.

1. Preserve current locking, canonical-root/branch checks, exact fetch/push URL validation, operation-state checks, identity validation, and unsafe-index rejection.
2. For a real run, attempt explicit fetches of the configured branch from `origin`, then `mirror`, regardless of configuration array order. Disable tag and submodule recursion. Capture each fetched commit SHA immediately.
3. Attempt both fetches for diagnostics. If either fails, stop that repository before local commits, merges, or pushes. Other configured repositories continue. This deliberately replaces the old behavior where a healthy remote could receive local changes while the other remote was unavailable.
4. Reject any fetched commit tree containing a gitlink before changing the working tree, index, or HEAD. Do not accept unrelated histories.
5. Recollect local changes after fetching. Validate the entire local candidate using existing private index/object storage, then create the existing grouped local commits with hooks and signing intact.
6. Require a clean staged, tracked, and non-ignored untracked tree before a merge. Ignored files remain protected by `--no-overwrite-ignore`.
7. Merge captured `origin` and then captured `mirror` SHAs. Already-incorporated tips are no-ops; descendants fast-forward; related divergent histories receive normal merge commits. Merge subjects are `chore(sync): merge origin` and `chore(sync): merge mirror`.
8. Explicit fetch plus merge provides the requested pull behavior. Do not invoke an additional `git pull`, which could fetch a new tip after the captured tree was validated. Do not rebase, squash, force-push, reset, autostash, bypass hooks/signing, or select an automatic conflict winner.
9. A conflict or failed merge pushes neither remote. Preserve Git's merge state and files for manual resolution. Never automatically abort the merge; concurrent user edits could otherwise be lost. The next run must refuse an unresolved Git operation.
10. After each merge and before pushing, verify the configured attached branch, expected HEAD, clean status, operation state, and absence of gitlinks. A new concurrent edit or branch change stops pushes.
11. Once both histories are incorporated, capture and push the same exact final SHA independently to both remotes. Attempt the second push if the first push fails. A remote advance after fetching produces an ordinary rejection; the next cycle fetches and reconciles again.
12. Dry run remains locally immutable: no fetch, merge, Git object writes, or ref changes. Report that real execution would fetch and reconcile both remotes and that remote state, authentication, and signing were not tested.
13. Resume from Git history and operation markers without a new state file. Completed local/group/merge commits remain valid work; a later cycle can continue from them.

## Global constraints

- Plan approval is required before implementation. This document does not change the installed behavior.
- Work only on the development project and disposable fixtures until release approval.
- Do not commit this project, configure a project remote, or push project changes without an explicit user request.
- The existing project has no commit history. Do not create a baseline commit just to support worktree or review tooling; use a file manifest and execution ledger.
- Preserve the established safeguards and log each fetch, merge/no-op, and push outcome with the repository and remote names.
- Record failed commands, reverted changes, and discovered defects in `.spec/lessons.md`; keep AGENTS' active rules current.

## Review focus

- Both remotes can advance independently; the final HEAD must contain both histories in deterministic order.
- Fetch failure must not leave newly committed local work or allow either push; the second fetch still runs and reports its outcome.
- Remote gitlinks and ignored-file collisions must not reach or overwrite local source files.
- A conflict, signing failure, hook failure, or concurrent edit must preserve work and prevent both pushes.
- Dry run and crash recovery must not silently change remote state or repeat completed merges.

---

### Task 1: Implement the reconciled sync cycle and its safety contract

**Files:**
- Modify: `/Users/lennarddib/Development/repo-sync/repo-sync.mjs`.
- Modify: `/Users/lennarddib/Development/repo-sync/repo-sync.test.mjs`.
- Modify: `/Users/lennarddib/Development/repo-sync/README.md`, `SPEC.md`, `AGENTS.md`, and `.spec/lessons.md`.
- Copy this plan into the project's `docs/superpowers/plans/` and keep an execution ledger beside the task's verification outputs.

**Interfaces:**
- Consumes: existing `runGit`, `preflight`, `changedPaths`, `validateCandidate`, configuration, and test fixture.
- Produces: the same CLI/configuration interface, with the real-cycle contract defined above. `--check` and LaunchAgent rendering remain unchanged.
- Add internal helpers for fetching captured tips, safe-tree validation, ancestry checks, clean-tree gates, captured-tip merging, and the final push gate. Ancestry result code `1` means “not ancestor”; other nonzero results are errors.

- [x] **Step 1: Record the baseline and add failing behavior tests.** Use the existing fixture to create remote changes through a separate disposable clone. Extend test helpers only as needed; all clones and bare remotes stay under the fixture directory. Name and assert the following cases:

| Test | Required assertion |
|---|---|
| `origin-ahead fast-forward reaches local and mirror` | Local HEAD and both bare branch tips equal the remote-ahead commit; no empty commit is created. |
| `mirror-only commit reaches local and origin` | The final history contains the mirror commit and both remote tips equal local HEAD. |
| `local edits survive a nonconflicting remote merge` | Local and remote file bytes survive; the merge has both histories as ancestors. |
| `both remote histories merge in origin then mirror order` | Reversing config array order does not change merge parent order or final content. |
| `both fetches finish before local commits or pushes` | A fixture commit hook can see both captured tips; remote branches remain unchanged until reconciliation completes. |
| `failed fetch leaves local state and both remotes untouched` | HEAD, index bytes, local edit bytes, and remote branch tips stay unchanged; logs include both fetch outcomes. Replace the old offline-remote expectation. |
| `remote gitlink fails before local commit or merge` | No local HEAD/index/worktree changes and no push, even when local eligible changes exist. |
| `local and remote conflict preserves merge state and blocks pushes` | Nonzero exit, unmerged paths and MERGE_HEAD retained, both remote tips unchanged, explicit recovery message. |
| `origin and mirror conflict blocks both pushes` | The origin integration remains local; the mirror conflict remains unresolved; neither remote receives a push. |
| `ignored local file is not overwritten by fetched content` | The ignored file retains its original bytes and the cycle fails without pushes. |
| `merge hook and signing failures never bypass policy` | Signing/hook configuration remains intact, no unsigned fallback, no push, operation state reported. |
| `remote advancement after fetch is retried next cycle` | A fixture pre-push hook advances a remote once; its push rejects, the second remote is attempted, and a subsequent cycle incorporates the new commit. |
| `a prior origin integration resumes without duplicate merges` | A fixture starts with origin already incorporated; the next cycle merges mirror and converges with no redundant origin merge commit. |
| `dry run with remote changes leaves refs and objects unchanged` | HEAD, index, local object-file inventory, remote-tracking refs, and bare branch tips match their baselines. |
| `concurrent local edits remain intact when merge stops` | A fixture hook creates a new local edit; the clean-tree/failure gate preserves it and no automatic abort/reset or push occurs. |

- [x] **Step 2: Run the new tests and confirm the expected failures against the current push-only implementation.** Use Node's `--test-name-pattern` for focused red runs. Distinguish behavior failures from fixture/setup errors and record them.
- [x] **Step 3: Implement the fetch barrier and deterministic reconciliation.** Keep fetch outside `preflight`. Use explicit configured branch refspecs, no tags/submodule recursion, captured immutable SHAs, and full-tree gitlink checks. Recollect/validate local changes after network waits. Keep existing grouped commit behavior. Use explicit noninteractive merge options, including `--no-autostash` and `--no-overwrite-ignore`, and retain signing/hooks. Merge only when the tree is clean. Refuse unrelated histories and unresolved operations. Preserve conflict state instead of attempting cleanup.
- [x] **Step 4: Run each focused test after its implementation, then run the whole suite.** Retain the existing locks, grouped commits, odd paths, index/object isolation, signing, hooks, timeout, invalid config, and Git routing-variable tests. Replace the old divergence-rejection test with convergence and replace offline-fetch partial-success expectations with the new barrier.
- [x] **Step 5: Update the operating contract and recovery documentation.** Rewrite SPEC R4 and the AGENTS automatic-reconciliation prohibition to match the user's new direction. Document real-cycle ordering, the fetch-failure barrier, unchanged dry-run limits, and conflict recovery. Preserve the historical incident in lessons but mark its old push-only recovery rule as superseded. Do not rewrite historical activation evidence as current verification.
- [x] **Step 6: Verify and obtain one fresh review.** Run `node --check repo-sync.mjs`, `node --check repo-sync.test.mjs`, and `node --test repo-sync.test.mjs` with Node 24. Expected: both syntax checks exit 0, all tests pass, no failed tests. Show actual output and review the changed files against this plan. Fix material findings with failing regression tests first.

### Task 2: Prepare the verified release for the ship gate

**Files:** Verification outputs and release notes only until approval.

**Interfaces:**
- Consumes: the verified development executable, tests, documentation, and fresh review from Task 1.
- Produces: a concrete reviewed installation diff and validation record for user approval.

- [x] Compare the tested development executable with the installed executable and present the exact behavior change and test results.
- [x] Ask for verification-to-ship approval before replacing the installed executable or allowing it to reconcile Brain/Agents. Installation approval must cover the new automatic merge behavior.
- [x] After approval, install the verified version while holding the existing runner exclusion so a scheduled run cannot race replacement. Preserve the previous installed version for recovery. Verify the installed hash and configuration, then inspect the next scheduled run's fetch, merge, and exact-SHA push results. Do not bypass a conflict or other existing operation state.

## References

- [Git pull](https://git-scm.com/docs/git-pull): pull fetches and then integrates; explicit merge behavior avoids configuration-dependent rebasing.
- [Git merge](https://git-scm.com/docs/git-merge): protect ignored files and avoid automatic abort when concurrent work could be lost.

## Self-review

The plan covers both remote writers, local grouped saves, safety gates, deterministic merging, remote races, dry-run immutability, operation-state recovery, documentation, and release approval. Every review-focus class has a fixture test. No new schema, dependency, or durable migration state is introduced. Remote fetch failure blocks both pushes by deliberate policy; push failures after successful reconciliation remain independent.


## Implementation verification: 2026-10-26

Approved with “sounds good”. Task 1 is implemented and verified: both syntax checks exit 0; all 44 tests pass. Fresh review identified saved conflict-resolution replay; a failing regression verified and fixed it. A separate failing regression verified and fixed unsafe custom per-branch mergeOptions. Both fixes preserve the approved normal-merge/no-automatic-winner contract. The installed runtime remains unchanged. Task 2 is prepared and awaiting installation approval.


## Deployment verification: 2026-10-27

Task 2 complete after explicit user installation approval. The installed hash matches the tested release. The scheduler exited 0 after normal fetch-and-merge synchronization; local HEAD, origin, and mirror matched for both Brain and Agents. The Agents signed merge preserves both earlier histories. Configuration and scheduler definition were preserved; rollback files and exact verification evidence are recorded in the release record.
