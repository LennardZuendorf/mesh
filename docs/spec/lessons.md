# Lessons
### Canonical paths in lock fixtures
**Pattern:** A lock-exclusion test used macOS's `/var` alias while the runner hashed its canonical `/private/var` path. It placed a lock at the wrong name.
**Rule:** Canonicalize fixture repository paths before constructing a pre-existing lock. Prove exclusion through unchanged HEAD and preserved lock bytes.
**Tags:** repo-sync, locks, filesystem, testing
**Date:** 2026-10-21
### Preserve staged versions
**Pattern:** A file staged with version B and then reverted to HEAD's version A in the working tree lost B during automatic staging.
**Rule:** Reject overlapping staged and unstaged paths before writing any real index. Never silently choose one version.
**Tags:** repo-sync, filesystem
**Date:** 2026-10-21
### Validate the whole candidate before grouped commits
**Pattern:** An earlier group committed before a later untracked nested repository became a gitlink.
**Rule:** Stage all proposed paths in an exclusive temporary index first. Reject gitlinks before any real index or HEAD changes. Use private temporary object storage too, so validation does not write the real object database.
**Tags:** repo-sync, git, filesystem
**Date:** 2026-10-21
### Sanitize inherited Git routing
**Pattern:** GIT_DIR plus GIT_WORK_TREE made another clone's metadata appear to belong to the configured working tree.
**Rule:** Remove repository-routing, index, object-directory and per-command config override variables before invoking Git. Add temporary overrides only inside the explicitly owned candidate-validation operation.
**Tags:** repo-sync, git
**Date:** 2026-10-21
### Repository identity and nested Git
**Pattern:** An empty ChatGPT folder differed from the real vault. Directory-case and nested-repository assumptions produced incorrect initial diagnoses.
**Rule:** Check canonical top-level, index entries, directory identity, and remote SHAs. A nested Git directory alone does not prove missing parent-tracked files.
**Tags:** repo-sync, git
**Date:** 2026-10-21
### Initial test and command failures
**Pattern:** The new CLI was absent during the required initial test run. Host discovery also tried history before HEAD existed and encountered absent optional paths. Exa discovery omitted a required schema field twice. macOS denied a sandboxed crontab read; the approved read-only retry confirmed no crontab.
**Rule:** Distinguish intentional TDD failures, missing optional resources, and access failures from repository defects. Check HEAD and path existence first. Supply both Exa `query` and `objective`. Never infer an empty schedule from a denied read.
**Tags:** repo-sync, testing
**Date:** 2026-10-21
### Automatic permission review timeout
**Pattern:** The first central-file installation request timed out during automatic permission review. It did not execute. One permitted retry succeeded.
**Rule:** Treat a permission-review timeout as an incomplete action, not evidence that the action is unsafe or installed. Retry only as authorized, then verify real installed outputs.
**Tags:** repo-sync, tooling
**Date:** 2026-10-21
### Verify scheduler activation and remote authentication separately
**Pattern:** On 2026-10-22, launchctl reported no shared sync service and the production log directory was absent. GitHub mirror remained at aed20b95bc1ce356f3215162fea78c6289cabaa5. Enterprise SSH verification failed with Permission denied (publickey).
**Rule:** Installed code and passing dry runs do not prove an active scheduler, successful remote pushes, or unattended SSH access. Report those states separately.
**Tags:** repo-sync, operations
**Date:** 2026-10-22
### Pin the active SSH agent in Git transport and launchd
**Pattern:** Bitwarden exposed the expected key and direct SSH authenticated, but Git SSH children received the empty system launchd agent socket and denied publickey authentication. Explicit IdentityAgent authenticated immediately. The old LaunchAgent renderer also omitted SSH_AUTH_SOCK.
**Rule:** Configure a verified absolute sshAuthSock. Pin IdentityAgent for transport and SSH_AUTH_SOCK for signing and the job environment. Preserve signing and require normal Bitwarden approval. Test the actual Git child environment and signed commits, not only ssh-add.
**Tags:** repo-sync, git
**Date:** 2026-10-22
### Activation regression evidence
**Pattern:** Direct SSH and a temporary signed commit succeeded while Git transport denied publickey because its child selected a different socket. An environment-printing SSH wrapper proved the distinction; attempting to substitute /usr/bin/env directly was not a valid SSH-argument probe. The new sshAuthSock regression initially failed on the missing schema field.
**Rule:** Trace the actual child environment with a compatible wrapper, then test explicit IdentityAgent and LaunchAgent EnvironmentVariables. Verify both remote SHAs and launchd's actual exit code. Passing tests and a dry run alone do not prove a live sync.
**Tags:** repo-sync, operations
**Date:** 2026-10-22

