# Working with the local daemon

These commands are in the Rust source build. Use `cargo build --locked -p meshed-cli -p meshed-daemon` and run `target/debug/mesh` from the checkout. The examples below use `mesh` for that binary. See [Data Mesh setup and recovery](folder-backup.md) for instructions with a matching binary pair.

```sh
mesh help
mesh help repo
mesh repo destination preview --help
mesh completion generate zsh
```

Run `mesh`, `mesh help`, `mesh -h` or `mesh --help` for the command tree. The compatibility executable `meshed` retains its original `--help` and version string. Shell completion for Bash, Zsh and Fish goes to standard output. The CLI leaves your shell files alone.

**Running `meshed` with no arguments can commit and push.** Both executables run the version 1 engine for sync flags. Use `--check` or `--dry-run` explicitly when testing a configuration. Use [the version 1 guide](operations.md) for configuration checks, dry runs, LaunchAgent rendering and scheduled sync.

## Inspect delivery

Set `RUNTIME` to the canonical absolute path of an existing private daemon runtime. The directory must belong to you with mode 0700. It contains the local socket and the owner-only 0600 credential. Keep the credential private. The CLI never initializes or starts a daemon. The following commands work in observer, admin and writer modes.

```sh
mesh status show --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME" --json
mesh repo list --runtime "$RUNTIME"
mesh repo show notes --runtime "$RUNTIME" --json
```

Use the registered repository ID after the action, even when your current directory is inside the repository. `repo show` selects one row while the aggregate still covers the entire daemon. `repo list` returns the registered status rows. Neither command reads the working tree. A pending delivery tells you nothing about uncommitted changes. This daemon version reports no local change count, so `local_changes` is null.

A failed destination can retain an earlier verification. Compare the latest result, verification timestamp, stale flag and whether the destination is enabled. A successful status query can report partial or blocked delivery. Watch requires a daemon that confirms replay. It waits for confirmation before reporting a fresh snapshot. With an older daemon, use `mesh status show`. Watch writes one complete snapshot per update. It marks cached rows stale on disconnect or a sequence gap and starts again from a fresh snapshot. A restart can reuse a previous sequence. Ctrl-C stops only the client.

## Back up files

Use an existing backup-enabled daemon and its authenticated client. The setup commands below describe a reviewed deployment. Keep first live enrollment and setup behind the release approval.

### Choose a destination once

Preview a destination called `home` for the chosen GitHub owner. Mesh checks the current GitHub CLI account. For another account, point `--context` at its existing GitHub CLI configuration directory. Never pass a password or token. Mesh stores a reference to the account.

```sh
mesh destination list --runtime "$RUNTIME"
mesh destination preview home --label "Personal GitHub" --owner alex --runtime "$RUNTIME"
```

