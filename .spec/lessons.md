# Lessons

## Canonical paths in lock fixtures

Pattern: A lock-exclusion test used macOS's `/var` alias while the runner hashed its canonical `/private/var` path. It placed a lock at the wrong name.
Rule: Canonicalize fixture repository paths before constructing a pre-existing lock. Prove exclusion through unchanged HEAD and preserved lock bytes.
Date: 2026-10-21

## Preserve staged versions

Pattern: A file staged with version B and then reverted to HEAD's version A in the working tree lost B during automatic staging.
Rule: Reject overlapping staged and unstaged paths before writing any real index. Never silently choose one version.
Date: 2026-10-21

## Validate the whole candidate before grouped commits

Pattern: An earlier group committed before a later untracked nested repository became a gitlink.
Rule: Stage all proposed paths in an exclusive temporary index first. Reject gitlinks before any real index or HEAD changes. Use private temporary object storage too, so validation does not write the real object database.
Date: 2026-10-21

## Sanitize inherited Git routing

Pattern: GIT_DIR plus GIT_WORK_TREE made another clone's metadata appear to belong to the configured working tree.
Rule: Remove repository-routing, index, object-directory and per-command config override variables before invoking Git. Add temporary overrides only inside the explicitly owned candidate-validation operation.
Date: 2026-10-21

## Repository identity and nested Git

Pattern: An empty ChatGPT folder differed from the real vault. Directory-case and nested-repository assumptions produced incorrect initial diagnoses.
Rule: Check canonical top-level, index entries, directory identity, and remote SHAs. A nested Git directory alone does not prove missing parent-tracked files.
Date: 2026-10-21

## Initial test and command failures

Pattern: The new CLI was absent during the required initial test run. Host discovery also tried history before HEAD existed and encountered absent optional paths. Exa discovery omitted a required schema field twice. macOS denied a sandboxed crontab read; the approved read-only retry confirmed no crontab.
Rule: Distinguish intentional TDD failures, missing optional resources, and access failures from repository defects. Check HEAD and path existence first. Supply both Exa `query` and `objective`. Never infer an empty schedule from a denied read.
Date: 2026-10-21

## Automatic permission review timeout

Pattern: The first central-file installation request timed out during automatic permission review. It did not execute. One permitted retry succeeded.
Rule: Treat a permission-review timeout as an incomplete action, not evidence that the action is unsafe or installed. Retry only as authorized, then verify real installed outputs.
Date: 2026-10-21

## Verify scheduler activation and remote authentication separately

Pattern: On 2026-10-22, launchctl reported no shared sync service and the production log directory was absent. GitHub mirror remained at aed20b95bc1ce356f3215162fea78c6289cabaa5. Enterprise SSH verification failed with Permission denied (publickey).
Rule: Installed code and passing dry runs do not prove an active scheduler, successful remote pushes, or unattended SSH access. Report those states separately.
Date: 2026-10-22

## Pin the active SSH agent in Git transport and launchd

Pattern: Bitwarden exposed the expected key and direct SSH authenticated, but Git SSH children received the empty system launchd agent socket and denied publickey authentication. Explicit IdentityAgent authenticated immediately. The old LaunchAgent renderer also omitted SSH_AUTH_SOCK.
Rule: Configure a verified absolute sshAuthSock. Pin IdentityAgent for transport and SSH_AUTH_SOCK for signing and the job environment. Preserve signing and require normal Bitwarden approval. Test the actual Git child environment and signed commits, not only ssh-add.
Date: 2026-10-22

## Activation regression evidence

Pattern: Direct SSH and a temporary signed commit succeeded while Git transport denied publickey because its child selected a different socket. An environment-printing SSH wrapper proved the distinction; attempting to substitute /usr/bin/env directly was not a valid SSH-argument probe. The new sshAuthSock regression initially failed on the missing schema field.
Rule: Trace the actual child environment with a compatible wrapper, then test explicit IdentityAgent and LaunchAgent EnvironmentVariables. Verify both remote SHAs and launchd's actual exit code. Passing tests and a dry run alone do not prove a live sync.
Date: 2026-10-22

## Development setup and operational audit lessons


## Thread discovery limits

Pattern: `list_threads({limit:60})` failed because the tool accepts at most 50 entries. The retry with `limit:50` succeeded.
Rule: Keep `list_threads` requests at 50 entries or fewer. Validate tool results before using their contents.
Date: 2026-10-22

## Inspect configuration keys before audit scripts

Pattern: A read-only status script assumed a `repositories` key and failed with `KeyError: 'repositories'`. The installed configuration uses `repos`; the corrected script succeeded.
Rule: Inspect the actual configuration schema before writing an audit parser. Do not infer field names from prose.
Date: 2026-10-26