## Development setup and operational audit lessons
### Thread discovery limits
**Pattern:** `list_threads({limit:60})` failed because the tool accepts at most 50 entries. The retry with `limit:50` succeeded.
**Rule:** Keep `list_threads` requests at 50 entries or fewer. Validate tool results before using their contents.
**Tags:** repo-sync, tooling
**Date:** 2026-10-22
### Inspect configuration keys before audit scripts
**Pattern:** A read-only status script assumed a `repositories` key and failed with `KeyError: 'repositories'`. The installed configuration uses `repos`; the corrected script succeeded.
**Rule:** Inspect the actual configuration schema before writing an audit parser. Do not infer field names from prose.
**Tags:** repo-sync, configuration, workflow
**Date:** 2026-10-26
### Use terminal events to count sync attempts
**Pattern:** A 60-second grouping heuristic merged nearby activation runs. The logs also advanced during the audit. Successful cached remote refs did not reflect later remote-side changes, and an empty scheduler stderr file concealed push failures logged on stdout.
**Rule:** Count each repository attempt at its mirror result or repository-level failure. Freeze the audit endpoint, separate scheduler duplicates and dry runs, and count individual commit events. Treat cached refs and empty stderr as insufficient evidence of current remote health.
**Tags:** repo-sync
**Date:** 2026-10-26
### Independent writes to a push mirror
**Pattern:** The Agents GitHub mirror received commit `8669868` after the last common snapshot. The local scheduler then rejected pushes because that remote work was absent locally.
**Rule:** The original push-only version required manual reconciliation; this is superseded by the approved captured-tip fetch-and-merge cycle. Preserve both histories, inspect actual ancestry, and never treat cached refs as current remote evidence. Convert timestamps with `Europe/Stockholm` to account for daylight saving changes.
**Tags:** repo-sync
**Date:** 2026-10-26
### Codex project registration capability
**Pattern:** Codex project tools exposed listing and membership changes but no project creation. Computer Use denied access to `com.openai.codex` for safety reasons.
**Rule:** Prepare and verify the source folder, then have the user add it through Codex. Do not bypass the app restriction or edit Codex's internal registration files.
**Tags:** repo-sync, tooling
**Date:** 2026-10-26
### Fetch-and-merge test-first evidence
**Pattern:** The approved reconciliation regressions failed for missing fetch, merge and barrier behavior before implementation; existing preservation checks passed. Exact counts are retained in the [release evidence](../releases/2026-10-26-fetch-merge.md#historical-regression-evidence).
**Rule:** Use disposable writers and bare remotes to prove both histories converge, and use branch/index/file assertions to prove failed reconciliation cannot push or discard work. Keep the already-held ignored-file guarantee as a regression when adding merges.
**Tags:** repo-sync, git, testing
**Date:** 2026-10-26
### Reconciliation safety boundaries
**Pattern:** Remote-only commits caused repeated push rejection. The new cycle fetches both branch tips, validates the captured trees, then saves and merges before pushing. Fetch failure must not create a partial local save, and conflicts must not trigger an automatic abort that could discard concurrent edits.
**Rule:** Require both fetches, merge immutable validated tips on a clean tree, protect ignored files with `--no-overwrite-ignore`, preserve conflict state, and use Git history/operation markers for resumption. Recheck branch/HEAD and tree after merges and before pushes.
**Tags:** repo-sync, git
**Date:** 2026-10-26
### Disable saved resolution replay, not only index autoupdate
**Pattern:** Independent review and a failing regression showed that `--no-rerere-autoupdate` leaves the index unmerged but still replaces conflict file content with an old cached resolution. The focused regression initially failed with `remembered resolution` instead of the two conflict sides.
**Rule:** Run syncer merges with command-scoped `rerere.enabled=false`, keep conflict files and merge state intact, and preserve the repository's saved rerere configuration. Verify the behavior with a genuinely trained disposable rerere cache.
**Tags:** repo-sync, filesystem
**Date:** 2026-10-26
### Reject hidden branch merge strategies
**Pattern:** A failing regression using `branch.main.mergeOptions=-s ours` showed that Git could report a successful two-parent merge and push it while omitting the remote tree's changes.
**Rule:** Refuse non-empty custom per-branch mergeOptions during preflight instead of silently choosing a configured winner. Preserve the setting for manual review; do not change user Git configuration.
**Tags:** repo-sync, git
**Date:** 2026-10-26
### Verify the installed release and real convergence
**Pattern:** Passing development checks did not update the installed service. Installing the approved release restored convergence while preserving both histories. Exact counts and deployment observations are retained in the [release evidence](../releases/2026-10-26-fetch-merge.md#historical-regression-evidence).
**Rule:** Distinguish tested source from installed code. Acquire runner exclusion, preserve a rollback copy, verify the installed hash, and prove a real completed scheduler cycle plus exact remote heads before claiming an operational fix.
**Tags:** repo-sync, operations
**Date:** 2026-10-27
### Ignore the final empty NUL record
**Pattern:** The initial publication check split NUL-terminated `git ls-files --stage -z` output and counted the final empty record as a file. The assertion stopped after remote setup and staging, before committing.
**Rule:** Filter the empty terminator record when parsing NUL-delimited Git output. Resume from inspected state rather than repeating an already-completed remote addition.
**Tags:** repo-sync, filesystem
**Date:** 2026-10-27
### Check optional workflow and skill paths before reading
**Pattern:** Rewrite discovery used `ls` with an absent optional `.agents/skills/vibe` directory, which returned exit 1. A research skill lookup also failed before the skill was located and read successfully.
**Rule:** Test optional workflow paths for existence before reading them. Locate a missing named skill before retrying. An absent optional workflow is not a repository defect; a present unreadable or corrupt cursor must stop workflow execution.
**Tags:** repo-sync, filesystem, workflow
**Date:** 2026-10-28
### Make ownership and rollover preconditions explicit
**Pattern:** Independent review of the Rust proposal found ambiguous device ownership, unspecified cross-volume/overwrite move behavior, and incomplete ordering between daily integration and checkpoint rollover.
**Rule:** State the supported writer topology and filesystem move contract. Require a clean resolved source checkpoint containing verified daily publication before preparing an equivalent-tree epoch rollover. Preserve old refs and defer on any mismatch.
**Tags:** design, checkpoint-retention, filesystem
**Date:** 2026-10-28
### Check implementation-plan seams before execution
**Pattern:** Plan review found a daily delta incorrectly based on the publication parent instead of the covered checkpoint boundary, test-name filters that selected none of their intended cases, incompatible shared status types, and unsafe copy/recheck/unlink assumptions for external file writers. Planning also repeated an absent optional workflow probe, and several patch applications failed on stale context without changing files.
**Rule:** Keep checkpoint boundaries separate from publication parents and test multi-day catch-up with independent remote edits. Check shared types and actual selected test names. Preserve displaced or moved inodes through durable recovery records instead of claiming an unavailable filesystem compare-and-swap. Check optional paths first; inspect actual file state after a patch failure before retrying.
**Tags:** planning, recovery, git-history, filesystem-races
**Date:** 2026-10-28
### Validate rollover delivery and migration action boundaries
**Pattern:** Final plan review found that rollover could retire old remote refs before delivering the new epoch, that a fresh preview timestamp could invalidate an unchanged migration digest, and that a worker cycle would deadlock if migration kept its locks while waiting. Several later documentation patches also failed on mismatched or out-of-order contexts; one batched call had completed its first edit before a later patch failed.
**Rule:** Verify the new epoch at every destination before retirement. Bind approval to frozen preview data, compare explicit action before/after states, and release only owned locks before resuming the worker. After any failed multi-edit call, inspect which edits actually completed before retrying; generate narrow patches from current text.
**Tags:** planning, rollover, migration, locks
**Date:** 2026-10-28
### Separate retention policy approval from plan approval
**Pattern:** Independent review found that an expected-tip lease for deleting expired remote refs still conflicts with the active blanket no-force rule. General plan approval cannot silently authorize that exception.
**Rule:** Keep remote deletion disabled until the user separately and explicitly approves the deletion-only policy. Preserve remote checkpoints while that decision is pending; keep live activation behind the ship gate.
**Tags:** approval, git-retention
**Date:** 2026-10-28
### Record each approval gate's current state
**Pattern:** After the user approved the deletion-only exception, generic policy-approval wording in feature contracts still read as a pending request beside the dated authorization record.
**Rule:** State fulfilled authorization with its date and scope. Keep implementation approval, runtime opt-in, and live ship approval distinct from that fulfilled gate.
**Tags:** approval, documentation
**Date:** 2026-10-28
### Verify native spec migrations through discovery and content checks
**Pattern:** The new CLI did not discover separate product/tech artifact names as designs. A generated full-tree patch exceeded the tool output limit, and the drift checker rejected historical test-count prose in durable specs.
**Rule:** Use canonical dated design/plan names and verify discovery, links, unit IDs, unchecked steps and code blocks. Keep large generated patches in local files and apply them in bounded sections. Retain numerical historical evidence in release records and link it from current specs; format lesson tags for native queries.
**Tags:** spec, workflow, migration, documentation, validation
**Date:** 2026-10-29
### Verify merged PR histories directly
**Pattern:** The PR audit found linear remote-commit fixtures but no explicit two-parent PR merge. Omitting reconciliation in a disposable mutation made both new PR tests fail as expected. Initial discovery passed an absent optional `.agents` directory to `rg`, which exited 2.
**Rule:** Exercise PR merge ancestry, content preservation, both destination heads and an unchanged retry in disposable repositories. Check optional search roots before passing them to discovery commands; the active-rules digest already carries this rule.
**Tags:** repo-sync, git, testing, workflow
**Date:** 2026-10-30
### Distinguish process access denial from an absent owner
**Pattern:** A status audit's sandboxed `/bin/ps` probe raised `PermissionError: [Errno 1] Operation not permitted`. An authorized read-only retry found no process at the PID recorded in the Agents coordination lock.
**Rule:** Treat denied process inspection as unknown until a permitted probe runs. PID absence alone never authorizes removing another operation's lock; preserve its ownership and recovery records. The active rules already restrict removal to owned locks.
**Tags:** repo-sync, operations, locks, tooling
**Date:** 2026-10-30
### Reproduce ignored-parent deletions and recreation
**Pattern:** The live Brain error reproduced in a disposable test: candidate `git add -A` rejected tracked deletions beneath newly ignored parents. An edge-case fixture initially lost its parent directory after `git rm`; after correcting setup, `commit --only` was shown to include recreated ignored content following a staged deletion. One discovery command also repeated an absent optional-path probe.
**Rule:** Build the complete fixture first. Stage tracked updates separately from eligible additions, preserve already-staged deletions, and reject extant cached-deletion paths with `lstat` before a selected commit. Do not use force staging to suppress ignore errors. Check optional paths before searches.
**Tags:** repo-sync, git, testing, filesystem
**Date:** 2026-10-30
### Recover retained exclusions before changing pinned inputs
**Pattern:** The Agents exclusion outlived both recorded processes while its temporary reviewed helper disappeared. Recovery research hit a denied temporary semaphore, an unmatched shell glob and an absent old worktree. The helper was recovered from archived source with an exact reviewed hash; review then found that installing new executable bytes first would invalidate its original source pin. A digest patch also failed on out-of-order anchors; inspection confirmed no partial edit before a narrow ordered retry.
**Rule:** Preserve foreign exclusion and recovery records. Restore and verify the original protocol, obtain explicit release approval, and hold runner exclusion while releasing against original input pins before installing new bytes. Keep recovery probes within known paths and distinguish missing artifacts from permission failures.
**Tags:** repo-sync, operations, locks, recovery
**Date:** 2026-10-30
### Observe the real index when testing grouped commits
**Pattern:** All seven new staging regressions failed before implementation. The first fix run passed six, but a staged-group preservation hook inspected Git's `commit --only` temporary index and failed because the other group was intentionally absent there.
**Rule:** Check the actual repository index explicitly when testing preservation of unrelated staged work. Keep selected-commit temporary-index behavior separate from the real staged snapshot. Prove the recreated-deletion guard again between groups, after an earlier commit hook has run.
**Tags:** repo-sync, git, testing, grouped-commits
**Date:** 2026-10-30
### Check-ignore accepts literal stdin without pathspec mode
**Pattern:** The approved live adapter applied the protective ignore file, then `git --literal-pathspecs check-ignore --stdin -z` failed because check-ignore does not support literal pathspec magic. Runner exclusion and the original Agents exclusion remained retained; installation and release had not started. Review of the unexecuted recovery adapter found an unchecked second stat could adopt a replacement runner inode. A disposable cleanup regression reproduced that deletion before correction.
**Rule:** Use NUL-delimited stdin directly for check-ignore without the global literal-pathspecs option. Preserve partial-operation evidence and resume the exact owned runner/acquisition from recorded identities instead of re-running acquisition or deleting locks. Compare cleanup directly to the original receipt identity; never replace that authority with a new pathname stat.
**Tags:** repo-sync, git, operations, recovery
**Date:** 2026-10-31
### Validate semantic paths when reconciling accepted migrations
**Pattern:** After Brain synchronized, Agents' accepted origin migration and five accepted mirror PRs produced shared-control and 29 mirror conflicts. Git also silently applied active KPI code changes to historical archive duplicates. Review found missing canonical routine prompts, role-level ignores that did not protect shared project outputs, obsolete STATE startup/writes, missing authority links and a stale embedded reporting pack. Investigation also probed absent optional workflow paths, a nonexistent mirror source path and a nonexistent index stage before correcting the lookups.
**Rule:** Reproduce the automatic merge privately and compare its full index map before editing. Resolve base-relative changes into documented canonical producers, preserve archived snapshots and every transported source blob, and validate required file loads and ignore counterexamples. Treat historical STATE as optional read-only history where the accepted migration requires it. Run real reporting/preflight tests and deterministic pack parity checks before committing the inspected merge; never choose an entire conflict side.
**Tags:** repo-sync, git, migration, validation, privacy
**Date:** 2026-10-31
### Review working changes without manufacturing commits
**Pattern:** The skill's review-package helper rejected the empty commit range because this repair remained uncommitted under the explicit no-commit rule.
**Rule:** Review the actual working diff and new release artifacts when commits are not authorized. Do not create a commit to satisfy a review helper. Record the baseline and isolate unrelated working changes in the review brief.
**Tags:** repo-sync, review, tooling
**Date:** 2026-10-30

### Classify pending content before releasing exclusion
**Pattern:** Agents' retained lock was also preventing accidental publication of a private owner capability, runtime recovery files, relocated ignored archives, build caches and derived finance reports. Old ignore rules no longer covered their new locations.
**Rule:** Before resuming autosync, test exact ignore changes against all pending paths and maintained-source counterexamples. Honor existing archive exceptions and reporting-retention policy, preserve every local file, and include the protective patch in live release approval. The repository secret scan must never read a failure as clean (2026-12-27): run it on every change, treat `git grep` `error:` output as "cannot scan" even at exit 0 or 1, and report path and line only.
**Tags:** repo-sync, operations, secrets, ignore-rules
**Date:** 2026-10-30

### Check staged deletions before restaging each group
**Pattern:** A late edge case reproduced a guard gap: a preceding commit hook recreated a nonignored cached deletion, and group staging re-added it before the pre-commit guard could see the deletion. Its regression failed by committing and pushing the recreated content. An independent helper fixture also initially used a disallowed temporary-directory prefix; the corrected disposable namespace passed all checks.
**Rule:** Check recreated cached deletions before real group staging as well as immediately before the selected commit. Test both ignored and eligible recreations after a previous group's hook. Match fixture namespaces to the validating producer's actual schema.
**Tags:** repo-sync, git, testing, grouped-commits
**Date:** 2026-10-30

### Compound the publication tree without losing pending work
**Pattern:** Pre-merge drift rejected completed and unfinished feature documents together; the root also still described an unchanged JavaScript baseline after the repair. Discovery repeated an absent optional path. A whole-file patch used unsupported delete/add operations for the same target and failed before changing files; target hashes confirmed no partial edit.
**Rule:** Publish current contracts and dated evidence, retire only completed artifacts, and preserve unfinished proposals and stable unit IDs in a hashed local bundle. Verify the exact publication snapshot with the entire current suite and spec/drift checks. Inspect targets after patch failure, then use supported whole-file replacement. Check optional search roots before invoking discovery.
**Tags:** repo-sync, spec, workflow, documentation, validation
**Date:** 2026-10-31

### Verify Git metadata and signing access separately
**Pattern:** A writable checkout did not allow locking .git/config. The signed publication commit failed with `Couldn't get agent socket?` although the configured socket existed. HEAD stayed at the base and the reviewed index remained staged.
**Rule:** Inspect actual Git state, HEAD and index after a metadata or signing failure, then retry the authorized signed commit with agent-socket sandbox access. Preserve the configured socket, hooks and signing policy; never create an unsigned fallback.
**Tags:** repo-sync, git, signing, sandbox, publication
**Date:** 2026-10-31

### Rebaseline preserved port plans and their client seams
**Pattern:** Plans preserved before the Node repair still pinned a historical suite/toolchain, omitted newer staging cases and bypassed the engine selector in a custom-environment test. Review also found request-ID deduplication conflicting with the protocol, no snapshot watermark and an unassigned daemon/history adapter. Initial discovery again passed an absent optional directory to `rg`, which exited 2; a review probe also used a missing skill path and exited 1. A link audit caught a new interface link pointing to an assumed heading rather than its actual producer heading. Later review found a retry API with no key handoff and a registry mode call ordered before daemon startup.
**Rule:** Compare port plans with current source and actual test names, not dated counts. Route every service invocation through the selected engine and adapt executable identity explicitly. Use client/key/payload replay, a snapshot sequence for subscription recovery and a producing unit for every cross-feature adapter. Check producer headings and local link anchors after edits. Test optional search roots before passing them to discovery.
**Tags:** repo-sync, planning, parity, protocol, validation, workflow
**Date:** 2026-11-01

### Keep shared visual identity canonical and follow artifact links
**Pattern:** The cyberpunk direction needed a shared design contract while the desktop proposal still prescribed a neutral visual style. Discovery guessed a `tauri-application-plan.md` filename instead of following the existing plan link; `rg` exited 2 before the correct artifact was read. Review also found wording that could confuse a neutral base brand mark with required native tray status variants.
**Rule:** Store cross-cutting visual tokens and rationale in the root design document, then reference it from feature specs and implementation plans. Resolve proposal paths from metadata or existing links before searching. Preserve stable unit IDs and distinguish a generated concept from production vector/icon assets and rendered acceptance evidence. Allow clear monochrome tray state variants without requiring brand color to interpret them.
**Tags:** design, documentation, planning, workflow, validation
**Date:** 2026-11-02

### Verify the same roots, processes and binaries
**Pattern:** The port reproduced a lexical versus physical root mismatch, lost stdin after output EOF, and overflowed a test stack with inline buffers. APFS path aliases, Git fixture maintenance and ambient signing obscured isolated failures. The build-only release rehearsal hit WouldBlock on a second ownership admission on hosted macOS arm64. Twenty native runs of the ownership suite passed. Tool and review probes assumed missing shims, report paths or copied relative links. A test-only rebuild changed the executable hash, and the unit audit initially counted only plans with YAML unit lists.
**Rule:** Verify both root resolutions before Git. Keep stdin independent, bound output and observe cleanup with live descendant tests. Isolate fixture Git policy, distinguish filesystem limits from failures, and capture exact artifacts and commands after they exist. Compare both suites by case name against a fixed binary and count stable units from their headings.
**Tags:** repo-sync, git, rust, filesystem, processes, testing, workflow
**Date:** 2026-11-20

### Keep unfinished proposals outside the publication snapshot
**Pattern:** Pre-merge drift rejected twelve retained feature artifacts, including six unfinished proposal pairs, although root validation passed. Snapshot validation then caught four root links into excluded proposals. A sandboxed remote probe failed DNS; the approved network retry fetched the same base successfully. A no-index whitespace audit initially misread the normal differences exit code 1 as a defect. The compatibility entrypoint also still described the implemented Rust engine as planned.
**Rule:** Preserve unfinished proposals with hashes and stable IDs before preparing an exact publication manifest. Remove stale root links from that snapshot, describe source and deployment separately, and run drift plus link checks on the same tree that will be published. Interpret no-index diff status with its diagnostics.
**Tags:** repo-sync, spec, publication, parity
**Date:** 2026-11-21

### Verify live Git access before a scheduler swap
**Pattern:** The approved Rust candidate and all local pins matched. Both `origin` heads matched their local branches, while both configured GitHub mirror probes returned `Repository not found`. The GitHub connector could see both repositories. An SSH identity probe stopped at its scheme assertion because the mirror URLs use HTTPS with the macOS Keychain helper. In the macOS isolation trial, App Sandbox refused both the developer tool launcher and external Homebrew Git. Signed bundled Git completed the same local transfers.
**Rule:** Check the actual URL scheme before probing credentials. Verify every required branch through the installed Git transport before replacing the scheduler. Treat connector visibility as separate evidence. Preserve the running job and pending work when live transport cannot satisfy the approved cutover. Exercise the exact bundled Git and its children inside the packaged sandbox. Verify unrelated file denial separately from byte and branch parity.
**Tags:** repo-sync, operations, release, credentials, git, sandbox
**Date:** 2027-01-01

### Check launchd admission separately from job execution
**Pattern:** The isolated scheduler rehearsal's first sandboxed bootstrap returned `Bootstrap failed: 5: Input/output error`. Plist lint and absence of the temporary job confirmed no successful activation; a narrow unsandboxed retry then completed the disposable cycle/failure/rollback checks.
**Rule:** Verify plist validity and the exact temporary label before retrying scheduler admission. Record the tested binary hash, observed exits and cleanup; keep disposable rehearsal evidence separate from installed-runtime or live-remote claims.
**Tags:** repo-sync, operations, scheduler, testing
**Date:** 2026-11-21

### Separate unavailable branch rules from empty checks
**Pattern:** After the signed parity PR was published, GitHub's branch-rules endpoint returned HTTP 403 with `Upgrade to GitHub Pro or make this repository public to enable this feature.` Exact-head status, workflow and signature queries still succeeded.
**Rule:** Report hosted checks and rule visibility separately. An empty status list does not prove checks are required or passed. Preserve the reviewed publication tree and record postpublication inspection limits without inferring approval or bypassing account restrictions.
**Tags:** repo-sync, publication, github, validation
**Date:** 2026-11-21
### Validate signed history as well as archived content
**Pattern:** The archive snapshot passed spec checks, but validation in the actual signed checkout found SF29 warnings for two root documents whose `updated:` dates preceded their publication commit.
**Rule:** Keep edited spec dates current and run history-aware validation in the actual signed checkout. Use the exact committed archive for publication drift when unfinished proposals remain local; archive-only validation cannot inspect commit dates.
**Tags:** repo-sync, spec, publication, validation
**Date:** 2026-11-21
### Rebase roadmap edits on the current spec
**Pattern:** A batched roadmap update failed to match a release-gate bullet. Review caught continuous sync depending on an undelivered checkpoint producer, storage treating all verified commits as checkpoints, and enrollment wording that could imply keeping the source worktree on its original branch.
**Rule:** Re-read the exact section after a failed patch. Verify feature IDs, dependencies and links. Keep storage receipts independent of history policy. State which existing branch refs survive enrollment and when the approved checkpoint branch switch occurs.
**Tags:** repo-sync, planning, spec, validation
**Date:** 2026-11-21
### Verify development tools independently
**Pattern:** RTK reported its version but its tracking database failed to open in the restricted environment. The minimal Rust toolchain built Mesh but lacked cargo fmt and cargo clippy. Initial downloads timed out. A Git URL rewrite routed a later HTTPS fetch through an unavailable SSH agent. Confirm the effective URL before retrying with the approved GitHub CLI. The workspace tests could not bind disposable Unix sockets in the sandbox. A pre-release fetch repeated the SSH rewrite failure and succeeded over HTTPS with the isolated GitHub CLI helper. Strict local validation flagged four spec dates against main history even though the shallow hosted spec job passed. The one-shot Linux guest checked Node syntax, but the full shared suite exceeded the first timeout. A longer run with Node test isolation disabled passed with two macOS-only skips.
**Rule:** Run underlying commands when RTK tracking is unavailable. Check the pinned toolchain for both lint components. Verify temporary archives against its manifest before running the matching tools directly. Run socket tests in an authorized environment with disposable fixtures. Record shallow and history-aware validation separately. Bound guest commands and retain per-command exits when a runner stalls.
**Tags:** repo-sync, workflow, verification, tooling
**Date:** 2026-12-25
### Check signing inputs and use ordinary script names
**Pattern:** A signature probe lacked a local allowed-signers file. A snapshot-copy loop used zsh's special `path` variable, which changed `PATH` and stopped `cp`.
**Rule:** Verify SSH signatures with the configured public signing key and a temporary allowed-signers file when needed. Use task-specific shell variable names and inspect partial snapshot state before retrying.
**Tags:** repo-sync, publication, signing, workflow
**Date:** 2026-11-22
### Verify PR metadata after a connector fallback
**Pattern:** The PR update connector reported a missing repository field even though the call supplied its declared parameter. The PR body stayed unchanged.
**Rule:** Read the current PR before retrying a failed write. For connector input errors, use the authenticated CLI with a body file, pin the PR head and base, and read the saved body back.
**Tags:** repo-sync, github, publication, workflow
**Date:** 2026-11-22
### Verify daemon boundaries and recovery receipts
**Pattern:** Integrating the release version required refreshing workspace packages in Cargo.lock even after a clean text merge. Check the actual branch tip and run a locked build. Development exposed recursive runner exclusion, broad remote advertisement matching and a stale `FETCH_HEAD` assumption. A sandbox denied Unix socket bind, and sandboxed `vibe-spec promote --dry-run` reported storage locked until scoped elevation. The pre-merge drift check rejected ten retained unrelated proposal artifacts. A restart fixture used Pending where the interrupted receipt needed Running; first partial and stale history cases needed explicit coverage.
**Rule:** Acquire runner exclusion before state reads and pass its ownership through nested work. Match the exact advertised ref and verify the fetched object. Test Unix sockets with an authorized disposable environment. Verify the holder before treating a storage error as a lock, and validate drift against the preserved publication snapshot. Pin receipt state for recovery tests and independently cover first partial delivery, stale evidence and retained verification history.
**Tags:** repo-sync, daemon, git, recovery, sandbox, testing
**Date:** 2026-12-11

### Recheck content after a change to main's history
**Pattern:** A sandboxed release query could not reach GitHub. An authorized metadata read confirmed the published version. Later, GitHub comparison returned no common ancestor even though the relevant spec and daemon files had identical blob IDs. The terminal PR had closed without merging. Appending this record hit SF15, so six blank separators were removed without changing earlier lesson text.
**Rule:** Check the current commit, PR merge state and published release independently. If comparison has no common ancestor, compare relevant file identities at both pinned commits before carrying a design forward. Recheck the publication base before integration.
**Tags:** repo-sync, planning, github, release
**Date:** 2026-12-25
### Separate the spec revision token from document content
**Pattern:** A document write rejected the file digest as revision_changed. A later read was blocked by a stale document lock. A sandboxed GitHub read failed and the first process check timed out.
**Rule:** Verify the exact holder and preserve unowned locks until authorized. Retry approved reads, compare the original content, supply the fresh context revision token to the document writer and verify the resulting bytes before validation.
**Tags:** repo-sync, planning, spec, locks, github
**Date:** 2026-12-25
### Scheduled menu bar reports and installation
**Pattern:** A successful delivery could look recent after an isolated merge line or an error before a repository log opened. Review also exposed premature failure during a second push and unreliable history after a clock or config change. The local cask required explicit Homebrew trust. The signed app passed bundle validation but its installed asset check waited for macOS approval. Sandboxed `iconutil` rejected even a known-good iconset. The supplied set encoded with scoped native access. A CLI fixture timed out during the package build and passed when the suite ran separately.
**Rule:** Bind delivery to the ordered push results of a single run. Treat a newer scheduler error as stale evidence. Test malformed records, configuration changes, wake and incomplete runs against a canonical disposable home. Verify the packaged reader separately from the installed app and preserve Gatekeeper. Try a known-good fixture before changing art for an encoder error. Decode the ICNS and check the packaged icon and embedded tray templates against the intended assets.
**Tags:** repo-sync, menu-bar, testing, release, packaging
**Date:** 2026-12-25
### Test capture, collaboration and recovery across changes
**Pattern:** The #41 publisher rejected a normal commit from another clone. A periodic scan delayed overdue sources. A new save invalidated history pages, excluded paths still matched and recovery could publish into a watched folder. A timeout could strand writer locks, and filtered history could scan without a page limit. The macOS preview test also relied on Git to round-trip control bytes. A sandbox warning prevented local reproduction until rerunning the fixture outside it. Four macOS restore previews on branches without commits failed at the Git branch check. The interruption test also requested a restore before the restart scan released the folder. A 384-file reproduction reached a paginated preview after the wait was fixed. A review from the checkout alone missed the external task plan. A large import stalled daemon requests. Restart tests caught a moved parent directory and a file replacement with identical bytes. Old requests could still register a one-way source. Watcher tests timed out on paused fixtures and a hidden push phase. Exact-head Intel CI timed out while waiting for the capture or push event, although the arm64 workspace run passed that case. The Intel retry passed the watcher case and then timed out waiting for the second source's first destination tip in the Python backup suite. Lint caught a duplicated fixture. A later remote commit could bypass an active conflict. Package inspection returned unverified under brief lock contention. The large history test created a populated ref without the matching index. Build both in synthetic saves so a missing index still stops publication. A reverted edit to a held file escaped a final tree comparison. Interrupted first imports could lose the approved base or strand the folder. A device URL rewrite redirected the main fetch to an unavailable agent. The large-tree fixture omitted its index. Incoming deletions looked like local edits. The compact menu build required a frontend build first. A restore could replace a concurrent edit before checking what moved. The packaged daemon stalled on a safe incoming link. Each retained policy kept an open file and obsolete manifest pages accumulated. The container client assumed Docker Desktop was installed. An offline first save looked unsaved. Enrollment hid incoming changes. Replacing a file with a directory or a directory with a file could strand an approved import. A second folder accepted the same decision key. Enrollment and sync decisions also accepted each other’s keys. Unrelated histories retried indefinitely and new tips could replace a branch awaiting review. A two-source test raced startup scans. Rejected transfers left objects in local history. A missing or rewound branch retried like a busy lock. Empty scans looked pending, and offline captures lost held-file details. Eleven different ignored names caused eleven rule directory builds for two rule sets. An enrollment test deleted the paths it expected to preview. Applying the whole large tree also exceeded its rescan wait. A separate entry exceeded the 300-line lessons limit. The GitHub setup wizard logged both login identifiers before daemon verification. The terminal test initially expected an authorization error from an observer that reported unsupported setup. On macOS, offline history could time out while another folder held the runner during startup. Delaying its Git reply reproduced the failure. A deletion review also raced the startup scan. After reconnecting the source, the old pending save was visible before the new scan released it. The history read then failed with a conflict. Review found interrupted container logins, repeated full extraction per page and numeric GitHub IDs in CLI output. Sandbox restrictions blocked socket and ignore fixtures. Review also caught a mismatched incoming tip and skipped archive entries after ignore changes. Intel CI timed out waiting for both scans before observing the resumed push. A new regression reproduced retained index stages after publication. An oversized blob evicted valid cached data and a Docker create timeout could lose the container ID. Paused sources hid pending saves. Proposal batches repeatedly searched all paths. The CLI used a shared confirmation for destination and folder changes. Clippy caught a needless fixture clone. The first JavaScript run failed its agent and merge fixtures after unusually long waits. A cleanup edit failed to compile because an inspection guard borrowed a moved value. Cancellation after login could strand a session while the daemon checked the preview. A combined review stopped at its step limit. Hidden proposals caused unbounded policy checks and policy errors looked like exclusions. An offline source prevented decision replay. Deletion review omitted incoming replacement files, held paths caused repeated scans and duplicate decisions silently replaced earlier entries. Legacy parsing panicked on Unix path bytes. Archive reads lacked continuation offsets and non-conflict approvals ignored proposal IDs. GitHub timed out creating the macOS artifact after the tests passed. Two Intel watcher fixtures exceeded eight seconds. Future macOS builds target Apple silicon. The v0.3.1 exclusion test ignored the first edit result and failed once before passing on retry. Ruby syntax passed but Homebrew rejected download pins directly inside on_macos.
**Rule:** Exercise remote-only commits, first import, held files and offline saves against both Git directory locations. Race branch deletion against push and edits against checkout. Verify the transaction’s old tip and retain the actual displaced file. Persist trusted tips separately from receipts. Keep exclusions across incoming ignore changes and test CLI conflict recovery after restart. Require reviewed consent before applying incoming changes to prior backups. Test slow captures with competing sources. Keep pages on the reviewed version and recheck exclusions. Check every declared writer before extraction and again before publication. Let the helper release locks on cancellation. Bound history work even for hidden entries. Wait only for transient source lock contention under runner exclusion and recheck ownership. Test moved storage, active writers and disconnected destinations. Run watcher tests without overlapping heavy suites. Test the Python interruption harness on macOS without waitid. Verify malformed URL fixtures through Git with NUL termination before checking the preview result. Distinguish a missing branch from a broken loose reference even on Git without `show-ref --exists`. After a writer restart, wait for the expected version with no pending scan before testing restore. Read every preview page before applying. Include the task design, plan and new files in the review. Run scans off the request worker. Check parent and file identities again before applying a decision. Test old requests, delayed decisions, paginated previews and interruptions through the packaged daemon. Preserve live push status and reuse the shared fixture. Test a conflict followed by a clean descendant, incoming ignore changes and held file replacements during install. Compare every incoming transition. Journal first imports before making commits and require the matching index before publishing. Retain prior proposals, renew their preview IDs on edits, and check exclusions after reading bytes. Retry only busy locks under the runner lease. Check the actual packaged UI and both status clients. Verify credential bytes at use and select only trusted installed container clients. Verify displaced entries before publishing to vacant names. Exercise incoming links and interruption. Bound retained descriptors and trace all live manifests under exclusion before reclaiming pages. Report pending versions across restart. Preview every incoming page against pinned tips and journal the complete reviewed subtree for type changes. Reserve each client key against its full decision before saving approval. Validate incoming histories in private transfer storage. Persist branch damage across outages and review repairs. Test empty, excluded and held files separately. Pin pending issues and identify retained bytes. Count actual rule directory builds. Exercise a large live preview and a later smaller tip with the same historical disclosures. Share the operation store across mutation types. Check key reuse before staging a proposal. Require descent from both trusted tips and tips awaiting review. Wait for all startup scans in shared-runner fixtures. Before reading offline history, wait for the connected folder’s expected version with no pending scan. The disconnected folder can still have an unsent save. After reconnecting it, match the pending version and require a completed scan reporting the unavailable destinations before reading history. Wait for idle scans, a free runner and the expected blocked sync state before requesting a review. Run branch probes in private transfer storage too. Keep helper identifiers out of diagnostics. Test rejected setup in a private terminal with a synthetic login and check both output streams. Test interruption during startup and login. Count extractions across interleaved pages. Check IDs above 2^53 in setup and preview output and reimport the saved grant. Pin incoming review tips and use stable archive offsets. Wait for resumed delivery and both expected versions after restart. Retire only pinned index files after the journal removal is durable. Evict on insertion and retry owned login discovery after a lost reply. Test the interactive deadline, paused reads and large proposal batches. Check the preview category before confirming a change. Reopen older receipts and test both mismatches before the valid confirmation. Keep the helper responsible for cleanup until the client acknowledges the verified result. Count hidden positions against each archive page and propagate policy errors. Replay matching receipts before opening live sources. Inspect both sides of file and directory replacements. Check ancestor and descendant boundaries with ordered lookups. Reject duplicate decoded paths within a batch. Keep native path bytes through parsing. Test archive reads across chunk boundaries and refuse proposals on unrelated previews. Verify three native archives and retain both Linux architectures. Confirm the first edit succeeded before expecting a stale preview. Run `brew style` on the rendered formula before tagging. Keep Mac download pins inside on_arm and the architecture requirement in on_macos.
**Tags:** repo-sync, testing, recovery, git, daemon, synchronization
**Date:** 2026-12-30

### A spawning child keeps a flock alive after close
**Rule:** Unlock a flock explicitly before dropping its file. A concurrent fork holds a copy of the descriptor until exec, so close alone or SIGKILL leaves the lock held for a moment. Harnesses that kill a process and restart it must wait for its locks to clear.
**Tags:** locks, ci, flaky
**Date:** 2027-01-02
