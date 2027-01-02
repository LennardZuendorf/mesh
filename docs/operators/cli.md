# Working with the local daemon

[Install Mesh](../../README.md#install) or [build from source](../../README.md#build-from-source).
Use `mesh`, `meshed-daemon`, `mesh-identity` and `meshed` from the same release or build.
For commands that take `--runtime`, [start the local daemon](folder-backup.md#start-a-local-daemon)
and set `RUNTIME` in the client shell.

```sh
mesh help
mesh help repo
mesh repo destination preview --help
mesh completion generate zsh
```

Run `mesh`, `mesh help`, `mesh -h` or `mesh --help` for the command tree. The compatibility executable `meshed` retains its original `--help` and version string. Shell completion for Bash, Zsh and Fish goes to standard output. The CLI leaves your shell files alone.

**Running `meshed` with no arguments can commit and push.** Use `mesh run` for an explicit version 1 sync. For compatibility the exact job invocation `mesh --config /absolute/config --state-dir /absolute/state --log-dir /absolute/logs` is also live. Partial paths or a repository selector alone do not start a sync. Use `--check` or `--dry-run` explicitly when testing a configuration. Use [the version 1 guide](operations.md) for configuration checks, dry runs, LaunchAgent rendering and scheduled sync.

## Guided installation

Start with [the setup guide](install.md). `mesh install --preview --json` inspects local setup. `mesh install` guides a person on a terminal. `mesh install --skills-only` previews [agent instructions](agents.md) independently of a writer. Use [SSH handover and private gh](ssh-handover.md) for a dedicated identity. The signed isolation package is a development target.

## Inspect delivery

In this development build, start with passive inventory. No runtime argument is required.

```sh
mesh doctor --json
mesh status --json --require-healthy
mesh --check --json
```

The `meshed.cli.v1` envelope contains `data.mode`, `healthy`, `scheduled`, `daemon` and `next_steps` for inventory queries. Mode describes local configuration. A job file alone does not establish that a process is running. A completed inspection exits 0 unless `--require-healthy` is set and health is unconfirmed, in which case it exits 6. The configuration check reads only the version 1 file. It reports a repository count and does not probe access.

Use `scheduled.repositories[].destinations[]` to distinguish a verified readback from historical delivery. `credential_source` describes the configured route. It cannot prove the identity that performed a push. `latest_receipt` identifies the latest available scheduled journal entry for this configuration. Never use a receipt to recover or resume a Git operation. Logs from an older writer can lack a receipt.

The scheduled Rust writer keeps one private `mesh-verified-*.json` timestamp per source and destination beside the logs. It survives repeated failures and skips. The viewer checks the configuration revision and job date before displaying it as history. Removing these files loses that evidence. It does not change Git state or establish current health.

New private runtimes issue a separate observer credential. Only `mesh doctor`,
`mesh status` and `mesh status show` discover a default daemon automatically.
They can request status only as an observer. The server allows observers
to read status snapshots and subscriptions. Keep the entire runtime private.

Pass `--runtime "$RUNTIME"` to watch, the TUI, repository and destination
queries, operation queries and folder commands. Explicit status snapshots,
watch and the TUI prefer the observer. For an explicitly selected older runtime,
they can use an existing administrator credential only when the observer file
is absent. An invalid or inaccessible observer never triggers fallback. Watch
and the TUI keep their chosen role across reconnects. Other requests, including
`repo list` and `destination list`, require administrator access.

In daemon mode, the menu bar checks `~/.local/share/mesh/runtime` first and
uses `~/.local/state/meshed` only if the new path is absent. Automatic selection
requires an observer. To view an old admin-only runtime, explicitly select
its directory with `--runtime`. The scheduled reports build reads local logs
separately.

Set `RUNTIME` to the canonical absolute path of an existing private daemon runtime. The directory must belong to you with mode 0700. It contains the local socket and the owner-only 0600 credential. Keep the credential private. Use `mesh init` or approve initialization in `mesh install` for new local state. Discovery never starts a daemon. The following commands work in all three daemon modes. Both `repo list` and `repo show` require administrator credentials even in observer mode.

```sh
mesh status show --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME" --json
mesh repo list --runtime "$RUNTIME"
mesh repo show notes --runtime "$RUNTIME" --json
```

Use the registered repository ID after the action, even when your current directory is inside the repository. `repo show` selects one row while the aggregate still covers the entire daemon. `repo list` returns the registered status rows. Neither command reads the working tree. A pending delivery tells you nothing about uncommitted changes. This daemon version reports no local change count, so `local_changes` is null.

A failed destination can retain an earlier verification. Compare the latest result, verification timestamp, stale flag and whether the destination is enabled. A successful status query can report partial or blocked delivery. Watch requires a daemon that confirms replay. It waits for confirmation before reporting a fresh snapshot. With an older daemon, use `mesh status show`. Watch writes one complete snapshot per update. It marks cached rows stale on disconnect or a sequence gap and starts again from a fresh snapshot. A restart can reuse a previous sequence. Ctrl-C stops only the client.

## Sync files

Confirm destination previews with `mesh destination apply` and folder changes
with `mesh sync enable`. The writer rejects a mismatched or missing category.
Older receipts remain readable. Check the original receipt before retrying a
change after an upgrade.
See the [disposable local example](../../README.md#data-mesh) before
testing any network profiles. Live setup and enrollment need separate approval.

### Provider prerequisites

Local Git storage only needs Git. For each network destination, prepare the
tools its identity uses before starting setup.

| Identity | Requirements |
| --- | --- |
| GitHub App | Signed macOS isolation package with bundled curl, or system curl on Linux. Both need `/usr/bin/openssl` and a dedicated App signer. See [GitHub App setup](../github-app.md). |
| Private GitHub CLI (development) | Signed macOS isolation package, bundled gh and a dedicated Mesh Keychain entry. |
| Containerized GitHub CLI | Docker Desktop or Kiri on macOS, or `/usr/bin/docker` on Linux. Provide the local Docker socket and reviewed image described below. |
| SSH | For guided handover use the signed macOS isolation package with bundled OpenSSH, a dedicated key, independently verified host keys and separate GitHub App access. |
| Standard HTTPS | macOS Keychain via `/usr/bin/security`, or Linux Secret Service via `/usr/bin/secret-tool` and the private user bus at `/run/user/<uid>/bus`. |

For HTTPS, `mesh-identity` must be a regular executable beside the actual
daemon binary, owned by the daemon user or root. Group and other users
must have no write permission on it. Keep credentials outside synced folders.

### Choose a destination once

For a first GitHub destination, follow [Set up a GitHub App](../github-app.md)
to register the App, install it on one private repository and verify a sync.

Run `mesh destination setup home --runtime "$RUNTIME"` for GitHub.com.
For App and SSH on Enterprise Cloud, add `--host example.ghe.com` with your reviewed tenant.
Review the displayed host and owner before continuing. Setup returns a preview.
Use `mesh destination apply` to approve it. Creation requires `--create`.
Save the public grant references with `--save-grant` at a new absolute path.

| Selection | API identity | Git transport |
| --- | --- | --- |
| `--method app` | GitHub App installation | HTTPS with a repository-scoped token |
| `--method private-gh` | Dedicated Mesh account credential | HTTPS through the bundled worker |
| `--method container` | Dedicated container account on GitHub.com | HTTPS through the Mesh credential helper |
| `--method ssh` | `--api-method app` | Dedicated SSH key and pinned host keys |

The API checks ownership and access. Git uses the chosen transport for reads
and writes. Confirm actual delivery and read-back separately. Neither identity
sets the local commit author or signing key. These profiles apply to the daemon.
They leave an existing scheduled repository writer unchanged.

For an App, store the dedicated signer in
`WRITER_STATE/identities/PROFILE/GENERATION/app.pem`. Use the directory from
`--writer-state`, private directories (0700) and an owner-only file (0600).
For SSH, place the dedicated `ssh.key` and independently verified
`known_hosts` file in the same profile directory. The grant pins their
SHA-256 digests. Keep the originals for recovery outside the synced folder.

For container login, make a reviewed image available locally by digest.
It must run as 10001:10001 with `/usr/bin/gh` and start a private Secret
Service on `/run/mesh/bus`. Mesh connects to `/var/run/docker.sock` with
the Docker Desktop or Kiri client on macOS, or `/usr/bin/docker` on Linux.
It never pulls the image during login. A stopped container requires a
fresh login and review. Plaintext credential storage blocks setup.

#### Set up dedicated SSH

Register only the public key for the intended repositories. Prefer a
repository deploy key with write access where allowed. An account key
inherits the account’s permissions. Check that scope before registering one.
Verify host keys against a trusted independent source. The daemon disables
the host SSH agent and runs in batch mode, so a key requiring interactive
unlock cannot work with this transport.

In a private directory on the writer, hash the exact protected files.
Supply their lowercase hex digests, never their contents. This example uses
an existing App for API access. Set `HOST` to the reviewed provider host.

```sh
identity="${WRITER_STATE:?}/identities/home/1"
mesh destination setup home --host "${HOST:?}" --owner "${OWNER:?}" \
  --method ssh --api-method app --generation 1 \
  --key-id "$(shasum -a 256 "$identity/ssh.key" | cut -d' ' -f1)" \
  --host-key "$(shasum -a 256 "$identity/known_hosts" | cut -d' ' -f1)" \
  --app-id "${APP_ID:?}" --installation-id "${INSTALLATION_ID:?}" \
  --signer-id "${SIGNER_ID:?}" --save-grant "$identity/grant.json" \
  --runtime "${RUNTIME:?}" --json
```

Use one profile per distinct SSH key.

Inspect saved profiles with `mesh destination list --runtime "$RUNTIME"`.
This shows the saved grant. Repeat setup to check the API identity and verify actual Git access through delivery.
To replace a key, host pin, App signer or login, prepare a new generation
directory and repeat setup with the same profile, exact host and a higher
`--generation`. Review the preview before applying it. Keep prior recovery
records until you have verified delivery and restore. Revoke retired access
at the provider once every affected binding has moved.

#### Import a grant

For advanced import supply a reference to a Mesh-managed identity using `--grant-file`. This file
contains public identifiers, a positive generation and creation permission.
Keep keys and tokens out of it. An App grant uses `github_https` with an
`app` authority. A dedicated container uses a `container` authority. SSH
selects a dedicated key and pinned known-hosts file. Standard HTTPS selects
a repository-specific credential. A replacement needs a new generation
and a fresh account and access review.

```sh
mesh destination list --runtime "$RUNTIME"
mesh destination preview home --label "Personal GitHub" --owner alex --grant-file "$GRANT" --runtime "$RUNTIME"
```

Check the account, owner, host and file limit. The default limit is 104857600 bytes per file. Use `--byte-limit` to change it. For each preview, set `ID` and `REV` to its preview ID and registry revision. In JSON, these are `data.preview_id` and `data.revision`. Choose a new non-secret retry key for each distinct change.

```sh
mesh destination apply --preview "$ID" --revision "$REV" --key "$PROFILE_KEY" --runtime "$RUNTIME"
```

Reuse the destination ID to preview an edit. Check the affected sources before applying. An account mismatch or revoked sign-in stops delivery to the affected location. Restore the original sign-in and context. A different account requires a fresh review.

### Check the source and enable sync

Preview one folder at a time. Choose one `--primary` and repeat `--copy` for
each additional destination in the order you want Mesh to check them.
Incoming changes can come from any of these branches.

For an existing private GitHub repository, set `OWNER` and `REPO` to its
owner and short repository name. Check who can read it before passing
`--reviewed-access`. For a profile approved to create storage, use
`--primary home` to request a new private repository instead.

```sh
mesh sync preview "$HOME/Documents/Notes" --primary "home=https://github.com/$OWNER/$REPO.git" --exclude cache --reviewed-access --runtime "$RUNTIME"
mesh sync details --preview "$ID" --runtime "$RUNTIME"
```

Use the **new** preview ID in the details command. Each path starts with its source ID (`source_id` in JSON). Match it to the full folder path in the preview, especially when two folders have the same name. For every populated branch, check the tip and each incoming change, including deletions and overlaps. If a tip changes before activation, start a new preview. If the response includes `next`, pass its `--revision` and `--offset` together for the next page.

Check the full proposed private location, readers and any limits. Authorized readers and the provider can read files. An incomplete list means other readers may also have access. Remote access through Mesh starts off.

Review [incoming histories, conflicts and deletions](folder-backup.md#review-incoming-changes)
when prompted. Keep existing Git repositories with their current owner until handoff.

Repeat `--exclude` with paths relative to the source. Exclude nested repositories explicitly. Mesh also skips Git metadata and ignored paths. It preserves working file bytes, names, executable flags and safe link text. It omits empty directories, ownership, timestamps and extended attributes. Held files retain their last saved bytes, if any.

To edit, preview again. To cancel, stop here. Previews expire after five minutes and can become stale sooner. Once you have reviewed the access policy, confirm with the ID and revision from the source preview.

```sh
mesh sync enable --preview "$ID" --revision "$REV" --key "$SOURCE_KEY" --access --runtime "$RUNTIME"
mesh sync list --runtime "$RUNTIME"
mesh sync status "$SOURCE" --runtime "$RUNTIME"
mesh sync issues "$SOURCE" --runtime "$RUNTIME"
```

Use the source ID from `sync list` as `SOURCE`, or omit it to see all backups. An accepted operation means the configuration was saved. Check the local version and each destination separately. Offline changes can be saved locally while a location is unavailable. Verification requires a matching remote version. A failed delivery can still show an earlier verification.

### Change exclusions

If a nested repository appears in an enrolled folder, exclude its relative path to resume saves. Include every explicit exclusion you want to keep. This example keeps `cache` and adds `tools/repo`.

```sh
mesh sync exclusions "$SOURCE" --exclude cache --exclude tools/repo --runtime "$RUNTIME"
```

Use the new preview ID to inspect all pages, including previously protected files.

```sh
mesh sync details --preview "$ID" --runtime "$RUNTIME"
```

Check who will receive these files before approving access. Stop here to keep the current rules.

```sh
mesh sync enable --preview "$ID" --revision "$REV" --access --key update-exclusions --runtime "$RUNTIME"
```

To preview removing every explicit exclusion, use `--clear` in place of all `--exclude` arguments. Removing an exclusion can include previously private files in the next save. Git metadata and ignored paths stay excluded. Adding an exclusion preserves earlier versions and copies already delivered.

### Add a copy or change the primary

Repeat source setup for a second folder, even one with the same name. The same GitHub profile proposes separate storage for each source. To use another GitHub profile as a copy, first save that profile. Then preview the complete set of locations.

```sh
mesh sync rebind "$SOURCE" --primary home --copy archive --runtime "$RUNTIME"
```

Each source has one primary. Repeat `--copy` for additional locations. Change the roles explicitly to switch the primary. The strictest limit applies to every new local save. A new copy receives **all retained history**, including deleted files and paths excluded today. Review the range, size and historical paths with `sync details`. If you accept this exposure, include `--history` alongside `--access` on the confirmation. Otherwise leave the change unconfirmed.

If the primary and a copy use the same profile, specify the exact location
for each one, for example `--primary disk=/absolute/path/one.git --copy disk=/absolute/path/two.git`.
A profile name alone cannot identify which one to keep.

For another Git server or a local disk, preview a separate profile. These examples show three alternatives.

```sh
mesh destination preview archive --host "$HOST" --owner "$OWNER" --account "$ACCOUNT" --grant-file "$HTTPS_GRANT" --runtime "$RUNTIME"
mesh destination preview ssh-copy --host "$HOST" --owner "$OWNER" --account "$ACCOUNT" --grant-file "$SSH_GRANT" --runtime "$RUNTIME"
mesh destination preview disk --local --runtime "$RUNTIME"
```

Choose a separate storage location per source. Supply it with the role, for example `--copy disk=/absolute/path/to/empty.git`. Use `--reviewed-access` on the preview only after independently checking the owner and access policy. Git cannot verify a complete reader list. Local storage and its parent must be private.

For local storage, use a private bare repository in Git's default SHA-1 object format. Mesh checks the format and the directory identity before use. If GitHub creation was interrupted, follow the [recovery steps](folder-backup.md#check-the-result) before selecting the exact URL.

### Pause, resume or detach

`mesh sync pause "$SOURCE" --runtime "$RUNTIME"`, `resume` and `detach` each produce a preview. Use `backup enable` with that preview, its revision and a fresh key to confirm the displayed change. Detaching preserves stored history. It does not erase previously uploaded files.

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

These commands require an admin or writer daemon. They validate only destinations with absolute local paths. SSH and HTTPS previews require a reviewed destination grant, which these legacy commands cannot supply. A single network URL blocks the whole preview before Git runs. You can still check a version 1 configuration offline with `--check` or `--dry-run`. Previews do not publish changes or verify write permission.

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
