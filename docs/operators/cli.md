# Working with the local daemon

These commands are in the Rust source build. Use `cargo build --locked -p meshed-cli` and run `target/debug/mesh` from the checkout. The examples below use `mesh` for that binary. Check the commands supported by your build before using them.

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

A failed destination can retain an earlier verification. Compare the latest result, verification timestamp, stale flag and whether the destination is enabled. A successful status query can report partial or blocked delivery. Watch writes one complete snapshot per update. It marks cached rows stale on disconnect or a sequence gap and starts again from a fresh snapshot. A restart can reuse a previous sequence. Ctrl-C stops only the client.

## Open the read-only dashboard

```sh
mesh tui --runtime "$RUNTIME"
```

Use a terminal with interactive input and output. The dashboard waits for the daemon to confirm its current snapshot after event replay. Use the daemon built with this checkout or one that supports confirmed subscriptions. If the connection drops, the last observations are stale until a new snapshot arrives. An earlier verification can still appear beside a failed delivery. Local edits remain unknown on this protocol.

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

**This build omits resume, sync now and both apply commands.** These require [daemon ownership guarantees](https://github.com/LennardZuendorf/mesh/issues/4) protecting repositories already served by a version 1 schedule. There is no override.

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

Append `--json` to a daemon action. Standard output contains a UTF-8 JSON object followed by a newline, or a stream of these objects for watch. Human diagnostics use standard error. Use `kind` to select the payload. Status includes connectivity, freshness, sequence, registry revision and repository rows. Other successful kinds are `repositories`, `preview` and `operation`. IDs, sequences and revisions are strings. Verification timestamps use UTC RFC 3339 or null.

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
