---
type: tech-topic
parent: tech.md
scope: conflict resolution
covers: shared conflict policy, deletion guard, conflict copies, records, undo, live edits
updated: 2026-12-28
---

# Mesh — Conflict resolution

Every enrolled source [stops on unresolved conflicts](tech.md#capture-and-delivery) unless the user opts into the later automatic resolution feature. Preserve both inputs and the Git operation state. Never publish an unresolved result. Apply the same rules regardless of where Git metadata lives. The [deletion guard](#deletion-guard) also applies without automatic resolution.

## Contract

Each merge has a local side and one incoming tip from a configured branch, the optional [gateway branch](tech-cloud.md#destinations-and-branch-ownership) or a stale live edit. Integrate pinned inputs in deterministic order. Use their common base. Manual recovery is available from the first release. The [automatic procedure](#order-of-work) requires a later opt-in.

### Manual recovery

The first release provides CLI recovery for every source. Persist a Mesh-owned conflict record with exact parent commits, affected paths, base, both versions, index and operation markers. Expose read-only inspection after restart. Preview the user's supplied result for each path, including any explicit deletion. Keep both inputs recoverable. Never choose a side automatically.

Confirm against the preview, owner, revisions and content hashes. Under exclusion fetch all required tips again, check the operation is still Mesh-owned and reject stale edits. Preserve the proposal on failure. Only this narrow recovery operation may finalize a pending Mesh merge. Apply reviewed paths through the guarded file protocol, preserve unrelated work and require normal hooks and signing. Journal completion by operation ID. Resume the ordinary cycle from fresh observations before publication. Leave foreign operations untouched.

### Order of work

1. For sync, validate all required inputs and commit eligible local changes under the [shared contract](tech.md#capture-and-delivery). For a live edit, pin the submitted and current versions.
2. Compute the merge in the object database with `git merge-tree`. This touches neither the folder nor the index.
3. Resolve each remaining path with the table below and build the complete result tree.
4. Record the intended result durably, then update only the changed paths in the folder.
5. Before replacing a path, confirm that it still matches the captured device version. If it does not, capture it and restart from step 1.
6. Create the merge commit with both histories as parents and advance the local synchronized branch only after revalidation.

An interruption at any step resumes from the recorded result or restarts from committed inputs.

Require a clean index before step 2 for sync. Preserve hooks, signing and ignored files. Keep the index consistent with the working folder, including when stored externally.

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

For every source, pause before applying a remote deletion above the reviewed threshold, including a fast-forward. Retain the proposed tree and both versions. Bind approval to the affected paths and exact inputs. Continue saving local work while waiting, but withhold publication of the unresolved result. Recompute the preview if inputs change. Until a threshold is set, every incoming deletion needs review.

Persist a distinct deletion request before mutation even for a clean fast-forward with no conflict. The CLI can list, preview, decline, approve and resume it after restart. Bind the decision to the exact deleted paths and recoverable versions, owner, local tree, index, working bytes, target result and all remote revisions. Declining keeps files intact and sync paused. Reacquire exclusion and refresh all inputs before applying. Invalidate changed previews and never reuse a decision for a different result. Resume through the guarded file protocol and the ordinary sync cycle. No automatic resolution is required.

### Records, review and undo

The merge commit lists each resolved path with its rule and the base, device and remote versions. The list of open conflicts comes from history, so it survives a lost cache. Users and granted agents can list, compare, resolve and undo. Undo and resolve create a new version and check for later edits first. An agent may submit a merged file as a resolution. The engine calls no model and works offline.

### Live edits

Without opt-in, refuse stale edits. A write names the revision its author started from. If the file changed since, use that revision as the base, the current file as the device side and the submitted content as the remote side, then apply the same table. The result tells the caller whether its content was applied, merged or saved as a copy. A caller can ask for refusal instead of a merge.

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
