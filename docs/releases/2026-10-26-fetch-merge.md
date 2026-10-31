# Fetch-and-merge release review

Status: installed and verified live on 2026-10-27.

## Behavior

The syncer fetches the configured branch from origin and mirror before changing local source history. Both fetches must succeed. It validates captured trees and ancestry, saves eligible local edits in the existing groups, and merges origin then mirror on a clean tree. It pushes the same final SHA to both remotes.

Nonconflicting remote commits propagate to local and the other remote. Conflicts and failed merges preserve Git state and files and block both pushes. No force-push, rebase, reset, autostash, automatic abort, or saved conflict-resolution replay occurs. Custom per-branch mergeOptions are refused rather than permitted to omit remote content. Both current Brain and Agents configurations have no such custom setting.

The fetch barrier is stricter than the old push-only implementation: if either remote is unavailable, this repository does not create local save commits or push to the reachable remote during that cycle. Other configured repositories continue. Once reconciliation succeeds, individual push failures remain independent and are retried later.

## Verification

- Node.js 24.15.0; Apple Git 2.54.0.
- `node --check repo-sync.mjs`: exit 0.
- `node --check repo-sync.test.mjs`: exit 0.
- `node --test repo-sync.test.mjs`: 44 tests, 44 pass, 0 fail, 0 skipped.
- Initial test-first run: 17 expected behavior failures against the original implementation, then 42/42 green.
- Fresh independent review found one Important issue: saved rerere replay. A regression reproduced it; command-scoped disabling made it pass.
- A second regression reproduced custom branch mergeOptions selecting the ours strategy. Preflight now refuses that setting. Both review regressions failed before their fixes, passed individually after, and the final full suite passed 44/44.
- `node repo-sync.mjs --check --config /Users/lennarddib/.config/repo-sync/repos.json`: `Configuration OK: brain, agents`.
- Before installation, no live repository fetch, merge, or push had been run. No development-project commit or remote was created.

Candidate executable SHA-256: `2496c387700f6227b0933142f6b1266c8598bf9a5bae91e0c3e324ae5dbbb3db`.

## Installation after approval

Acquire the existing runner exclusion before replacing installed files; do not remove another owner's lock or race an active cycle. Preserve the previous installed version for recovery and install the tested executable atomically, together with matching operating documentation and tests. Leave repository configuration, credentials, signing, and scheduler configuration intact. Update documentation status to installed only after that is true.

Verify the installed hash and configuration, then inspect the next scheduled run's fetch, merge, and exact-SHA push results for Brain and Agents. If the current divergence conflicts, preserve it and report manual recovery instead of forcing a resolution.

This approval covers allowing the installed scheduler to perform the new automatic nonconflicting merges on the configured Brain and Agents repositories.


## Live deployment: 2026-10-27

The user approved installation with “Yes, do all the updates” and “Fix the issue”. The release was installed under the existing runner exclusion, and a rollback copy was preserved. The current scheduler was started without interrupting an active cycle; its definition and the repository configuration were unchanged.

Verified at 2026-10-27T12:47:26+01:00. Scheduler exit code: **0**. Interval: **900 seconds**.

- brain: local HEAD, origin, and mirror all equal `2f2a1239ad7fab5294dfe061c36f158f4c272c55`. Working tree clean. SSH signing enabled and HEAD has an SSH signature.
- agents: local HEAD, origin, and mirror all equal `303ca0fc7de4f9d6552b48d04b9bcda40f54910e`. Working tree clean. SSH signing enabled and HEAD has an SSH signature.

The Agents merge preserves both the earlier local branch and mirror-only commit `8669868ba05021be983fb9e6e38bf74f487c9688`; both were verified as ancestors of the merged result. No force-push, rebase, reset, or discarded work was used.

Rollback files: `/Users/lennarddib/.local/share/repo-sync/.backups/release-20261027T114532Z-aa60ca93`.

[Deployment evidence](2026-10-27-deployment.json) records installed hashes, protected configuration hashes, remote HEADs, and verification times.

## Historical regression evidence

These original lesson observations were relocated here during the documentation migration on 2026-10-29. They remain historical evidence rather than current test-count requirements.

The approved reconciliation tests ran before production changes: 42 tests, 25 passed, 17 failed for absent fetch/merge/barrier behavior. Existing tests and the ignored-file preservation characterization passed.

The new implementation passed 44 tests but the old installed version kept rejecting the Agents mirror until the approved release was actually installed. On deployment, a signed merge preserved the remote-only KPI commit and the local history, and both remote branch tips matched local HEAD.
