# Data Mesh — Save and restore files

Add a folder or a repository’s working files to your Data Mesh with
`mesh backup`. Mesh keeps a version history on this computer and sends each
save to a primary location and any copies. You can reuse the same settings
for several folders. Each folder gets a separate storage location, history and
verification record. File backup never pulls incoming changes into your files.
Adding a source does not enable two-way Git sync, File MCP or File Bridge.

This guide covers the development build. The published v0.2.1 CLI handles
[repository sync](operations.md). Keep the first installation, real enrollment
and any change to a running schedule separate from testing.

## Start a local daemon

[Build Mesh](../../README.md#build-from-source) and keep `mesh`, `meshed-daemon`
and `meshed` from the same build together. For a fresh, isolated trial, use a
short, canonical path outside any source. These commands create private state.
Keep it across restarts. Never repeat initialization on an existing setup.

```sh
umask 077
BASE=$(mktemp -d "$HOME/mesh-trial.XXXXXXXX") || exit 1
export RUNTIME="$BASE/runtime"
mkdir "$BASE/state" "$BASE/logs"
printf '%s\n' '{"version":2,"revision":1,"repositories":{}}' > "$BASE/registry.json"
meshed-daemon --runtime "$RUNTIME" --registry "$BASE/registry.json" --init
printf 'Run the client with RUNTIME=%s\n' "$RUNTIME"
```

For this trial choose a machine or isolated account without a version 1 writer.
Run the following command in the foreground. In a second terminal, set
`RUNTIME` to the printed path and put the same build on your `PATH`.

```sh
meshed-daemon --runtime "$RUNTIME" --registry "$BASE/registry.json" \
  --writer-state "$BASE/state" --writer-logs "$BASE/logs" \
  --interval-seconds 300 --no-v1
```

The interval controls scheduled repository sync. File backup also watches
for changes and rescans at startup. If the file watcher is unavailable,
Mesh reports the problem and checks for changes periodically while it retries.
Ctrl-C stops the daemon. Reuse the same
paths and foreground command to restart. Keep the runtime private. It contains
the socket, local authentication material, status and operation receipts.
The state directory holds source claims, private history and restore journals.

The daemon looks for GitHub CLI in the standard Homebrew and system locations.
For another installation, the person starting the backup writer can specify
`--github-cli /absolute/path/to/gh`. Use the real executable path in a trusted
directory outside every source. The daemon checks the path and permissions
at startup. A destination cannot select an executable. Standalone recovery
uses the standard locations.

**If version 1 sync exists**, use `--v1-config /absolute/path/repos.json`
instead of `--no-v1`. Every writer must understand the shared ownership checks
and use the same state directory. Older binaries cannot enforce these checks.
Never start two writers on the same source. Parent and child folders, aliases
and linked working trees can overlap. Pausing retains ownership. File backup
does not transfer ownership or change the version 1 schedule.

## Choose a destination and folder

Follow the [worked example](../../README.md#folder-backup) or the
[CLI guide](cli.md#choose-a-destination-once) for the full options. For GitHub,
use an existing GitHub CLI sign-in. Mesh uses `gh api` to check the signed-in
account and the owner. Use `--context` to select an existing absolute GitHub
CLI configuration directory. Otherwise Mesh checks the daemon's environment
in order, using `GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/gh` or `$HOME/.config/gh`.
The first configured location must exist. Mesh saves its resolved path with
the account. Check both in the preview. On Linux, start the daemon in the
signed-in user's desktop session if GitHub CLI uses Secret Service. Never
supply a token or put credentials in a URL.

1. Preview a named destination. Check the host, account, owner and file limit.
   Confirm that preview to save the settings.
2. Preview a folder or an existing working tree with `--primary` and optional
   repeated `--copy` arguments. Inspect the locations, readers, exclusions and
   held files. Use `backup details` to page through paths. Stop here to cancel.
3. Confirm the folder preview using its ID and revision. Mesh can now create
   a private GitHub repository for each new location. For other servers or a
   local disk, choose an existing empty location per folder and independently
   review access. A copy never becomes primary automatically.

For generic Git servers, confirm the owner independently. A path can name
a directory on the server or a subgroup. For example, to back up to
`ssh://backup@archive.example:2222/srv/repos/notes.git`, set the host to
`archive.example:2222` and choose the `backup` account and its SSH agent.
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

## Capture limits

Select an ordinary folder or the root of a repository's working tree. Mesh
refuses bare repositories, Git metadata and individual subfolders of a working
tree. Select the root and exclude unwanted paths so Mesh can check ignore
rules and staged files. Exclude nested repositories explicitly. If a nested
repository appears later, [change the exclusions](cli.md#change-exclusions)
to resume capture with the same source, locations and history. The last
saved version can still reach a destination while a new scan is blocked.

For a working tree, run the daemon as the same user and with the same
`HOME` and `XDG_CONFIG_HOME` as the repository owner. Mesh asks Git to read
the source's fetch and push locations, including URL rewrites, before
accepting a destination. These checks do not contact the remotes. Mesh
uses separate Git settings for private history and delivery. Keep backup
storage separate even when two hostnames or SSH aliases reach the same server.

Mesh respects `.gitignore` and the repository's `info/exclude`. For working
trees it uses the repository’s `core.ignoreCase` setting when matching paths,
including during recovery with locally saved rules. It also checks
Git’s default user ignore file (`$XDG_CONFIG_HOME/git/ignore` or
`$HOME/.config/git/ignore`). The config directory, its `git` directory and the
file must belong to the user running Mesh and must not allow writes by others.
An explicit `core.excludesFile` can select that file, `/dev/null` or a file
directly inside the working tree's `.git/info/` directory. Mesh stops the scan
if it cannot read the rules safely, including when a path uses a symlink or
points elsewhere. Check your ignore settings before retrying.

The smallest file limit across the primary and copies applies to every save.
GitHub.com allows at most 100 MiB per file in this workflow. Mesh holds back
oversized or unreadable files, hard links and unsafe links. It also holds names
that collide after Unicode normalization or case folding, end in a space or period, or contain a
backslash. Mesh preserves safe relative links such as `./notes`.

Git also checks a few special filenames. Mesh can hold an incompatible
`.gitmodules` or `.gitattributes` entry while saving changes to other files.
The preview reads metadata and ignore rules. Content checks happen at save
time, so check the held paths after the first save.

## Check the result

Run `mesh backup list --runtime "$RUNTIME"` to find the source ID. Use it as
`SOURCE`. Check the latest local version and each destination separately.

```sh
mesh backup status "$SOURCE" --runtime "$RUNTIME"
mesh backup issues "$SOURCE" --runtime "$RUNTIME"
mesh status watch --runtime "$RUNTIME"
```

Status shows when Mesh is saving locally, checking a destination or sending
a backup. When these overlap, the local save takes priority on screen.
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
- For missing or revoked access, restore the original account in the chosen
  GitHub CLI context or reconnect the selected SSH agent. Mesh retries account
  checks with increasing delays up to 15 minutes. A changed identity needs review.
  Local saves and independent copies can continue.
- If creation is uncertain, check the exact owner, location and privacy with
  the provider. Preserve the operation receipt. Mesh does not blindly repeat
  a creation request or remove a repository. Never reuse unexpected storage.
  If you have verified that the repository is the intended one and still
  empty, set `URL` to its exact clone URL. For a single primary named
  `home`, preview the replacement with the following command.

```sh
mesh backup rebind "$SOURCE" --primary "home=$URL" --runtime "$RUNTIME"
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
mesh backup history "$SOURCE" --target "$TARGET" --runtime "$RUNTIME"
mesh backup compare "$SOURCE" --target "$TARGET" --other "$VERSION" --runtime "$RUNTIME"
mesh backup restore "$SOURCE" --target "$TARGET" --version "$VERSION" \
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
mesh backup recovery export "$SOURCE" --target "$TARGET" \
  --file "$HOME/notes-recovery.json" --key export-notes --runtime "$RUNTIME"
```

On another computer, use the matching client and daemon binaries. Restore the
account through its usual credential store. Check the record against the
location you expect. Use the exact URL or local path as `LOCATION`.

```sh
mesh backup recovery inspect "$HOME/notes-recovery.json"
mesh backup recovery extract "$HOME/notes-recovery.json" \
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
`mesh backup recovery extract --help` for account options.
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
mesh backup restore "$SOURCE" --version "$VERSION" --path drafts --in-place --runtime "$RUNTIME"
mesh backup restore-apply --in-place --preview "$ID" --revision "$REV" \
  --key restore-drafts-1 --runtime "$RUNTIME"
```

Mesh saves pending work, keeps displaced bytes in private recovery storage and
records the result as a new version. In-place restore requires a supported
filesystem and recovery storage on the same volume. Staged targets, unsafe
paths and concurrent edits can block the operation. For an interrupted or
ambiguous result, preserve the original runtime, history, source and
`restore-<operation>.json`, every `restore-<operation>.plan-<number>` and
`restore-<operation>.files` in the state directory. On restart Mesh can
verify a completed save and finish the receipt. An interrupted exchange
or a missing or damaged segment requires inspection. Check the operation
and both versions before making further changes.
Never replay a file replacement manually to guess whether it ran.

## Pause or roll back

1. Preview `mesh backup pause "$SOURCE" --runtime "$RUNTIME"` and confirm
   with the displayed command. Check for pending changes and outstanding
   delivery. Preserve the last verified recovery record.
2. To release ownership, preview `mesh backup detach "$SOURCE" --runtime "$RUNTIME"`
   and confirm the displayed change. Detaching preserves local and remote
   history. Export records **before** detaching.
3. Stop the foreground daemon and allow it to drain. Keep the registry, runtime,
   claims, source and state together. Check the original writer's configuration
   and remote heads before any separately approved handoff. Never delete locks
   or downgrade a registry to make a previous build accept it.
