# Pre-release QA

Run this suite against the commit intended for release. Use clean, disposable
Linux and macOS guests. Use Apple silicon for macOS. The macOS guest needs its own logged-in desktop
session for menu bar acceptance.

## Prepare the guests

1. Fetch the candidate and record its full commit SHA. Check out the same SHA
   in each guest and confirm it with `git rev-parse HEAD`. Record the guest
   image, OS, CPU architecture, Git, Rust and Node versions.
2. Use a fresh guest home. Keep host folders, credential agents and existing
   Mesh state out of the guest. Keep source, local bare Git destinations and
   daemon state on guest-native storage. Build dependencies may need network
   access. All file-sync fixtures below use local Git paths.
3. Install Node.js 24 with npm, Python 3, Git, the Rust channel pinned by
   `rust-toolchain.toml` with `rustfmt` and `clippy`, Vibe, ShellCheck,
   actionlint and Ruby. On macOS, install the Xcode command line tools.
4. If lanes run in parallel, give each lane its own guest and fixtures. Run
   watcher tests without overlapping heavy builds or suites on that guest.

## Run automated checks

From the candidate checkout in each guest, run each command and retain its
output and exit status. Run later independent checks after a failure.

```sh
node scripts/check.mjs spec
node scripts/check.mjs lint
cargo build --workspace --locked
node scripts/check.mjs test
```

On macOS, run `cargo build --workspace --locked` after the lint command
builds the bundled frontend. The test job runs the locked Rust suite,
both engines against the shared sync cases, the daemon scenarios, the
panel model and the Homebrew renderer.

On macOS, also build the two menu bar packages.

```sh
node scripts/check.mjs e2e
python3 packaging/macos/build.py --scheduled
```

Record the preview ZIP and scheduled DMG checksums and versions. The scheduled
DMG carries a package version and a source version. Check the extracted ZIP
and mounted DMG as described in the
[macOS package guide](../../packaging/macos/README.md). If a watcher test
times out, preserve the original failure. Rerun the named case alone, then
rerun the full guest suite to check whether the failure recurs.

## Exercise file sync and recovery

Use the [disposable folder example](../../README.md#data-mesh) and the
[foreground writer setup](folder-backup.md#start-a-local-daemon). Create
two bare Git repositories under the fixture directory. Use one as the
primary and add the other with `--copy "disk=$trial/copy.git"` when
previewing the folder. After enrollment, clone each branch into its own
directory outside the enrolled source. Use synthetic files and keep the
fixture daemon separate from any scheduler.

| Case | Expected result |
| --- | --- |
| Save a local edit and push a distinct edit from each clone, one at a time | Both destinations and the enrolled source converge. Check branch tips, file bytes and the version reported for each delivery. |
| Move the copy out of place before a sync cycle, edit locally, then restart the daemon with the same state | The pending version and its bytes survive. Publication waits for both required branches to be fetched. Return the copy, refresh and verify both destinations. |
| Reject one destination's push using a fixture-only Git hook after both fetches can succeed | The earlier accepted destination keeps its verified version. The failing destination reports its own failure. Remove the hook and verify both tips converge. |
| Push a deletion and then create a conflicting edit in a separate trial | Review precedes application. Verify source bytes while review is pending. Read every page and confirm the current preview. For a conflict, verify the displaced versions remain recoverable. |
| Add an excluded file and push an upstream ignore-rule change | Protected paths remain held or excluded. Verify that neither destination contains their bytes. |
| Restore an older version to a new directory outside the source | Compare bytes and executable modes against the selected commit. Check the enrolled source and destination tips before and after the restore. |

Use `mesh status show`, `mesh status watch` and `mesh sync issues` with the
fixture runtime. Follow the [incoming review](folder-backup.md#review-incoming-changes)
and [recovery instructions](folder-backup.md#recovery-and-restore) for the
approval and restore commands.

## Exercise the packaged macOS UI

Open the verified preview ZIP in the guest desktop using the
[isolated desktop recipe](../../packaging/macos/README.md#isolated-desktop-acceptance).
Use the populated fixture above after the empty-registry smoke test. Point
the app at that fixture's runtime and registry.

- Check the tray icon in light and dark mode, the absence of a Dock icon,
  panel placement at available display scales, keyboard focus, Escape and
  VoiceOver. Reveal Config should open the fixture registry.
- Compare panel status with CLI status during a save, blocked delivery
  and recovery. Confirm verified versions and times for each location.
- Stop and restart the fixture daemon. Check that the panel shows the
  unavailable state, then returns to current status after reconnecting.
  Quit the panel and confirm the writer still runs and completes work.
- Check the scheduled DMG with a disposable version 1 configuration and
  synthetic scheduler logs. Verify complete, partial, missing and stale
  reports using the [scheduled reader](../../packaging/macos/README.md#reading-scheduled-reports).
  Keep Gatekeeper enabled and leave scheduler jobs unloaded.

## Check release artifacts and record the result

Use the artifact checks in the [release workflow](../../.github/workflows/release.yml).
For each supported CLI target, check the archive checksum, extract it, verify
the four executable versions and run both Python daemon suites against the
extracted binaries on a compatible guest. Test macOS on Apple silicon and Linux musl on
arm64 and x86_64. Check that the package includes `LICENSE` and that
the Linux binaries are static. Run all three targets natively.

After verifying its checksum against `SHA256SUMS`, set `archive` to the
absolute path to the guest's CLI archive. Run from the candidate checkout.

```sh
unpacked=$(mktemp -d)
tar -xzf "$archive" -C "$unpacked"
for binary in mesh meshed meshed-daemon mesh-identity; do
  "$unpacked/$binary" --version
done
python3 tests/cli-daemon.py "$unpacked/mesh" "$unpacked/meshed-daemon"
python3 tests/backup-daemon.py "$unpacked/mesh" "$unpacked/meshed-daemon" "$unpacked/meshed"
```

Check that the Homebrew formula renders from the same archives and checksum
file. The CLI release and menu bar packages have separate artifact checks.

For the first Data Mesh release, also record the
[provider acceptance evidence](../spec/plan.md#verification-and-release-gates)
for a dedicated GitHub App, containerized GitHub CLI login and dedicated SSH
key on the same packaged candidate. Use approved test identities and
repositories. Check attribution, rotation, delivery and restore after
personal account or agent changes. Check that revocation preserves pending
work and the healthy copy's result. Record the combined Vibe review for the
candidate. When shipping a writer change, include the
[disposable scheduler rehearsal](../spec/tech-release.md#scheduler-handoff)
and record delivery and rollback evidence.

For each lane, record the candidate SHA, guest, artifact hashes, commands,
exit status, and a log or screenshot path. Mark each case **pass**, **fail**
or **blocked**. Keep the initial failure and subsequent results together.
Check the `ci` verdict on the exact candidate. A release recommendation
requires passing evidence for the intended artifacts, platforms and guest
acceptance cases. Record any gaps before requesting approval to ship.
