---
name: mesh
description: Inspect Mesh health and explain safe next steps to the user.
---

# Mesh

Run this block as one command to verify the binding and read Mesh health. If verification fails or a verification tool is missing, stop and ask the user to repair the signed Mesh installation. Use only this bound executable. Keep receipts and environment values private.

```sh
/bin/sh <<'MESH_HEALTH'
{{MESH_VERIFY}}
doctor_exit=0
"$cli" doctor --json || doctor_exit=$?
"$cli" status --json --require-healthy || exit "$?"
exit "$doctor_exit"
MESH_HEALTH
```

Treat exit 6 as health unconfirmed. Identify the source, failed destination, last verified revision, cause and next safe action from the returned evidence. An old push receipt alone does not establish current delivery.

Ask the user to perform interactive permissions, enrollment and writes. Keep conflict resolution and Git settings under the user's control.

The [operator guide](agents.md) ships beside the original skill in the verified app at `Contents/Resources/skills/mesh/agents.md`. After installation use that bundled copy for troubleshooting. A locked key needs the operator to restore access. A partial delivery needs fresh evidence for each affected destination before you report success.
