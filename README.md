# Mesh

<img src="docs/assets/icon.svg" alt="" width="96" align="right">

**Keep a local Git folder and two remotes on the same commit.**

[![release](https://img.shields.io/github/v/release/LennardZuendorf/mesh?sort=semver&label=release&labelColor=2A2A30&color=5B8DEF)](https://github.com/LennardZuendorf/mesh/releases/latest)
[![ci](https://img.shields.io/github/actions/workflow/status/LennardZuendorf/mesh/ci.yml?branch=main&label=ci&labelColor=2A2A30)](https://github.com/LennardZuendorf/mesh/actions/workflows/ci.yml)
[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5C5C66?labelColor=2A2A30)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Configuration](#configuration) · [Schedule](#run-it-on-a-schedule) · [Operations](docs/operators/operations.md)

Mesh is for a folder you edit locally while other people, or agents, merge pull requests on
either of its two remotes. Each run commits your changes, merges what is new on both remotes
and pushes the result. After a successful run, the local branch, `origin` and `mirror` are at
the same commit.

It uses your own Git setup, including hooks, signing and ignore rules. It never force-pushes,
rebases or picks a winner in a conflict.

## Install

The command is called `meshed`. It runs on macOS and Linux, on arm64 and x86_64, and needs
`/usr/bin/git`.

Homebrew:

```sh
brew install LennardZuendorf/tap/mesh
```

Cargo, from `main`:

```sh
cargo install --git https://github.com/LennardZuendorf/mesh --locked meshed-cli
```

Archives and `SHA256SUMS` are on the
[releases page](https://github.com/LennardZuendorf/mesh/releases/latest).

Packaged installs give you the latest release; this page describes `main`.

> [!WARNING]
> `meshed` without a mode is a live sync. It reads `~/.config/repo-sync/repos.json` and
> commits, merges and pushes every repository listed there. Try `--check` and `--dry-run` first.

## Quick start

This trial uses a throwaway folder with two local remotes, so it cannot touch your own
repositories. Run all of it in one shell.

**1. Create a folder with two remotes.**

```sh
root=$(cd "$(mktemp -d)" && pwd -P)
git init -q --bare -b main "$root/origin.git"
git init -q --bare -b main "$root/mirror.git"
git init -q -b main "$root/work"
cd "$root/work"
git remote add origin "$root/origin.git"
git remote add mirror "$root/mirror.git"
git commit -q --allow-empty -m "chore: start"
git push -q origin main
git push -q mirror main
```

**2. Describe it in a configuration and check the file.**

```sh
cat > "$root/repos.json" <<EOF
{
  "version": 1,
  "repos": [
    {
      "id": "trial",
      "path": "$root/work",
      "branch": "main",
      "commitMessage": "chore(sync): save changes",
      "remotes": [
        {"name": "origin", "url": "$root/origin.git"},
        {"name": "mirror", "url": "$root/mirror.git"}
      ]
    }
  ]
}
EOF
meshed --config "$root/repos.json" --check
```

Expect `Configuration OK: trial`.

**3. Edit a file and preview the sync.**

```sh
echo "hello" > note.md
meshed --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs" --dry-run
```

The line should report `1 changed paths`. A dry run does not contact the remotes, so it says
nothing about access or signing.

**4. Sync.** Run the same command without `--dry-run`.

```sh
meshed --config "$root/repos.json" --state-dir "$root/state" --log-dir "$root/logs"
```

The last two lines show the same commit on both remotes:

```text
trial: origin OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
trial: mirror OK 9a9b5677dad7cbfc0d73a3dea88dbb6ecbd83460
```

## How a run works

1. **Fetch** the branch from both remotes. If either fetch fails, that repository stops before
   anything is committed.
2. **Commit** your local changes. A file with both staged and unstaged edits stops the run, so
   you can choose what to keep.
3. **Merge** `origin`, then `mirror`. On a conflict, Mesh leaves the files and the merge state
   for you to resolve and pushes nothing.
4. **Push** the same commit to each remote on its own. If one rejects it, the other keeps the
   work and the next run tries again.

A problem in one repository does not stop the others, but the exit status is then nonzero.

## Configuration

The default file is `~/.config/repo-sync/repos.json`. Unknown keys are rejected.

| Key | Meaning |
| --- | --- |
| `version` | Always `1` |
| `repos[].id` | Unique name in lower case, used by `--repo` and in logs |
| `repos[].path` | Absolute path of the working folder |
| `repos[].branch` | The branch to sync. It must be checked out |
| `repos[].commitMessage` | A Conventional Commit subject of up to 50 characters |
| `repos[].remotes` | Exactly two, named `origin` and `mirror`, with the URLs Git has for them |
| `repos[].groups` | Optional. A separate commit, with its own message, for each listed directory |
| `commandTimeoutSeconds` | Optional limit for each Git command, 1 to 300, 120 by default |
| `sshAuthSock` | Optional absolute path of the SSH agent socket to use |

[repos.brain.json](repos.brain.json) is a complete file and
[repos.agents.example.json](repos.agents.example.json) is one entry with groups.

| Option | Effect |
| --- | --- |
| `--config PATH` | Use another configuration file |
| `--repo ID` | Sync only this repository |
| `--check` | Validate the configuration and exit |
| `--dry-run` | Check local state and report what a run would do |
| `--render-launch-agent` | Print a macOS LaunchAgent for this configuration |
| `--state-dir PATH`, `--log-dir PATH` | Move the locks and the logs |

## Run it on a schedule

On macOS, a LaunchAgent can run Mesh every 15 minutes while you are logged in and the Mac is
awake. `meshed --render-launch-agent` prints the file. Start it only after a manual run has
succeeded; the steps are in
[the operations guide](docs/operators/operations.md#enable-the-shared-fifteen-minute-schedule).

A read-only [menu bar app](packaging/macos/README.md) shows the last result of that schedule. It
is built from source on a Mac.

## Good to know

- **Exit status 0 is not proof of a sync.** A run that finds the lock taken is skipped and still
  succeeds. Look for an `OK` line for each remote.
- **Untracked files are committed too**, unless your ignore rules exclude them. Check
  `git status` before the first run on a real folder.
- **Unattended runs need unattended credentials.** If your signing or SSH agent is locked, the
  run fails. Mesh never falls back to an unsigned commit.
- **Do not delete a lock by hand.** See
  [logs and recovery](docs/operators/operations.md#logs-and-recovery) first.
- **Submodules are refused.**

## Documentation

- [Operations and recovery](docs/operators/operations.md): installation, schedule, logs, conflicts
- [Menu bar app](packaging/macos/README.md): build and install
- [Specification](SPEC.md): product, technical contract and decisions

## Contributing

You need Node.js 24 or later and the Rust toolchain in `rust-toolchain.toml`. Run `task check`
before you open a pull request; it runs what CI runs for the files you changed. The sync engine
exists in Rust and in Node.js, and one test suite runs against both; see
[parity checks](docs/operators/rust-parity.md). Conventions are in [AGENTS.md](AGENTS.md).

## License

[Apache-2.0](LICENSE)
