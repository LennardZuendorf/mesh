# Folder backup prerequisites

Both implementation gates passed on 25 December 2026 at
[75c2b9d](https://github.com/LennardZuendorf/mesh/commit/75c2b9de7a1cec5fa2d15e6d066c22455c730950).
This supersedes the earlier preflight in the folder backup plan.
The published package covers repository sync. Folder backup remains
in development. The installed writer and scheduler stayed unchanged.

## Rust CLI delivery

[PR #38](https://github.com/LennardZuendorf/mesh/pull/38) merged. The
[release workflow](https://github.com/LennardZuendorf/mesh/actions/runs/51700066920)
completed, including public download verification. GitHub published
[v0.2.1](https://github.com/LennardZuendorf/mesh/releases/tag/v0.2.1) at
01:20:36 UTC. The tag resolves to the commit above.

The downloaded Apple Silicon archive matched the published sums and asset
metadata. The extracted `meshed --version` reported 0.2.1.

- Archive SHA-256 `962fc829192cd20263d639e819df5d83a0b97157950999cbe1a33e252f51d7a8`
- Executable SHA-256 `2abef53ef6db51a5079b6d5d05cdde99694e6f39d8ece0185b72fed81f0934ce`

For [#3](https://github.com/LennardZuendorf/mesh/issues/3), the extracted
executable ran against a disposable case-insensitive repository with two
local bare remotes. The first commit grouped `Agents/new` and `Agents/old`.
The second contained only `tracked`. Both remote heads matched the local tip
`640bb42bebe2b6b515cd837b45b32270b202681b`. The working tree was clean
and a second run left the tip unchanged.

## Daemon and registry

For [#4](https://github.com/LennardZuendorf/mesh/issues/4), all 85 daemon
tests passed on the same tag using an isolated home and local Git fixtures.
They covered exclusive writer ownership, serialization, revision checks,
interrupted operation receipts, restart and event replay with sequence gaps.

```sh
cargo test --offline --locked -p meshed-daemon --tests --no-fail-fast
```

This verifies the daemon source. Installing it, activating a job or moving
a live repository to the new writer requires separate approval.
