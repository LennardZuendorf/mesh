# Data Mesh — Sync folders and recover files

Use `mesh sync` for two-way synchronization. Ordinary folders keep Git metadata
in private daemon storage. Every selected branch can supply incoming changes.
Mesh checks the primary first, then the copies in the reviewed order. New
locations use `refs/heads/main`. Use `mesh sync upgrade "$SOURCE" --runtime "$RUNTIME"`
to preview bidirectional consent for a previously enrolled folder. Review
and enable the preview with the requested access and history confirmations.
The original branch, including `refs/heads/mesh-device`, stays in use.
Profiles that use device logins need an isolated grant first. Existing Git
repositories and folders with separate Git histories require a later handoff.

Each folder is a separate source with its own history and destinations.
One daemon can manage multiple non-overlapping folders. Mesh keeps existing
Git checkouts on their [current schedule](operations.md) until a reviewed
handoff. The `meshed` command remains available for those jobs and scripts.

## Guided setup in the candidate

See [guided installation](install.md) for the temporary session, persistent folder permission and separate login approval. Keep the existing setup below for releases without the wizard. Never run both on one runtime.

## Start a local daemon

[Install Mesh](../../README.md#install) or [build from source](../../README.md#build-from-source).
Keep `mesh`, `meshed-daemon`, `mesh-identity` and `meshed` from the same release
or build together. For a local trial, choose an account without any existing writer.
Keep the home directory outside synced sources. No provider login is required.

```sh
mesh init
mesh service preview
```

`mesh init` creates private state in `~/.local/share/mesh` and exits.
It publishes the directory only after initialization succeeds. If the target
is absent after an error, correct the cause and retry. Mesh refuses to replace
an existing directory. Preserve any history and never reinitialize
an existing runtime. The preview prints a foreground command. Neither step
starts sync or installs a background service.

Check the paths and confirm there is no version 1 writer, including custom
jobs. Preview, approval and every managed startup check the default
version 1 configuration, LaunchAgent and previous daemon runtime. Mesh
repeats these checks before granting access to sources. Resolve any
previous runtime first. For version 1 jobs follow the coexistence instructions below.
Otherwise, run the printed command in the foreground to start the daemon.
In a second terminal or a fresh shell, run

```sh
export RUNTIME="$HOME/.local/share/mesh/runtime"
mesh status show --runtime "$RUNTIME" --json
```

Agents can use `mesh init --json` once and `mesh service preview --json`
on subsequent visits. Check the exit status and `data.action`. Only install and rollback previews
include a foreground command in `data.argv`. An uninstall preview identifies
the existing job by `data.managed_daemon` and never offers to start a writer. Launch only after reviewing the arguments
and approving the writer. On restart, use the same storage and run
the preview again.

### Optional macOS login job

Use the login job or the foreground command, never both. Before installing,
stop your foreground daemon. Confirm there is no other job for these sources.
Review `mesh service preview` again. Check the executable, the number of
enrolled sources, the private paths, and the proposed LaunchAgent destination.
Set `ID` to the preview ID and run this only if you want sync to start at login.

```sh
mesh service install --preview "$ID" --approve
```

This writes `~/Library/LaunchAgents/mesh.backup.local.plist` once. It does
not load the job in the current session. At the next login, the job starts
the writer and restarts it after an unsuccessful exit. The preview ID binds
the command, executable content and registry. Changed inputs require fresh
review. Check the job path before removing or replacing installed tools.
Linux users can run the foreground command. This installer does not create
a systemd service.

### Remove or restore the login job

Stop and unload any active service before changing the job file. For a job
loaded in your graphical session, use `launchctl bootout "gui/$(id -u)/mesh.backup.local"`
after checking the writer is idle. Leave other jobs alone.

Run `mesh service preview` to see the next action. When the exact managed
job exists, `mesh service uninstall --preview "$ID" --approve` archives
its definition under the private Mesh directory. This keeps the binaries,
history, credentials and registry. With the archived job present, preview
again and use the new ID with `mesh service rollback --preview "$ID" --approve`
to restore the login job. Rollback restores only the matching job definition.
These commands never stop a process or replace an unfamiliar job.
Mesh keeps a private receipt of the approved executable path for each job
definition. Keep the receipts and archives with the runtime. Missing receipts
and altered jobs require manual inspection. If a version 1 job or configuration
appears, you can still archive the Mesh job. Starting or restoring it stays
blocked pending review of writer ownership.

For a versioned package upgrade, stop and unload the job first. After updating
the tools, run `mesh service preview`. If it shows the previous executable,
review and uninstall that job, even if the old executable has disappeared.
Preview again with the new package and approve the install for its new path.
To revert, unload and archive the new job, restore the previous package at
its original path and preview rollback with that package. Each path keeps
a separate archive. Mesh does not reinstall binaries or reverse data changes.

The interval controls scheduled repository sync. File backup also watches
for changes and rescans at startup. If the file watcher is unavailable,
Mesh reports the problem and checks for changes periodically while it retries.
Ctrl-C stops the foreground daemon. Reuse the same
paths and foreground command to restart. Keep the runtime private. It contains
the socket, local authentication material, status and operation receipts.
The state directory holds source claims, private history and restore journals.

Keep the matching `mesh-identity` helper alongside the daemon. Use explicit
[grant references](cli.md#choose-a-destination-once) for network storage.
Keep all identity material outside enrolled sources.

**If version 1 sync exists**, use `--v1-config /absolute/path/repos.json`
instead of `--no-v1`. Every writer must understand the shared ownership checks
and use the same state directory. Older binaries cannot enforce these checks.
Never start two writers on the same source. Parent and child folders, aliases
and linked working trees can overlap. Pausing retains ownership. File backup
does not transfer ownership or change the version 1 schedule.

## Choose a destination and folder

Follow the [disposable example](../../README.md#data-mesh),
[GitHub App walkthrough](../github-app.md) or the
[CLI guide](cli.md#choose-a-destination-once). Do not put credentials in a URL.

1. Preview a named destination. Check the host, account, owner and file limit.
   Confirm that preview to save the settings.
2. Preview an ordinary folder with `--primary` and optional
   repeated `--copy` arguments. Inspect the locations, readers, exclusions and
   held files. For populated branches, review the exact tips and page through
   the proposed additions, edits, deletions and overlaps with `mesh sync details`.
   A changed tip requires a new preview. Enabling sync leaves incoming history
   subject to the [separate review](#review-incoming-changes). Stop here to cancel.
3. Confirm the folder preview using its ID and revision. Mesh can now create
   a private GitHub repository for each new location. For other servers or a
   local disk, choose a dedicated location per folder and independently
   review access. A copy never becomes primary automatically.

For generic Git servers, confirm the owner independently. A path can name
a directory on the server or a subgroup. For example, to back up to
`ssh://backup@archive.example:2222/srv/repos/notes.git`, set the host to
`archive.example:2222` and choose the `backup` account and its dedicated SSH grant.
The host and any explicit port must match the URL. Servers with a shared
`git` login can also use that login. In SSH shorthand,
`backup@archive.example:/srv/notes.git` starts at the server root, while
`backup@archive.example:notes.git` uses the account's home directory.
GitHub uses one repository name under the selected owner.

Previews expire after five minutes. A restart, changed file selection, changed
account or changed settings can invalidate one earlier. Review a new preview
if this happens. Each confirmation needs a unique non-secret retry key.
If a reply is lost, use `mesh operation show "$OP" --runtime "$RUNTIME"` when
you have the operation ID. Otherwise repeat the **identical** command and key
on the same trusted runtime with its original receipt store. A new key can
start new work.

## Review incoming changes

Use the source ID from `mesh sync list`. Startup and periodic scans check the
branches even when the folder is unchanged. For an immediate check, run the
first command. The second shows a pending review if one exists.

```sh
mesh sync refresh "$SOURCE" --runtime "$RUNTIME"
mesh sync review "$SOURCE" --runtime "$RUNTIME" --json
```

Set `REVIEW` to `data.preview_id`. Check every branch and the retained history.
Follow each `next_offset` with `--preview "$REVIEW" --offset "$OFFSET"`.
For an initial import, `path_sources` lists the histories containing each
path in the corresponding `paths` array. Historical files may have been
deleted since the first commit. A conflicting initial import requires a local
edit and a fresh review. For an established conflict inspect the three versions.

```sh
mesh sync review "$SOURCE" --preview "$REVIEW" --path note.md --runtime "$RUNTIME" --json
```

The response contains byte arrays. Use `--byte-offset` with `next_byte_offset`
to continue. For multiple incoming histories, select a reviewed tip with
`--tip`. Decline using `--decline` or approve after reviewing the effects.

```sh
mesh sync decide "$SOURCE" --preview "$REVIEW" --key "$KEY" --runtime "$RUNTIME"
```

When an incoming directory overlaps a local file or vice versa, review each
listed child path. The `entries` field identifies directories, regular files,
links and missing entries on each side. Check the executable flag as well as
the bytes. Move the conflicting local item to safety and refresh the review. Check the
new import result and confirm it explicitly. Mesh keeps the original
locations fixed during conflict review. Finish the conflict before adding or
replacing copies. Renewing credentials for those locations requires fresh
access approval and confirmation of the original proposal.

For a conflict, stage proposed edits before deciding. Supply one or more JSON
arrays containing the results for the reviewed paths. Copy the path object from the preview. Use an edited
regular file outside the source and daemon state, with its SHA-256 in lowercase hex.

```json
[{"path":{"utf8":{"path":"note.md"}},"result":{"file":{"file":"/absolute/path/to/edited.md","sha256":"<hex digest>","executable":false}}}]
```

The result string `"delete"` requests deletion. Use a fresh key for each batch.
Use the new preview ID returned after each batch, including for the final decision.
After proposing a result for each conflict, inspect every page again.
The result includes clean changes from the same merge. Use `--path` to check
each entry’s mode and resulting bytes before confirming the proposal ID.
A separate deletion review can still follow. A declined deletion leaves sync
paused until you approve the current review, even if the inputs change.

```sh
mesh sync propose "$SOURCE" --preview "$REVIEW" --key propose-1 --resolutions "$FILE" --runtime "$RUNTIME"
mesh sync review "$SOURCE" --path note.md --runtime "$RUNTIME" --json
mesh sync decide "$SOURCE" --preview "$UPDATED_REVIEW" --proposal "$PROPOSAL" --key confirm-1 --runtime "$RUNTIME"
```

Use `mesh sync review "$SOURCE" --archived --runtime "$RUNTIME" --json` to
list saved proposals after the source changed. Read one by adding
`--preview "$VERSION" --path note.md` with the listed version. Archived
proposals are read-only and carry no approval.

Approval queues another fetch. A changed input invalidates the decision.
If another clone pushes during conflict review, `queued_tips` shows the newer
commits. Inspect the retained parents and proposed bytes, then confirm the
fresh preview. Mesh finishes that merge before integrating the later commits.
Declining withdraws the decision if the worker has yet to act on it.

After a lost response, retry the exact command with its original key. Use a
fresh key for each change. The same client cannot reuse a key across folders
or between enrollment, sync decisions and restore operations.
Verify convergence with `mesh status show`.

If a branch disappears, is rewritten or has unrelated history, inspect the
destination and its last known commit. Mesh blocks publication even when
the previous tip was still awaiting review. After the
branch is repaired, refresh the source and review the incoming history again.

## Capture limits

Select an ordinary folder. Exclude nested repositories explicitly. If a nested
repository appears later, [change the exclusions](cli.md#change-exclusions)
to resume capture. Keep every destination separate from the source.

Mesh checks ignore rules and holds previously protected paths when a remote
edit would broaden access. Review any proposed inclusion before confirming a
change. Pending saves survive a connection failure without advancing the branch.
List saved versions with `mesh sync pending "$SOURCE" --runtime "$RUNTIME" --json`.
Pass `data.next` as `--cursor` for the next page. To inspect one version, use
`mesh sync pending "$SOURCE" --version "$VERSION" --path note.md --runtime "$RUNTIME" --json`.
For files larger than 65,536 bytes, keep the same version and add `--byte-offset`.
Omit the version to inspect the first part of the current pending file.

Use `mesh sync issues "$SOURCE" --runtime "$RUNTIME"` to check held paths
even before the first successful delivery. For a pending file, check
`content_origin` in the JSON response. A value of `captured` identifies bytes
from this scan. A value of `retained` means a previous version was preserved.
Check `held_reason` before using those bytes. Older saves can report `unknown`.
An empty folder or one containing only excluded files has no version to
publish until an eligible file appears.

The smallest file limit across the primary and copies applies to every save.
GitHub.com allows at most 100 MiB per file in this workflow. Mesh holds back
oversized or unreadable files, hard links and unsafe links. It also holds names
that collide after Unicode normalization or case folding, end in a space or period, or contain a
backslash. Mesh preserves safe relative links such as `./notes` during sync.
An in-place restore that would change a link is blocked. Extract a separate
copy to inspect it.

Git also checks a few special filenames. Mesh can hold an incompatible
`.gitmodules` or `.gitattributes` entry while saving changes to other files.
A connected preview checks branch tips and compares incoming files with
the working folder in private storage. Check held paths again after the
first save.

## Check the result

Run `mesh sync list --runtime "$RUNTIME"` to find the source ID. Use it as
`SOURCE`. Check the latest local version and each destination separately.

```sh
mesh sync status "$SOURCE" --runtime "$RUNTIME"
mesh sync issues "$SOURCE" --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME"
```

Status distinguishes a **Pending version** saved on this computer from a
committed **Local version**. A pending save can exist before the first
commit, even with every destination offline. Use its ID to inspect a file
with `mesh sync pending "$SOURCE" --version "$VERSION" --path note.md --runtime "$RUNTIME"`.
In JSON, `backup.pending_save` contains the ID, save time and held count when
known. The `pending` flag alone can also mean a review is waiting.
Compare **Local version** with **Last verified version** for each destination.
Matching ages alone can hide a newer local save. A failed transfer can leave
an earlier version verified.

The issues list shows paths held back or excluded at the last local scan.
Use `--cursor` with the returned continuation for another page. If the
snapshot changes, start again with no cursor.

- A local save survives a network outage on this computer. Until a destination
  verifies that same version, losing the computer can still lose those changes.
- A held file can have an older saved version. Check size limits and access.
  Excluding a path later cannot revoke a previous upload. Each new copy gets
  all retained history, including deleted files. Inspect historical paths before
  confirming a change with `--history`.
- For missing or revoked access, restore the selected grant. A replacement
  identity needs review. Pending work stays local until all inputs are available.
- If creation is uncertain, check the exact owner, location and privacy with
  the provider. Preserve the operation receipt. Mesh does not blindly repeat
  a creation request or remove a repository. Never reuse unexpected storage.
  If you have verified that the repository is the intended one and still
  empty, set `URL` to its exact clone URL. For a single primary named
  `home`, preview the replacement with the following command.

```sh
mesh sync rebind "$SOURCE" --primary "home=$URL" --runtime "$RUNTIME"
```

Include every copy you want to keep with `--copy`. Choosing just the profile
name leaves the uncertain destination blocked. Check the new destination ID,
account, readers and retained history. Follow the [confirmation steps](cli.md#add-a-copy-or-change-the-primary)
with the new preview and retry key. Mesh preserves the old creation record.

## Recovery and restore

Prefer extraction to a **new directory** outside any source or Mesh state.
Use canonical absolute paths with an existing parent. Select a destination ID
from the preview or status as `TARGET`. Omit `--target` to read local history.
Choose a full version ID as `VERSION`. Omit `--path` to recover the whole tree.

```sh
mesh sync history "$SOURCE" --target "$TARGET" --runtime "$RUNTIME"
mesh sync compare "$SOURCE" --target "$TARGET" --other "$VERSION" --runtime "$RUNTIME"
mesh sync restore "$SOURCE" --target "$TARGET" --version "$VERSION" \
  --path drafts --to "$HOME/recovered-drafts" --key restore-drafts --runtime "$RUNTIME"
```

For another page of history or comparison results, repeat the same command
with `--cursor "$CURSOR"`. Pages stay on the version selected for the first
page, even when Mesh saves new changes. Start again without the cursor to
see the latest version or if the selection becomes stale. Path history
applies current exclusions to older versions, including deleted files. When
offline, Mesh uses the ignore rules from the last successful local save.
A page can be empty if all its changes are excluded. Follow the cursor
until Mesh stops returning one.

Give each new restore or record export a fresh retry key. If the reply is
lost, repeat the exact command and key with the same client. Mesh returns
the recorded result even if the output has since moved. A different request
with that key is rejected. If an interruption left the outcome uncertain,
inspect the output. Preserve it and choose a new path and key for a new attempt.

If the source folder has been deleted or its drive is disconnected, omit
`--target` from the commands above. You can list and compare local versions
and extract files to a new directory. This requires the latest successful
local save to include recovery evidence. Mesh keeps excluded names and a
copy of active `.gitignore` and `info/exclude` rules in private state. It
does not copy ignored file contents into this evidence. Mesh applies those
rules even when you choose an older version. Changes after that scan are unknown.

Mesh stops if the saved rules or version cannot be verified, or if a different
folder or symlink occupies the original path. Reconnect the original source
or use the separate recovery procedure below with a verified destination.
Restoring in place always requires the original source.

### Prepare for device loss

Export a separate record for each location. Refresh it after verification
and whenever storage changes. Use a new private file each time. Keep a trusted
copy on another device. The record contains names, account references,
repository identity, device branch and any last verified version. It contains
neither credentials nor file contents.

```sh
mesh sync recovery export "$SOURCE" --target "$TARGET" \
  --file "$HOME/notes-recovery.json" --key export-notes --runtime "$RUNTIME"
```

On another computer, use the matching client and daemon binaries. Restore the
account through its usual credential store. Check the record against the
location you expect. Use the exact URL or local path as `LOCATION`.

```sh
mesh sync recovery inspect "$HOME/notes-recovery.json"
mesh sync recovery extract "$HOME/notes-recovery.json" \
  --location "$LOCATION" --to "$HOME/notes-recovered" --no-local-writer
```

Use `--no-local-writer` only on a fresh machine with no enrolled sources or
local writers. On a computer with existing sources, including paused sources
and stopped writers, replace it with `--writer-state "$BASE/state"`. Repeat
that option for **every** writer using the same canonical paths passed to
the daemon. Mesh cannot discover arbitrary custom writer paths. If you cannot
account for every writer, recover on a separate machine.

Mesh reads local ownership claims and the associated registries under
temporary runner locks. It refuses overlapping sources, private storage,
local destinations and unsafe paths. If the claims are missing, inconsistent
or busy, resolve the problem before retrying. Never switch to
`--no-local-writer` to bypass a failed check.

This works without starting a writer or recreating a registry. It checks the
recorded version against fetched history. If GitHub created the repository
but the first upload never verified, the record can still pin its ID. Check
the location and branch before adding `--allow-unknown` to extract an
unverified version. Mesh still refuses a different repository at that URL.

Without a trusted record, provenance is unknown. Only after independently
reviewing the location and exact device branch, use
`recovery extract --branch refs/heads/mesh-device --allow-unknown` with
`--location`, `--to` and the same writer options. See
`mesh sync recovery extract --help` for account options.
Choose a separate output directory and inspect recovered files before use.

### Restore in place

An in-place restore can replace or remove files. Stop editing and preview
the selected change first. Check each path. If Mesh shows a cursor, repeat
the same preview command with `--cursor "$CURSOR"` for each next page.
Only the final page gives an ID for applying all pages together. Use it with
the displayed revision only if you accept every change. If the preview expires
after five minutes, start again without a cursor.

Mesh refuses an in-place restore if changing a `.gitignore` would include
currently ignored files in backup. Restore into a separate directory to
inspect the old rules without changing which local files are backed up.
If another program changes the rules, index or checked-out commit while
Mesh prepares a restore, check the operation result before trying again.

The confirmation covers the whole subtree as one operation. Mesh stores
the plan in numbered private files and records progress in a separate
journal. Keep these files together until recovery is complete.

```sh
mesh sync restore "$SOURCE" --version "$VERSION" --path drafts --in-place --runtime "$RUNTIME"
mesh sync restore-apply --in-place --preview "$ID" --revision "$REV" \
  --key restore-drafts-1 --runtime "$RUNTIME"
```

Mesh saves pending work, keeps displaced bytes in private recovery storage and
records the result as a new version. In-place restore requires a supported
filesystem and recovery storage on the same volume. Staged targets, unsafe
paths and concurrent edits can block the operation. For an interrupted or
ambiguous result, preserve the original runtime, history, source and
`restore-<operation>.json`, every `restore-<operation>.plan-<number>` and
`restore-<operation>.files` in the state directory. On restart Mesh can
verify a completed save and finish the receipt. During replacement, Mesh
first moves the old file into recovery and checks its contents and identity.
An interruption can leave the destination temporarily absent. If the operation
stops there, or a segment is missing or damaged, inspect the recovery files. Check the operation
and both versions before making further changes.
Never replay a file replacement manually to guess whether it ran.

## Pause or roll back

1. Preview `mesh sync pause "$SOURCE" --runtime "$RUNTIME"` and confirm
   with the displayed command. Check for pending changes and outstanding
   delivery. Preserve the last verified recovery record.
2. To release ownership, preview `mesh sync detach "$SOURCE" --runtime "$RUNTIME"`
   and confirm the displayed change. Detaching preserves local and remote
   history. Export records **before** detaching.
3. Stop the foreground daemon and allow it to drain. Keep the registry, runtime,
   claims, source and state together. Check the original writer's configuration
   and remote heads before any separately approved handoff. Never delete locks
   or downgrade a registry to make a previous build accept it.
