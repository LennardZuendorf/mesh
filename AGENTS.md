# Central repo-sync active rules

- Operate only on explicitly configured canonical repository roots and expected remotes.
- Acquire exclusion before reading state used for writes. Remove only owned locks.
- Recover retained exclusions against their original input pins before replacing installed source; hold runner exclusion throughout.
- Classify pending paths and protect private runtime/generated artifacts before releasing a retained exclusion; preserve existing ignore exceptions and local files.
- For inspected migration recovery, verify canonical producer paths and archive boundaries against both base-relative change sets; validate the complete combined tree privately.
- Preserve signing, hooks, source contents, ignored files, and unrelated staged groups.
- Use literal NUL-delimited paths. Use canonical paths in lock tests.
- Pass NUL-delimited paths directly to `check-ignore`; that command rejects global literal-pathspecs mode.
- Reject overlapping staged/unstaged versions. Validate the entire candidate in private index/object storage before committing groups.
- Stage tracked updates separately from eligible additions. Refuse recreated staged deletions, including dangling symlinks, before group staging and commits.
- Remove inherited Git routing variables before running Git.
- Fetch both configured branch tips successfully before local commits, merges, or pushes. Validate fetched trees and history first.
- Reconcile only captured configured origin/mirror tips, in that order, using fast-forwards or normal nonconflicting merges on a clean tree. Protect ignored files.
- Never force-push, rebase, reset, autostash, auto-abort, select a conflict winner, clear Git locks, or repair nested repositories. Preserve failed merge state and block pushes.
- User-approved scope (2026-12-23): the ban on selecting a conflict winner applies to version 1 repositories. Enrolled folders, and enrolled repositories whose user turned automatic resolution on, once implemented, resolve conflicts only as `docs/spec/tech-conflicts.md` defines and must keep both versions recoverable. Every other rule here still applies to them, including no force-push, rebase or reset.
- User-approved exception (2026-10-28): use `--force-with-lease=<owned-ref>:<expected-oid>` only with an empty source deletion refspec for exact Meshed-owned checkpoint refs. Require the youngest checkpoint to be at least 24 elapsed hours old, verified daily coverage and new-epoch delivery at every required destination, matching ownership/tips, and no pending or unexpected manual work. Never use this exception for branch updates, daily-history rewrites, broad pruning, or foreign refs. Disposable tests require implementation approval; live use requires the separate ship approval.
- Disable rerere replay per merge; `--no-rerere-autoupdate` alone is insufficient. Reject custom per-branch mergeOptions before changing repository state.
- Test with disposable repositories. Keep real commit/push and scheduler activation behind the user's ship gate.
- Record failed commands, reverted changes, and defects in `docs/spec/lessons.md`.
- Compound current contracts in the root; preserve unfinished proposals, hashes and unit IDs outside the publication snapshot; validate that exact tree and its links before PR creation. Run history-aware validation in the actual signed checkout too.
- Resolve the spec root with `vibe-spec root`; use `docs/spec/` for durable docs and `docs/superpowers/{specs,plans}/` for active feature designs/plans. Run `vibe-spec validate`; preserve unit IDs and approvals when migrating documentation.
- Check optional workflow and skill paths before reading them; locate missing named skills before retrying.
- Require a clean resolved checkpoint containing verified daily publication before checkpoint-epoch rollover.
- Keep covered checkpoint boundaries separate from daily publication parents; test multi-day catch-up with independent remote work.
- Pin the verified SSH agent socket for Git transport and scheduled signing. Test actual Git children, not just ssh-add.
- Verify all required live branches through their configured Git transport before a scheduler swap. Connector visibility does not prove that the installed Git credentials can reach a mirror.
- Rebaseline port plans against every current test; route custom-environment service invocations through the selected engine and adapt executable-identity assertions explicitly.
- Reject configured parent segments when lexical and physical resolution select different roots. Use the verified canonical path for the repository lock and Git subprocesses.
- Drive Git stdin independently of output EOF, bound combined capture before append, and use heap buffers for nested async calls. Test process cleanup with bounded waits and live descendants.
- Verify shared parity by case name against a fixed binary. Distinguish filesystem capability limits from passing worktree tests and preserve actual Git byte transport coverage.
- Use client/idempotency-key/payload for mutation replay, and carry snapshot sequence through event subscription. Assign each cross-feature adapter to a producing unit.
- Keep cloud Git receipts independent of checkpoint policy. Verify that named feature gates deliver each producer before a downstream consumer starts.
- Use the underlying read-only commands if the RTK tracking database cannot initialize.
- Check SSH commit signatures with an explicit allowed-signers file. Use task-specific shell variables and inspect a partial publication copy before retrying.
- Pin the PR head and base before falling back to the authenticated CLI for connector input errors. Verify the saved metadata afterward.
- Keep shared visual tokens in the root design spec; follow exact feature artifact links and verify real icon/accessibility evidence separately from concept images.

