---
type: tech-topic
parent: tech.md
scope: operations
covers: exclusion, recovery, privacy, conflict preservation
updated: 2026-12-28
---

# Mesh — Operations and recovery

These contracts govern every writer and deployment boundary in the [technical root](tech.md). The Node CLI refuses unsafe state. Inspected recovery is a separately approved operator procedure, not an implemented automatic reclamation or conflict-resolution service.

## Recover an earlier local save

Run `mesh sync pending SOURCE --runtime "$RUNTIME" --json` on the enrolled device. The daemon lists up to 64 local saves, newest first. Pass `data.next` as `--cursor` for the next page. Each entry identifies the version, saved tree, base commit, registry revision, capture time and available evidence. A successful sync clears the active pending indicator and retains these versions. The list alone gives no proof of delivery.

Select `data.saves[].version` and read a file with `mesh sync pending SOURCE --version "$VERSION" --path draft --runtime "$RUNTIME" --json`. Without a version, a path selects only the active pending save. Read `data.contents` as an array of bytes. For files longer than 65,536 bytes, repeat with the same version and `--byte-offset` set to the number of bytes already received, until reaching `data.length`. This works offline and leaves the working folder untouched. Current and retained exclusions still apply.

## Owned exclusion and recovery

Acquire exclusion before reading write-planning state. PID absence and age are evidence, not release authority. A migration exclusion may deliberately outlive its process. Preserve public exclusion, private staging, journals, permanent recovery locks and provenance until its producing protocol proves completion.

Verify exact reviewed helper, canonical producer paths, acquisition/request bindings, token, device/inode identities, persisted markers and original executable/configuration pins. Recover the verified producer protocol when necessary; do not substitute unlinking or a new ownership receipt. Derive resumption from all persisted markers and Git history, not one output file or unrelated cache.

Hold runner exclusion across recovery and installation. Apply approved privacy protections while repository exclusion is owned. Release against original pinned inputs before replacing installed bytes. Confirm the exact release marker, install/verify the candidate, then release the owned runner. Failed steps retain exclusions, partial-operation receipts and evidence for inspected continuation.

Cleanup compares directly to the original ownership receipt; a new pathname stat cannot adopt a replacement inode. Preserve displaced content/identities in private durable recovery storage. Pathname rechecks do not provide filesystem compare-and-swap against external writers. Never remove foreign exclusions or Git lock files.

## Privacy and ignore boundaries

Classify every pending path before resuming a migration. Relocation can invalidate ignore rules. Protect private runtime capabilities, recovery files, generated caches/builds, local reports and relocated archives under current retention policy.

Validate exact ignore changes with path-only disposable fixtures and maintained-source/archive-exception counterexamples. Preserve local bytes and existing exceptions. Pass NUL-delimited names directly to `git check-ignore --stdin -z`; it rejects global `--literal-pathspecs` mode. Test source eligibility and private-output exclusion separately.

Use `lstat`, regular-file checks, exclusive temporary descriptors and owned replacement/recovery protocols for declared regular outputs. Build valid structured fixtures first, then mutate one field. Match fixture namespaces and documents to the producer's real schema.

## Inspected migration reconciliation

This section covers version 1 repositories. Enrolled folders follow the [resolution contract](tech-conflicts.md). The version 1 engine preserves conflicts and stops. Approved manual recovery first reproduces the automatic merge privately and compares its complete staged index map, proving unrelated staged work has not appeared.

Inspect both base-relative change sets and canonical producer/consumer paths. Git may apply active code to historical duplicates without a conflict. Transport accepted deltas into the documented live layout, preserve archive snapshots/displaced bytes and retain independent changes from both histories. Never choose an entire conflict side.

Validate the complete combined tree privately: real producer/consumer tests, routine entrypoints, required file loads, source/output-ignore counterexamples, optional-history boundaries and deterministic generated-pack parity. Compare the committed tree to the validated tree. Preserve hooks/signing; publish through normal captured-tip reconciliation.

## Release and observed status

The [release and cutover contract](tech-release.md) governs source verification, installation, scheduler handoff and observed execution. Apply the exclusion and privacy rules above during release and inspected recovery.

## Evidence and maintenance

Keep current decisions in the root, durable prevention rules in [lessons](lessons.md), and historical counts/hashes/approvals in release records. Baseline warnings and defects first. Preserve stable unit IDs and approval gates during documentation moves. Retire completed feature plans after linking promoted contracts/evidence; unimplemented proposals do not become DONE through promotion.
