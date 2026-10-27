# Repo Sync Development Project Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Create a standalone project for developing the existing Repo Sync tool further.

**Architecture:** Copy the installed source into `/Users/lennarddib/Development/repo-sync`. Initialize a local Git repository and add the folder as the `Repo Sync` Codex project. The installed script and scheduler continue to use their current files.

**Tech Stack:** Node.js 24 or newer, Node's built-in test runner, and `/usr/bin/git`. No package installation is needed.

**Spec:** Existing tool specification at `/Users/lennarddib/.local/share/repo-sync/SPEC.md`; this conversation defines the setup scope. The user clarified that the new project is for further development of the tool itself.

## Global Constraints

- Class: Medium, one setup track with no executable behavior or interface changes.
- Proposed target: `/Users/lennarddib/Development/repo-sync`; confirm this path at the plan gate.
- Start implementation only after explicit approval of this plan.
- Do not commit, push, configure remotes, or publish without an explicit request.
- Do not change the installed executable, active configuration, credentials, scheduler, logs, or runtime state.
- Use the existing tests against disposable repositories and local bare remotes.
- Preserve the executable and test file byte-for-byte.
- Record failed commands or discovered defects in `.spec/lessons.md` and update the active rules digest.

## Review Focus

- An existing destination must cause setup to stop before any overwrite; verify destination absence first.
- A copy must preserve executable and test content; compare their SHA-256 hashes.
- Documentation must distinguish development files from the installed runtime; inspect README instructions and relative links.
- Runtime state must stay outside the project; inspect the copied inventory and Git status.
- Codex must show the actual destination; verify its registered project path with `list_projects`.

---

### Task 1: Create and verify the development repository

**Files:**
- Source: `/Users/lennarddib/.local/share/repo-sync/`.
- Destination: `/Users/lennarddib/Development/repo-sync/`.
- Copy: `repo-sync.mjs`, `repo-sync.test.mjs`, `AGENTS.md`, `.spec/lessons.md`, `SPEC.md`, `PLAN.md`, `README.md`, `REVIEW.md`, `ACTIVATION.md`, `INTEGRATE-AGENTS.md`, `repos.brain.json`, and `repos.agents.example.json`.
- Create: `.gitignore` and `docs/superpowers/plans/2026-10-22-repo-sync-development-project.md` in the destination.
- Modify: destination `README.md` and `AGENTS.md` to describe the development workflow.

**Interfaces:**
- Consumes: the installed source and its existing Node test suite.
- Produces: a local Git repository on `main`, ready for development, without a commit or configured remote.

- [ ] Recheck destination absence, source instructions, Node version, and `/usr/bin/git` availability. Use an exclusive destination directory creation and stop if it already exists.
- [ ] Copy only the listed source files, preserving permissions and executable bytes. Do not copy `.backups`, the active `repos.json`, LaunchAgents, logs, state, or credentials. Preserve historical activation and integration docs as references.
- [ ] Add `.gitignore` entries for `.DS_Store`, `node_modules/`, `coverage/`, `.backups/`, `.env`, `.env.*`, `repos.local.json`, `.local/`, `*.log`, and `*.lock`.
- [ ] Add a README development section with `node --check repo-sync.mjs`, `node --check repo-sync.test.mjs`, and `node --test repo-sync.test.mjs`. Identify the copied activation and integration documents as historical installation references. Explain that running the executable without explicit options uses the installed configuration and can perform real commits and pushes.
- [ ] Add destination AGENTS rules requiring disposable test repositories, explicit approval before installing a development version, and an explicit request before committing. Retain the source's safety rules and lessons.
- [ ] Copy this plan into the destination and initialize Git with `git init -b main`. Do not stage or commit files.
- [ ] Compare executable and test SHA-256 hashes with the installed files. Expected: identical pairs.
- [ ] Run `node --check repo-sync.mjs` and `node --check repo-sync.test.mjs`. Expected: exit code 0.
- [ ] Run `node --test repo-sync.test.mjs` in the destination. Expected: all tests pass, no failed tests. Do not run the executable against real repositories.
- [ ] Inspect `git status --short`, `git branch --show-current`, the file inventory, and README relative links. Expected: branch `main`, source files untracked, no runtime artifacts, and all links resolve.
- [ ] Have a fresh reviewer check the setup and documentation against this plan. Resolve any material findings before reporting verification.

### Task 2: Register the development folder in Codex

**Files:** No application source changes.

**Interfaces:**
- Consumes: the verified destination directory from Task 1.
- Produces: the `Repo Sync` Codex project pointing to `/Users/lennarddib/Development/repo-sync`.

- [ ] Use the Codex UI to add the destination as a project if no dedicated project-creation tool is available. The project tools currently expose listing and membership changes, but no project-creation operation.
- [ ] Verify the new name and path using `list_projects`, then move the current task into the verified project with `move_thread_to_project`.
- [ ] Show the actual verification output and the project location. This setup does not install a development release into the running scheduler.
- [ ] Keep any future installation or release behind the verification-to-ship gate. Ask for approval of a concrete verified release before changing the installed runtime.

## Self-review

The plan covers the requested project setup and future development workflow. It adds no executable behavior, dependencies, remote repository, or automated release process. Existing integration tests provide the baseline; no new implementation tests are needed for copying files and adding documentation.


## Execution record: 2026-10-26

The user requested this project setup again after reviewing the plan. The development copy was prepared and tested before writing the destination. Both syntax checks passed and all 26 integration tests passed against disposable repositories. Executable and test SHA-256 hashes match the installed baseline. No active configuration, runtime state, logs, credentials, or scheduler files were copied.

Codex registration remains a manual step: the available project tools have no creation operation, and Computer Use denies access to the Codex app for safety reasons. Add `/Users/lennarddib/Development/repo-sync` through Codex's project controls after the folder has been created. Do not modify internal app state to bypass this restriction.