Check the account, owner, host and file limit. The default limit is 104857600 bytes per file. Use `--byte-limit` to change it. For each preview, set `ID` and `REV` to its preview ID and registry revision. In JSON, these are `data.preview_id` and `data.revision`. Choose a new non-secret retry key for each distinct change.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key "$PROFILE_KEY" --runtime "$RUNTIME"
```

Reuse the destination ID to preview an edit. Check the affected sources before applying. An account mismatch or revoked sign-in stops delivery to the affected location. Restore the original sign-in and context. A different account requires a fresh review.

### Check the source and enable backup

```sh
mesh backup preview "$HOME/Documents/Notes" --primary home --exclude cache --runtime "$RUNTIME"
mesh backup details --preview "$ID" --runtime "$RUNTIME"
```

Use the **new** preview ID in the details command. Each path starts with its source ID (`source_id` in JSON). Match it to the full folder path in the preview, especially when two folders have the same name. If the response includes `next`, pass its `--revision` and `--offset` together for the next page.

Check the full proposed private location, readers and any limits. Authorized readers and the provider can read files. An incomplete list means other readers may also have access. Remote access through Mesh starts off.

Use the same command for an existing repository. File backup reads working files, including uncommitted changes. Mesh keeps its own history outside the source and leaves the source's Git setup and staging area alone. It never pulls remote changes into the source. Two-way sync requires separate enrollment.

Repeat `--exclude` with paths relative to the source. Exclude nested repositories explicitly. Mesh also skips Git metadata and ignored paths. It preserves working file bytes, names, executable flags and safe link text. It omits empty directories, ownership, timestamps and extended attributes. Held files retain their last saved bytes, if any.

To edit, preview again. To cancel, stop here. Previews expire after five minutes and can become stale sooner. Once you have reviewed the access policy, confirm with the ID and revision from the source preview.

```sh
mesh backup enable --preview "$ID" --revision "$REV" --key "$SOURCE_KEY" --access --runtime "$RUNTIME"
mesh backup list --runtime "$RUNTIME"
mesh backup status "$SOURCE" --runtime "$RUNTIME"
mesh backup issues "$SOURCE" --runtime "$RUNTIME"
```

Use the source ID from `backup list` as `SOURCE`, or omit it to see all backups. An accepted operation means the configuration was saved. Check the local version and each destination separately. Offline changes can be saved locally while a location is unavailable. Verification requires a matching remote version. A failed delivery can still show an earlier verification.

### Change exclusions

If a nested repository appears in an enrolled folder, exclude its relative path to resume saves. Include every explicit exclusion you want to keep. This example keeps `cache` and adds `tools/repo`.

```sh
mesh backup exclusions "$SOURCE" --exclude cache --exclude tools/repo --runtime "$RUNTIME"
```

Inspect the proposed paths and counts. Use the new preview ID and revision to confirm, or stop to leave the existing rules in place.

```sh
mesh backup enable --preview "$ID" --revision "$REV" --key update-exclusions --runtime "$RUNTIME"
```

To preview removing every explicit exclusion, use `--clear` in place of all `--exclude` arguments. Removing an exclusion can include previously private files in the next save. Git metadata and ignored paths stay excluded. Adding an exclusion preserves earlier versions and copies already delivered.

### Add a copy or change the primary

Repeat source setup for a second folder, even one with the same name. The same GitHub profile proposes separate storage for each source. To use another GitHub profile as a copy, first save that profile. Then preview the complete set of locations.

```sh
mesh backup rebind "$SOURCE" --primary home --copy archive --runtime "$RUNTIME"
```

Each source has one primary. Repeat `--copy` for additional locations. Change the roles explicitly to switch the primary. The strictest limit applies to every new local save. A new copy receives **all retained history**, including deleted files and paths excluded today. Review the range, size and historical paths with `backup details`. If you accept this exposure, include `--history` alongside `--access` on the confirmation. Otherwise leave the change unconfirmed.

If the primary and a copy use the same profile, specify the exact location
for each one, for example `--primary disk=/absolute/path/one.git --copy disk=/absolute/path/two.git`.
A profile name alone cannot identify which one to keep.

For another Git server or a local disk, preview a separate profile. These examples show three alternatives.

```sh
mesh destination preview archive --host "$HOST" --owner "$OWNER" --account "$ACCOUNT" --runtime "$RUNTIME"
mesh destination preview ssh-copy --host "$HOST" --owner "$OWNER" --account "$ACCOUNT" --ssh-agent "$SOCKET" --runtime "$RUNTIME"
mesh destination preview disk --local --runtime "$RUNTIME"
```

HTTPS uses the existing Git credential helper for the selected account (`osxkeychain` on macOS, `libsecret` on Linux). Mesh refuses anonymous access. SSH uses the specified agent. Choose an existing empty location per source. Supply it with the role, for example `--copy disk=/absolute/path/to/empty.git`. Use `--reviewed-access` on the preview only after independently checking the owner and access policy. Git cannot verify a complete reader list. Local storage and its parent must be private.

For local storage, use an empty bare repository in Git's default SHA-1 object format. Mesh checks the format and the directory identity before use. If GitHub creation was interrupted, follow the [recovery steps](folder-backup.md#check-the-result) before selecting the exact URL.

### Pause, resume or detach

`mesh backup pause "$SOURCE" --runtime "$RUNTIME"`, `resume` and `detach` each produce a preview. Use `backup enable` with that preview, its revision and a fresh key to confirm the displayed change. Detaching preserves stored history. It does not erase previously uploaded files.

## Open the read-only dashboard

```sh
mesh tui --runtime "$RUNTIME"
```

Use a terminal with interactive input and output. The dashboard waits for the daemon to confirm its current snapshot after event replay. Use the daemon built with this checkout or one that supports confirmed subscriptions. If the connection drops, the last observations are stale until a new snapshot arrives. An earlier verification can still appear beside a failed delivery. Backup rows show local save status and held files. Legacy sync rows do not count local edits.

| Key | Action |
|---|---|
| Up / Down or `k` / `j` | Select a repository |
| Enter | Show destinations and verification times in UTC |
| Page Up / Page Down | Scroll details |
| `?` / Esc | Show shortcuts or return |
| Ctrl-Z | Restore the terminal and suspend the dashboard |
| `q` / Ctrl-C | Close the dashboard and leave the daemon running |

Resize the terminal to switch layouts. Set `NO_COLOR=1` for monochrome. For pipes, scripts or a basic terminal, use `mesh status watch --runtime "$RUNTIME"` and add `--json` for streaming records.

## Preview a configuration change

These commands require an admin or writer daemon. They can contact the configured Git endpoints for read-only validation. They do not publish changes or verify write permission.

```sh
mesh repo enroll preview notes --config ./repos.json --runtime "$RUNTIME" --json
mesh repo destination preview notes --revision "$REV" --file ./targets.json --runtime "$RUNTIME" --json
```

Enrollment checks the full [version 1 configuration](../../repos.brain.json) and sends the selected entry and top-level options. The preview describes a paused import. Advertised tips are observations at preview time. Automatic rollback is unavailable.

For a destination preview, take `REV` from the reviewed status record’s `data.registry_revision`. Supply the complete ordered replacement array, including disabled destinations. For example, a single local destination could look like this.

```json
[
  {
    "id": "primary",
    "url": "/absolute/path/to/fixture.git",
    "enabled": true,
    "target_ref": "refs/heads/main",
    "checkpoint_namespace": "refs/meshed/checkpoints"
  }
]
```

Use one to 32 unique IDs and enable at least one destination. Use a regular file or `-` for standard input. Enrollment input is limited to 1 MiB. The entire framed request must fit in 2 MiB. Duplicate JSON keys are rejected. The default preview response budget is 300 seconds. A timeout gives no usable preview. A restart, eviction or registry change can invalidate a preview. Review a new preview if that happens.

**The repository sync commands omit resume, sync now and both apply actions.** Version 1 schedules keep ownership until an explicit handoff. Backup controls never take over a synced repository.

## Pause daemon work and track a receipt

**Pause changes daemon state. This CLI cannot resume a paused repository.** Use it only when you intend to leave daemon work paused. It requires admin or writer mode. It leaves the version 1 schedule alone and does not cancel an in-flight sync.

Choose a unique, non-secret `KEY` before submitting work. Keep it with the original arguments. Keys contain 1–256 ASCII letters, digits, dots, underscores or hyphens.

```sh
mesh repo pause notes --runtime "$RUNTIME" --key="$KEY" --wait --timeout 60 --json
mesh operation show "$OP" --runtime "$RUNTIME" --json
mesh operation wait "$OP" --runtime "$RUNTIME" --timeout 60 --json
```

Use `data.operation_id` as `OP`. All daemon modes allow receipt queries for the authenticated caller. A scheduler-owned ID can appear in status but be unavailable to you. Waiting polls one receipt. Its default budget is 60 seconds. Timeouts accept 1–86400 whole seconds. A timeout or interrupt leaves daemon work running.

If a reply is lost, check the operation ID first. If you have no ID, establish that the runtime, authenticated identity and receipt store are unchanged before repeating the **exact same command and key**. If the first request never arrived, the retry may run it once. A different payload conflicts with a reused key. A new key requests new work. If the store changed, recovery is required or you are unsure, stop for inspection. Keep the receipts intact.

## Script contract

Append `--json` to a daemon action. Standard output contains a UTF-8 JSON object followed by a newline, or a stream of these objects for watch. Human diagnostics use standard error. Use `kind` to select the payload. Status includes connectivity, freshness, sequence, registry revision and repository rows. Other successful kinds include `repositories`, `destinations`, `sources`, `details`, `preview`, `files` and `operation`. IDs, sequences and revisions are strings. Verification timestamps use UTC RFC 3339 or null.

```json
{"schema":"meshed.cli.v1","kind":"operation","data":{"operation_id":"0123456789abcdef0123456789abcdef","state":"failed","outcome":"partial","reason":null,"revision":null,"recovered":null,"published":null},"error":null}
```

A failed or blocked receipt remains an operation record. For request errors, `kind` is `error` and `data` is null. Use `error.code`, `message`, `next_step`, `operation_id` and `key`. The latter two can be null.

| Exit | Meaning for daemon actions |
| --- | --- |
| 0 | Read or preview succeeded, operation succeeded, or watch output pipe closed |
| 1 | Operation failed, including partial or skipped delivery, or local I/O failed |
| 2 | Invalid input or usage |
| 3 | Daemon unavailable, connection failed before submission or preview timed out |
| 4 | Unsafe runtime, permission failure or incompatible protocol |
| 5 | Request rejected, conflict, missing repository or blocked operation |
| 6 | Submission outcome unknown or wait budget expired |
| 7 | Receipt still pending or running |
| 130 / 143 | Client interrupted or terminated |
