---
type: tech-topic
parent: tech.md
scope: conflict resolution
covers: automatic resolution for enrolled folders, conflict copies, records, undo, live edits
updated: 2026-12-23
---

# Mesh — Conflict resolution

This contract applies to enrolled folders, and to [enrolled repositories](tech.md#enrolled-repositories) where the user turned automatic resolution on. All other repositories [stop on conflict](tech.md#captured-tip-reconciliation-and-publication--r4). It serves the [product promise](product.md#automatic-conflict-resolution) that no version is discarded.

## Contract

Each merge has two sides: the **device** and the **remote** change. The remote side is the [gateway branch](tech-cloud.md#destinations-and-branch-ownership), an outdated live edit or, for a repository, one configured remote. Several incoming tips are merged one after another. The base is their last common version.

### Order of work

1. Commit pending device changes, so every input to the merge is already in history.
2. Compute the merge in the object database with `git merge-tree`. This touches neither the folder nor the index.
3. Resolve each remaining path with the table below and build the complete result tree.
4. Record the intended result durably, then update only the changed paths in the folder.
5. Before replacing a path, confirm that it still matches the captured device version. If it does not, capture it and restart from step 1.
6. Create a merge commit with both histories as parents, then advance the device branch.

An interruption at any step resumes from the recorded result or restarts from committed inputs.

A repository also requires a clean index before step 2. Keep its hooks, signing and ignored files intact, and update its index together with the folder.

### Resolution table

Apply the first row that fits.

| Case | Result |
|---|---|
| One side changed, or both made the same change | Take the change |
| Text edits in different places; rename on one side and edit on the other | Accept Git's three-way merge |
| JSON, YAML or note properties with changes to different fields | Merge by field. If unrelated formatting would change, use the overlapping text row |
| A pattern the user marked as append-only | Keep the lines of both sides |
| Overlapping text edits | Keep the device lines, add the remote edits that do not overlap, and save the complete remote file as a conflict copy |
| Binary files, or different new files with one name | Keep the device file and save the remote file as a conflict copy |
| Edited on one side, deleted on the other | Keep the edited file |
| Renamed differently on each side | Keep the device name with the merged content |
| File on one side, folder on the other | Keep the device entry and save the remote entry under a conflict name |
| Names the device filesystem cannot keep apart, such as case-only differences | Treat them as one name and apply the matching row above |
| Symbolic link or executable flag changed differently | Keep the device entry and record the remote one |

If both inputs of a structured file parse and the merged result does not, discard that merge and apply the binary row. Rename detection compares content and can pair the wrong files. Accept its result only when the content of both sides stays present.

### Conflict copies

Save the copy beside the original as `name (conflict, remote, YYYY-MM-DD HH.MM).ext` in device time. Keep the extension. Never overwrite an existing entry; add a counter. After it is saved, a copy is an ordinary file that is backed up, edited and deleted like any other.

### Deletion guard

A remote change that deletes an unusually large share of a folder waits for the user's approval. Local backup and delivery to the copies continue meanwhile. The feature design sets the threshold.

### Records, review and undo

The merge commit lists each resolved path with its rule and the base, device and remote versions. The list of open conflicts comes from history, so it survives a lost cache. Users and granted agents can list, compare, resolve and undo. Undo and resolve create a new version and check for later edits first. An agent may submit a merged file as a resolution. The engine calls no model and works offline.

### Live edits

A write names the revision its author started from. If the file changed since, use that revision as the base, the current file as the device side and the submitted content as the remote side, then apply the same table. The result tells the caller whether its content was applied, merged or saved as a copy. A caller can ask for refusal instead of a merge.

## Verification

Test every table row in both directions through reconnect and live edits. For each case, prove that both complete versions can be recovered from history. Also cover an edit during the merge, an interruption after each step, repeated runs that must not create a second copy, and a conflict in an existing conflict copy.

## Integration points

| Surface | Responsibility |
|---|---|
| Core | Merge, resolution table and records; one implementation |
| Daemon | Applies results to the folder and holds the queue |
| Gateway | Uses the engine for outdated edits against the backup; never merges the two branches |
| CLI and MCP | List, compare, resolve and undo |
| Status clients | Show the number of conflicts to review, separately from delivery |
