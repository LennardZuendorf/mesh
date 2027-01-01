# Install Mesh and verify the first copy

This guide covers the development candidate. Use the [release instructions](../../README.md#install) for published versions. A CLI-only installation can inspect state and initialize a trial. It does not provide the signed sandbox, agent binding or private GitHub CLI. Check `mesh help` before using a new command.

## Start without disturbing a writer

On a clean Apple silicon Mac, obtain the signed isolation package from a trusted release. Verify its signature and Gatekeeper assessment. Do not remove quarantine or disable Gatekeeper. For a first installation at the default path, open a terminal and run

```sh
APP=/Applications/Mesh.app
/usr/bin/codesign --verify --deep --strict "$APP"
/usr/sbin/spctl --assess --type execute "$APP"
MESH="$APP/Contents/MacOS/mesh"
"$MESH" install --preview --json
"$MESH" doctor --json
```

Stop if either signature check fails. Check the release digest and publisher independently. The signed app should include mesh, meshed, meshed-daemon and mesh-identity from the same build. Use the absolute command when the shell has another version. Do not run `meshed` without arguments. It can commit and push.

For an upgrade, keep the old bundle, job and runtime intact. Put the candidate in a separate versioned directory with the name Mesh.app. Use its absolute path for preview. An unloaded job can still start next login. If Mesh reports an owner, inspect it before any action. Only an unloaded, receipt-owned empty trial with compatible signed packages can switch through the wizard. Active or populated writers stay in place. Follow [writer handoff](operations.md#upgrade-an-existing-writer) only after separate authorization.

## First run

Run `"$MESH" install` on a terminal. Start with an empty test folder and a private test repository. You can decline optional steps. On a pipe or with `--json`, the bare command only inspects state.

1. Review the private directory under `~/.local/share/mesh`. Initialization creates private runtime state. It leaves login startup disabled.
2. Check the proposed daemon and competing writers. Approve a temporary session or attach to a compatible authenticated daemon. The temporary session does not run the scheduler. Existing sessions keep their own schedules.
3. Choose **local** for a [trial with bare Git repositories](../../README.md#quick-start) or **destination** for an existing identity. For a new SSH key choose **ssh**, give the absolute path to the [public setup file](ssh-handover.md), register the public key and verify the exact branch. Resume with the same file if interrupted. Review the host, owner, identity, audience and permissions. Select a [GitHub App](../github-app.md), [private gh or dedicated SSH](ssh-handover.md). Keep a legacy container login on its original route. Review repository creation separately. API visibility by itself cannot establish Git delivery.
4. Choose **folder**. To renew an older permission, accept the prompt before starting the daemon. In the signed package, select the folder in the native picker and confirm persistent permission. With a standalone CLI, supply an absolute folder path. Review the primary, optional copies and exclusions. Check every incoming page, including deletions, before approving. Leave an existing Git checkout with its current owner.
5. Choose **done**. If folders are enrolled, review the separate foreground writer prompt. Select one source ID when prompted. Approval can immediately change files and publish the selected folder. Refresh status and choose **restore** to extract a reviewed version into a new directory before stopping this writer. You can decline and return later. You can [install the agent skill](agents.md) independently. Review automatic login startup separately. Publishing the login job enables execution at the next login. A file on disk does not prove a running or healthy writer.

The current macOS trial still checks the folder path for Git metadata. If macOS denies those checks, a saved bookmark alone may not be enough. Leave that folder with its current owner and use a disposable, readable folder for the trial.

If setup reports `draining`, the temporary writer may still be completing an approved operation. Check the reported PID and runtime, wait for exit and review status before retrying. Login activation also checks the writer lock.

A cancelled session retains completed actions. Rerun the preview and review current state. Never remove lock files or initialize over an existing directory. To withdraw a saved folder grant, use **revoke** during setup with the original canonical path, even if the folder moved. With a stopped login job, use the separate revocation prompt. This forgets Mesh's local permission. Revoke remote credentials with the provider separately.

## Optional shell launcher

Accept the optional launcher prompt after terminal setup to review an install, removal or restore. Mesh previews an absolute launcher file in an existing writable directory owned by your account and present in `PATH`. Approve the exact file and package shown. The launcher checks its receipt and the signed package before invoking its bound executable. Keep using the app’s absolute executable if the installer reports a conflict or no eligible directory.

After publishing, Mesh checks that a fresh shell with the reviewed `PATH` resolves the approved launcher. Mesh prints the verified absolute app executable when the launcher is skipped or the fresh-shell check fails. Use **remove** to remove an unchanged owned launcher. Use **restore** to return to the previous binding while its signed package remains available at the approved path. If an install was interrupted, choose **launcher** again to review and resume the recorded change.

## Check the result

After starting the approved writer, run

```sh
"$MESH" status --json --require-healthy
"$MESH" doctor --json
```

Exit 6 means health could not be established. Check each repository and destination. Compare the intended commit to the verified readback of its exact branch. A successful checkout save, push or previous receipt alone cannot establish current health. For partial delivery, preserve the successful copy and diagnose the failed destination before retrying. [Restore a test file](../../README.md#restore) to a fresh location and compare it with the original.

## Transfer limits in this candidate

The macOS transfer worker accepts one pack of up to 128 MiB and one million objects. The limit covers the entire history reachable from a branch, even for small edits. A preflight check blocks a push that would exceed this limit. A remote already above it needs separate recovery. Keep the existing writer and local history intact. Do not rewrite or prune the branch to make a sync pass.

## Automation and rollback

Read `data.stage`, `next_step`, `preview_id` and `revision` from the preview. Only `initialize` supports a direct setup approval. After a person approves that exact preview, supply its values and a fresh non-secret key.

```sh
"$MESH" install --approve --preview "$ID" --revision "$REV" --key "$KEY" --json
```

Initialization previews expire after 15 minutes. Retry a completed request with the same key. Hand off permissions and logins to a person. See [specific destination and source operations](cli.md) for separate mutation receipts. Use [service preview, uninstall and rollback](folder-backup.md#optional-macos-login-job) for an owned job. Stop the active writer with approval before switching. Preserve the previous executable and all private history until replacement and recovery have been verified.
