# Integrate Agents with the central sync tool

Use the existing central tool. Do not copy it into Agents. Do not create a second LaunchAgent.

## 1. Finish the repository repair in the Agents session

The target is `/Users/example/agents`, branch `main`.
At discovery, six specialist folders were staged as mode-160000 Git links, with no `.gitmodules` mapping. Some nested worktrees contained uncommitted files. The central tool refuses this state because parent commits cannot capture those files.

Finish the separately owned repair, preserve its histories, and review the resulting staged changes. This guide does not authorize or perform that repair.

Check the resulting parent index:

```bash
git -C "$HOME/agents" ls-files --stage | awk '$1 == "160000" { print }'
git -C "$HOME/agents" status --short --branch
git -C "$HOME/agents" remote -v
```

The first command must print nothing. Verify that intended specialist files are regular entries in the parent index. Keep the existing binary and secret ignore rules. Do not force-add excluded files.

## 2. Register Agents

Edit `/Users/example/.config/repo-sync/repos.json`.
Append the object in `/Users/example/.local/share/repo-sync/repos.agents.example.json` to the existing `repos` array. Keep the existing Brain entry.
The paths, URLs and group names in that file and in this guide are examples. Replace them with your own before you save.

The example entry specifies these remotes:

- `origin`: `git@git.example.com:example/agents.git`
- `mirror`: `https://git.example.org/example/agents.git`

Keep all seven commit groups from the example. They create separate commits for each specialist and `main-agent`. Remaining paths use a shared-layer commit. This preserves the repository's separation of agent changes and explicit-path staging. The tool uses Conventional Commit subjects, as required by the session's global rules.

Each entry requires a unique ID and absolute path, a branch, a commit subject, and exactly the two expected remotes. No credentials belong in this file. Unknown keys, overlapping group paths, and malformed types are errors.

Install the verified native binary first. [Build and install](docs/operators/operations.md#build-and-install-on-macos)

## 3. Check without changing Agents

```bash
"$HOME/.local/share/repo-sync/meshed" --check
"$HOME/.local/share/repo-sync/meshed" --repo agents --dry-run
# From the Meshed source checkout
cargo test --workspace --locked
```

Confirm the dry run succeeds and reports the expected pending paths. A dry run does not test network credentials, hooks, or signing. Resolve those before scheduling. Do not disable SSH signing to bypass an unavailable key.

## 4. Approve and run the first real Agents sync

This command commits eligible staged and unstaged files and pushes the final snapshot to both remotes:

```bash
"$HOME/.local/share/repo-sync/meshed" --repo agents
git -C "$HOME/agents" rev-parse HEAD
git -C "$HOME/agents" ls-remote origin refs/heads/main
git -C "$HOME/agents" ls-remote mirror refs/heads/main
```

All three commit IDs must match. Check `~/Library/Logs/repo-sync/agents.log` for successful results from both remotes. If either push fails, the next run retries without requiring a new commit.

## 5. Use the existing shared schedule

If the LaunchAgent is already running for Brain, it reads the updated configuration on its next cycle. No reload or second schedule is needed.
If it is not enabled, follow the [shared LaunchAgent instructions](docs/operators/operations.md#enable-the-shared-fifteen-minute-schedule) after approving activation. Its label is `com.lennarddib.repo-sync`, with a 900-second interval.

Update the Agents operations documentation to name this central tool and its config. Do not reintroduce a per-repository sync script. Other repositories can later use another reviewed entry in the same config.

## Handoff for the Agents session

"Finish the separately owned nested-repository repair. Then integrate the existing central tool using `/Users/example/.local/share/repo-sync/INTEGRATE-AGENTS.md`. Keep Brain registered. Use the supplied per-agent commit groups. Run checks and a read-only dry run first. Follow the session's verification-to-ship gate before the first real commit/push or schedule activation. Do not create another sync implementation."
