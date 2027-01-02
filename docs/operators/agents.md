# Mesh agent skill

The signed macOS package contains one versioned Mesh skill. You can install it from the interactive setup or as a separate step. Skills-only setup needs no backup enrollment, provider login, daemon or login job.

## Preview and install

Run the executable inside your verified Mesh app. Substitute its canonical absolute location if you installed the app elsewhere.

```sh
/Applications/Mesh.app/Contents/MacOS/mesh install --skills-only --preview --json
```

The `meshed.cli.v1` response includes each planned path, the detected and possible readers, and any directories to create. Claude Code uses `CLAUDE_CONFIG_DIR` when set. Codex, OpenCode, Factory Droid and OMP share a single file under `~/.agents/skills`. Hermes uses its native profile directory or a configured directory. A harness installed later can see the shared file. Because those readers share one file, they cannot be installed or removed independently.

If the preview has a `preview_id`, approve the same action and target with the returned ID and revision. Choose a unique retry key for the operation and keep it for retries.

```sh
/Applications/Mesh.app/Contents/MacOS/mesh install --skills-only --preview PREVIEW_ID --revision REVISION --idempotency-key RETRY_KEY --approve --json
```

Use `--target claude`, `--target shared` or `--target hermes` before `--preview` to limit the scope. When Hermes uses the shared directory, review the shared group in the preview. To remove that file, explicitly target the shared group or preview removal of all owned skills. Skip the approval to leave the skill files alone. Request and review a fresh preview if the installer reports a stale approval. For an interrupted operation, repeat the original approved command and retry key. A different payload cannot reuse that key.

To remove an owned copy, preview `uninstall`. To restore the previous owned copy, preview `rollback` and keep its signed package available at the original location. Approve with the same action, target, ID, revision and retry key. Mesh preserves edited or foreign copies and reports blocking paths.

```sh
/Applications/Mesh.app/Contents/MacOS/mesh install --skills-only uninstall --target shared --preview --json
/Applications/Mesh.app/Contents/MacOS/mesh install --skills-only rollback --target shared --preview --json
```

## Verify and read health

Open a fresh session in your harness and check that it can find the Mesh skill. Use a fresh session to confirm discovery and run the health check to confirm command use.

The installed skill contains a command block bound to the exact executable. Run it as written. It verifies the private receipt, canonical executable location, ownership, bundle signature and executable digest before running `doctor --json` and `status --json --require-healthy`. If verification fails or a verification tool is missing, repair the signed installation and preview the skill again. Use the repaired package’s bound absolute path.

An abbreviated status response for a blocked copy can look like this:

```json
{"schema":"meshed.cli.v1","kind":"status","data":{"mode":"scheduled","healthy":false},"error":null}
```

Exit 6 means the health requirement was not confirmed. Inspect the source and each destination, including the last verified revision and any reported pending delivery. Use current destination readback to confirm delivery. A locked key or disconnected destination needs the operator to restore access and run a fresh check. A missing or moved package needs installer repair. Ask the operator before changing permissions, enrolling sources, applying a preview, or making changes to Git or sync settings.