## Use terminal events to count sync attempts

Pattern: A 60-second grouping heuristic merged nearby activation runs. The logs also advanced during the audit. Successful cached remote refs did not reflect later remote-side changes, and an empty scheduler stderr file concealed push failures logged on stdout.
Rule: Count each repository attempt at its mirror result or repository-level failure. Freeze the audit endpoint, separate scheduler duplicates and dry runs, and count individual commit events. Treat cached refs and empty stderr as insufficient evidence of current remote health.
Date: 2026-10-26

## Independent writes to a push mirror

Pattern: The Agents GitHub mirror received commit `8669868` after the last common snapshot. The local scheduler then rejected pushes because that remote work was absent locally.
Rule: The original push-only version required manual reconciliation; this is superseded by the approved captured-tip fetch-and-merge cycle. Preserve both histories, inspect actual ancestry, and never treat cached refs as current remote evidence. Convert timestamps with `Europe/Stockholm` to account for daylight saving changes.
Date: 2026-10-26

## Codex project registration capability

Pattern: Codex project tools exposed listing and membership changes but no project creation. Computer Use denied access to `com.openai.codex` for safety reasons.
Rule: Prepare and verify the source folder, then have the user add it through Codex. Do not bypass the app restriction or edit Codex's internal registration files.
Date: 2026-10-26

## Fetch-and-merge test-first evidence

Pattern: The approved reconciliation tests ran before production changes: 42 tests, 25 passed, 17 failed for absent fetch/merge/barrier behavior. Existing tests and the ignored-file preservation characterization passed.
Rule: Use disposable writers and bare remotes to prove both histories converge, and use branch/index/file assertions to prove failed reconciliation cannot push or discard work. Keep the already-held ignored-file guarantee as a regression when adding merges.
Date: 2026-10-26

## Reconciliation safety boundaries

Pattern: Remote-only commits caused repeated push rejection. The new cycle fetches both branch tips, validates the captured trees, then saves and merges before pushing. Fetch failure must not create a partial local save, and conflicts must not trigger an automatic abort that could discard concurrent edits.
Rule: Require both fetches, merge immutable validated tips on a clean tree, protect ignored files with `--no-overwrite-ignore`, preserve conflict state, and use Git history/operation markers for resumption. Recheck branch/HEAD and tree after merges and before pushes.
Date: 2026-10-26

## Disable saved resolution replay, not only index autoupdate

Pattern: Independent review and a failing regression showed that `--no-rerere-autoupdate` leaves the index unmerged but still replaces conflict file content with an old cached resolution. The focused regression initially failed with `remembered resolution` instead of the two conflict sides.
Rule: Run syncer merges with command-scoped `rerere.enabled=false`, keep conflict files and merge state intact, and preserve the repository's saved rerere configuration. Verify the behavior with a genuinely trained disposable rerere cache.
Date: 2026-10-26

## Reject hidden branch merge strategies

Pattern: A failing regression using `branch.main.mergeOptions=-s ours` showed that Git could report a successful two-parent merge and push it while omitting the remote tree's changes.
Rule: Refuse non-empty custom per-branch mergeOptions during preflight instead of silently choosing a configured winner. Preserve the setting for manual review; do not change user Git configuration.
Date: 2026-10-26

## Verify the installed release and real convergence

Pattern: The new implementation passed 44 tests but the old installed version kept rejecting the Agents mirror until the approved release was actually installed. On deployment, a signed merge preserved the remote-only KPI commit and the local history, and both remote branch tips matched local HEAD.
Rule: Distinguish tested source from installed code. Acquire runner exclusion, preserve a rollback copy, verify the installed hash, and prove a real completed scheduler cycle plus exact remote heads before claiming an operational fix.
Date: 2026-10-27

## Git metadata has a separate sandbox boundary

Pattern: Publication had write access to the project directory, but `git remote add origin` failed with `could not lock config file .git/config: Operation not permitted` before making a Git change.
Rule: Check actual Git state after a sandbox denial and retry the user-authorized metadata operation with the required elevation. Parent directory write permission does not prove `.git` metadata is writable.
Date: 2026-10-27

## Ignore the final empty NUL record

Pattern: The initial publication check split NUL-terminated `git ls-files --stage -z` output and counted the final empty record as a file. The assertion stopped after remote setup and staging, before committing.
Rule: Filter the empty terminator record when parsing NUL-delimited Git output. Resume from inspected state rather than repeating an already-completed remote addition.
Date: 2026-10-27