## Development project rules

- Develop in a source checkout; the installed runtime is a separate copy.
- Run `node --check repo-sync.mjs`, `node --check repo-sync.test.mjs`, and `node --test repo-sync.test.mjs` for Node changes.
- Run the locked Cargo workspace build and tests, formatting check and Clippy with warnings denied before claiming verification.
- Do not run the executable against its default live configuration during development checks. Use disposable test repositories.
- Install a development version or change the running scheduler only after a reviewed release and explicit approval.
- Create commits only on an explicit user request. The development remote is `https://github.com/LennardZuendorf/mesh.git`, branch `main`.
- Use `type: summary` or `type(scope): summary` for every commit subject and PR title, including drafts and stacked PRs. Choose `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`, `revert`, `style` or `test`. A scope may contain ASCII letters, digits, dots, underscores, slashes and hyphens. Use `!` before the colon for breaking changes. Examples include `fix(cli): handle spaces` and `docs: explain setup`.
- We always squash merge. Write the PR title as the final commit subject. Pass it explicitly with `gh pr create --title` and read it back with `gh pr view <number> --json title --jq .title` after creating or editing a PR. Correct a missing prefix before handing it off. Preserve the prefix when merging.
- Read `docs/spec/lessons.md`. Inspect the actual configuration keys, count sync attempts by terminal events, and inspect stdout failures as well as stderr. Resume from Git history and operation markers, not a separate state file.
- Before claiming an operational fix, verify the installed hash, a completed scheduler exit, and live remote branch heads; source tests or disposable scheduler rehearsals alone are insufficient.
- Git metadata and signing-agent access may require separate sandbox elevation even when project files are writable; inspect HEAD/index before retrying an authorized signed operation.
- Filter the final empty record when parsing NUL-terminated Git output.

## CI and tests

CI runs only what the changed files can affect. The contract is [docs/spec/tech-ci.md](docs/spec/tech-ci.md). Keep it that way:

- **One pull request workflow.** Add a step or job to `ci.yml`, never a second workflow for pull requests. `release.yml` runs on tags.
- **Shared names only.** Jobs are `changes`, `spec`, `lint`, `test`, `test (macos)`, `e2e (macos)` and `ci`. `ci` is the one check a ruleset requires.
- **The rules say what to skip.** They live in `scripts/changes.mjs`. When you add a top-level folder, add a
  rule and a case in `scripts/changes.test.mjs`. A path without a rule runs everything.
- **Tests have a place.** Behaviour both engines share goes in `repo-sync.test.mjs`; Rust tests go in
  `crates/<crate>/tests/`. Name a test after the behaviour it covers.
- **Test the product.** Do not add tests that pin docs wording, source text or the shape of CI.
- **Run `task check` before you push.** It picks the same checks as a pull request.

<!-- vibe:active-rules:start -->
<!-- Generated from the spec lessons.md by `vibe flow render active-rules --write`. Do not edit
     by hand; edit lessons.md and re-run during compound. Top 5, pinned first. -->

### Active Rules

- **Test capture, history and recovery across changes** — Test slow captures with competing sources. Keep pages on the reviewed version and recheck exclusions. Check every declared writer before extraction and again before publication. Let the helper release locks on cancellation. Bound history work even for hidden entries. Wait only for transient source lock contention under runner exclusion and recheck ownership. Test moved storage, active writers and disconnected destinations. Run watcher tests without overlapping heavy suites. Test the Python interruption harness on macOS without waitid. Verify malformed URL fixtures through Git with NUL termination before checking the preview result. Distinguish a missing branch from a broken loose reference even on Git without `show-ref --exists`. After a writer restart, wait for the expected version with no pending scan before testing restore. Read every preview page before applying.
- **Recheck content after a change to main's history** — Check the current commit, PR merge state and published release independently. If comparison has no common ancestor, compare relevant file identities at both pinned commits before carrying a design forward. Recheck the publication base before integration.
- **Scheduled menu bar reports and installation** — Bind delivery to the ordered push results of a single run. Treat a newer scheduler error as stale evidence. Test malformed records, configuration changes, wake and incomplete runs against a canonical disposable home. Verify the packaged reader separately from the installed app and preserve Gatekeeper. Try a known-good fixture before changing art for an encoder error. Decode the ICNS and check the packaged icon and embedded tray templates against the intended assets.
- **Separate the spec revision token from document content** — Verify the exact holder and preserve unowned locks until authorized. Retry approved reads, compare the original content, supply the fresh context revision token to the document writer and verify the resulting bytes before validation.
- **Verify development tools independently** — Run underlying commands when RTK tracking is unavailable. Check the pinned toolchain for both lint components. Verify temporary archives against its manifest before running the matching tools directly. Run socket tests in an authorized environment with disposable fixtures.
<!-- vibe:active-rules:end -->
