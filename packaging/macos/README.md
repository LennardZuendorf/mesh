# Mesh menu bar app

Build the read-only `Mesh.app` with `build.py`. Use the scheduled build for
version 1 repository sync reports or the [daemon preview](#daemon-preview)
to test [Data Mesh](../../README.md#data-mesh) with a matching development build.

## Use

### Scheduled backups on this Mac

The scheduled build reads version 1 sync results from the existing scheduled writer.
It does not start a daemon, change the LaunchAgent or run Git. Closing the menu
bar leaves the schedule running.

Build on an Apple Silicon Mac with the pinned Rust toolchain,
Python 3, Node.js 24 with npm and Xcode command line tools. The packaging
script installs the locked UI dependencies and builds the React frontend.
Before running Cargo directly on macOS, run `npm --prefix crates/meshed-menu-bar/ui ci --ignore-scripts`
and `npm --prefix crates/meshed-menu-bar/ui run build` from the repository root.

```sh
python3 -B packaging/macos/test_build.py
python3 packaging/macos/build.py --scheduled
```

The script signs the app and its private `meshed` CLI ad hoc, checks both
executables without a window, creates a native DMG with an Applications link
and verifies the image. It prints paths to the DMG, its SHA-256 file and a
local Homebrew cask. The package version is `SCHEDULED_VERSION` in `build.py`.
The bundle version is its numeric part, and the embedded tools report the
workspace source version. The installed plist records both `MeshPackageVersion` and `MeshSourceVersion`.

For the default Cargo target directory, check the image and install the app
through a fresh local Homebrew tap. Stop if the tap already exists.

```sh
(cd target && shasum -a 256 -c Mesh-*-aarch64-apple-darwin.dmg.sha256)
brew tap-new --no-git mesh-local/beta &&
  cp -n target/Casks/mesh-app.rb "$(brew --repository mesh-local/beta)/Casks/" &&
  brew trust --cask mesh-local/beta/mesh-app &&
  brew install --cask mesh-local/beta/mesh-app
codesign --verify --deep --strict /Applications/Mesh.app
/Applications/Mesh.app/Contents/MacOS/meshed-menu-bar --check-assets
```

The cask depends on the existing `LennardZuendorf/tap/mesh` formula for the
public CLI. Only the formula owns the command on PATH. Alternatively, open
the verified DMG and drag Mesh to Applications. Use just one install method.
There is no Developer ID signature or Apple notarization. Leave Gatekeeper
enabled. If macOS blocks first launch, verify the source and checksum before
using **System Settings → Privacy & Security → Open Anyway**.

The local cask points to a file on this Mac. To replace a local build, quit
the app, rebuild, update the cask copy in the local tap and run
`brew reinstall --cask mesh-local/beta/mesh-app`.
To remove the cask, quit the app and run `brew uninstall --cask mesh-app`.
The app has no uninstall hook for backup data or the schedule.

The app is not part of the GitHub releases or the shared tap. The script
`python3 packaging/homebrew/render_cask.py DIST OUT VERSION` renders a public
cask from the Apple Silicon DMG and its entry in `SHA256SUMS`.

### Reading scheduled reports

The scheduled build reads the version 1 configuration at `~/.config/repo-sync/repos.json`
and up to 64 KiB from the end of the LaunchAgent output file
`~/Library/Logs/repo-sync/scheduler.log` every ten seconds and on wake. It requires the
standard Rust LaunchAgent at `~/Library/LaunchAgents/com.lennarddib.repo-sync.plist`.
The reader checks the file against the rendered job for the default locations
and shows unavailable for any custom job. It never loads or changes the job.
Manual runs and dry runs in the per-repository logs are ignored.
The first cycle after a configuration edit may have loaded the old settings.
Mesh requires two fetch starts for each repository in the visible log after
the last configuration or LaunchAgent change. A new or rotated log can
therefore show unavailable until the second cycle. The IDs `scheduler` and `scheduler-error` conflict with
the job's log names and are unsupported by the bridge.
Only two successful pushes of the same commit in one cycle count as synchronized.
A push result describes the last report. It cannot confirm later edits or remote changes.
A new fetch starts a new cycle, and a dry run cannot refresh a delivery.

A missing log, an unfinished line, a newer scheduler error, or a report older than
20 minutes (one interval plus five minutes) makes the result unavailable. A cycle that has started but still awaits a push result shows Pending.
A fetch failure blocks the cycle. One accepted push and one failed push
produce partial delivery. The panel omits raw errors, URLs, paths and Git hashes.
It works without a daemon. To inspect the same model without opening a window, run

```sh
/Applications/Mesh.app/Contents/MacOS/meshed-menu-bar --scheduled-status
```

## Develop

### Daemon preview

The read-only panel shows the local version and the last verified version for
each Data Mesh destination. Compare the primary and copies separately. Closing
the panel leaves the daemon running. The [Data Mesh guide](../../docs/operators/folder-backup.md)
covers the private runtime and the distinction between local saves and verified delivery.

Run `python3 packaging/macos/build.py` from the repository root on an Apple Silicon Mac with
the pinned Rust toolchain, Python 3, Node.js 24 with npm and Xcode command line tools. The packaging
script installs the locked UI dependencies and builds the React frontend.
Before running Cargo directly on macOS, run `npm --prefix crates/meshed-menu-bar/ui ci --ignore-scripts`
and `npm --prefix crates/meshed-menu-bar/ui run build` from the repository root. The build uses
the locked release profile and Tauri's custom protocol. It needs no Tauri CLI.

The script prints the path to `Mesh-<version>-arm64.zip` in Cargo's
target directory. It extracts the zip into temporary storage, verifies the
ad hoc signature, architecture, accessory metadata and icon, then runs the
packaged executable with `--check-assets`. This checks the embedded panel files
and version without creating a window or connecting to a daemon.

The `e2e (macos)` CI job builds the Apple Silicon preview on `macos-15` and
retains it for seven days. These are test packages. Developer ID signing, notarization,
public releases and installation are separate steps. Leave Gatekeeper enabled.

### Isolated desktop acceptance

Use a disposable Mac account with no installed Mesh service. Use the same
revision for the app and daemon. The menu bar waits for confirmation after
event replay. A daemon without confirmation support will leave the menu bar
unavailable. Existing clients can still use the original subscription.

Build the preview locally. In a fresh shell from the repository root, set
`archive` to the absolute path printed by the build. The following creates an
empty test registry and starts a foreground daemon with no writer or timer.

```sh
cargo build --locked -p meshed-daemon
umask 077
fixture=$(mktemp -d /private/tmp/mesh-preview.XXXXXXXX)
ditto -x -k "$archive" "$fixture"
mkdir "$fixture/runtime"
printf '%s\n' '{"version":2,"revision":1,"repositories":{}}' > "$fixture/registry.json"
target/debug/meshed-daemon --runtime "$fixture/runtime" --registry "$fixture/registry.json" --init
target/debug/meshed-daemon --runtime "$fixture/runtime" --registry "$fixture/registry.json"
```

In a second shell, set `fixture` to that same absolute temporary directory.
Launch the extracted executable only in the isolated desktop session.

```sh
MESH_MENU_BAR_PREVIEW_RUNTIME="$fixture/runtime" \
MESH_MENU_BAR_PREVIEW_REGISTRY="$fixture/registry.json" \
"$fixture/Mesh.app/Contents/MacOS/meshed-menu-bar" --runtime "$fixture/runtime"
```

- Verify light and dark tray appearance, no Dock icon, keyboard focus, Escape,
  VoiceOver names and announcements, and placement across displays with
  different scale factors. Reveal Config must select only the test registry.
- Stop the test daemon with Control-C. Reopen the panel offline, then restart
  the daemon with the last command above, omitting `--init`. Verify reconnection.
- Choose **Quit mesh** and verify the daemon remains available. Stop that daemon separately.

The empty registry cannot demonstrate partial delivery or active work. On a
separate disposable fixture with local Git destinations, check long rows,
one failing mirror, last verified times, the attention glyph, sleep during an
update and recovery after missed events. Verify no stale success appears as
current. Quit while a push is blocked and verify its completion and the next
scheduled cycle. The automated daemon test
`writer_timer_runs_after_client_exit_and_runs_again` covers the disconnected
client case separately from the native Quit action.

Record the commit, architecture, macOS version and observations in
[issue 10](https://github.com/LennardZuendorf/mesh/issues/10) before closing it.

### Preview a separate backup LaunchAgent

The release archive and Homebrew formula leave scheduling unchanged.
`render-daemon.py` prints a plist. It never installs or loads it. The job
starts the writer when loaded and restarts it after an unsuccessful exit.
The daemon owns the timer.

Use a disposable account and a fresh label. Set `daemon` to the canonical
absolute path of the matching `meshed-daemon` executable. Set `fixture` to a
private canonical directory with an initialized runtime, registry and
version 1 test configuration. Use separate owner-only directories for
runtime, state and logs, and owner-only files for both configurations.

```sh
umask 077
python3 packaging/macos/render-daemon.py --label mesh.backup.fixture \
  --daemon "$daemon" --runtime "$fixture/runtime" --registry "$fixture/registry.json" \
  --writer-state "$fixture/state" --writer-logs "$fixture/logs" \
  --interval-seconds 300 --v1-config "$fixture/repos.json" > "$fixture/preview.plist"
plutil -lint "$fixture/preview.plist"
```

Pass the same version 1 configuration the other writer uses. Only use
`--no-v1` in place of `--v1-config PATH` when version 1 is absent. Keep
credentials in the approved store or agent. The plist contains no secrets.

Loading a job requires separate approval. For a rehearsal, verify both
writers complete disjoint cycles, restart the test daemon and verify both
histories. Roll back by stopping only the temporary job. Preserve the
registry, runtime, writer state, backup histories and version 1 job.

Back to the [Mesh README](../../README.md).

## Build the isolation candidate

Use an Apple Silicon build host with the pinned Rust toolchain, Node and the
macOS command-line development tools. An isolation candidate requires an
explicit native dependency lock. Download or build its inputs separately in
reviewed staging. The package builder reads the lock and copies its inputs.
It leaves archived CLI releases and the scheduled reader package available.

```sh
python3 packaging/macos/build.py --isolation-tools /absolute/path/tools-lock.json \
  --sign-identity 'Developer ID Application: Example (TEAMID)' \
  --notary-profile mesh-notary
```

For a disposable local trial, pass `--sign-identity -` and omit
`--notary-profile`. Keep Gatekeeper enabled for released packages. The
isolation artifact is `Mesh-isolation-<version>-arm64.zip` in Cargo's configured
target directory. Extract to a fresh path. Verify the app before using it
from that absolute location.

The lock is JSON with `version` 1 and a `files` object keyed by installed
basename. Include `curl`, `git`, `git-remote-https`, `ssh`, `ssh-keygen`, `gh`, and
every non-system Mach-O library used by those programs. Each entry has a
`binary` and `license` object, each with a `path` and lower-case SHA-256
`sha256`. Paths may be absolute or relative to the lock. Each entry also
specifies the upstream HTTPS `origin`, exact tool `version` and
`updateOwner`. Use a native arm64 tool build. Keep the third-party notices
and source distribution details with the candidate. The builder checks
input hashes, relocates approved libraries and signs nested code before
signing the app. It verifies the extracted archive and the final versions.

`Mesh.app/Contents/MacOS` contains `mesh`, `meshed`, `meshed-daemon` and
`mesh-identity`. Private tools live under `Contents/Helpers` and need no
PATH entry. The network worker receives bounded Git packs and authorized
GitHub API requests through private pipes. GitHub App requests use the
bundled curl inside the network worker. The daemon verifies the signed
tool inventory, file digests and sandbox entitlements before it starts a
packaged helper. Only the local grant holder
can present a folder picker and reopen its scoped bookmark. Removing an
owned bookmark receipt revokes future Mesh use of that receipt. The worker's
sandbox has outbound network access and no folder grants.
