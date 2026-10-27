# Central repo-sync active rules

- Operate only on explicitly configured canonical repository roots and expected remotes.
- Acquire exclusion before reading state used for writes. Remove only owned locks.
- Preserve signing, hooks, source contents, ignored files, and unrelated staged groups.
- Use literal NUL-delimited paths. Use canonical paths in lock tests.
- Reject overlapping staged/unstaged versions. Validate the entire candidate in private index/object storage before committing groups.
- Remove inherited Git routing variables before running Git.
- Fetch both configured branch tips successfully before local commits, merges, or pushes. Validate fetched trees and history first.
- Reconcile only captured configured origin/mirror tips, in that order, using fast-forwards or normal nonconflicting merges on a clean tree. Protect ignored files.
- Never force-push, rebase, reset, autostash, auto-abort, select a conflict winner, clear Git locks, or repair nested repositories. Preserve failed merge state and block pushes.
- Disable rerere replay per merge; `--no-rerere-autoupdate` alone is insufficient. Reject custom per-branch mergeOptions before changing repository state.
- Test with disposable repositories. Keep real commit/push and scheduler activation behind the user's ship gate.
- Record failed commands, reverted changes, and defects in `.spec/lessons.md`.
- Pin the verified SSH agent socket for Git transport and scheduled signing. Test actual Git children, not just ssh-add.

## Development project rules

- Develop in `/Users/lennarddib/Development/repo-sync`; the installed runtime is a separate copy.
- Run `node --check repo-sync.mjs`, `node --check repo-sync.test.mjs`, and `node --test repo-sync.test.mjs` before claiming verification.
- Do not run the executable against its default live configuration during development checks. Use disposable test repositories.
- Install a development version or change the running scheduler only after a reviewed release and explicit approval.
- Create commits only on an explicit user request. The development remote is `https://github.com/LennardZuendorf/meshed.git`, branch `main`.
- Read `.spec/lessons.md`. Inspect the actual configuration keys, count sync attempts by terminal events, and inspect stdout failures as well as stderr. Resume from Git history and operation markers, not a separate state file.
- Before claiming an operational fix, verify the installed hash, a completed scheduler exit, and live remote branch heads; passing source tests alone are insufficient.
- Git metadata may require separate sandbox elevation even when project files are writable; inspect state before retrying an authorized operation.
- Filter the final empty record when parsing NUL-terminated Git output.
