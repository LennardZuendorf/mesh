# Mesh menu bar preview

Run `python3 packaging/macos/build.py` from the repository root on a Mac with
the pinned Rust toolchain, Python 3 and Xcode command line tools. The build uses
the locked release profile and Tauri's custom protocol. It needs no Tauri CLI.

The script prints the path to `Mesh-<version>-<architecture>.zip` in Cargo's
target directory. It extracts the zip into temporary storage, verifies the
ad hoc signature, architecture, accessory metadata and icon, then runs the
packaged executable with `--check-assets`. This checks the embedded panel files
and version without creating a window or connecting to a daemon.

The `e2e (macos)` CI job retains its native Intel preview for seven days. Build locally
for Apple Silicon. These are test packages. Developer ID signing, notarization,
public releases and installation are separate steps. Leave Gatekeeper enabled.

## Isolated desktop acceptance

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
- Quit Mesh and verify the daemon remains available. Stop that daemon separately.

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
