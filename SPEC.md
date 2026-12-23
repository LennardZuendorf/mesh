# Mesh specification

The current root spec lives in [docs/spec](docs/spec/product.md), selected by `.vibe/spec.json`. Resolve it with `vibe-spec root`.

- [Product](docs/spec/product.md): running service and approved direction.
- [Technical contract](docs/spec/tech.md): implemented R1–R6, reconciliation and planned architecture.
- [Backup destinations and remote access](docs/spec/tech-cloud.md): branch ownership, gateway, routing and authorization.
- [Conflict resolution](docs/spec/tech-conflicts.md): automatic resolution for enrolled folders and opted-in repositories.
- [Design language](docs/spec/design.md): shared cyberpunk identity, design tokens, accessibility and logo direction for the planned application.
- [Operations](docs/spec/tech-operations.md): owned exclusion, privacy, migration recovery and release evidence.
- [Delivery state](docs/spec/plan.md): completed work, pending features and gates.
- [Lessons](docs/spec/lessons.md): failures and durable prevention rules.

Node and the native Rust version 1 sync engine are implemented in source. The installed runtime is Rust. Folder backup, repository enrollment, automatic conflict resolution, file access and remote access remain planned. The daemon and menu bar are in review. Product approval does not establish implementation or live deployment approval.

Original delivery/activation authorization is preserved as [historical evidence](docs/releases/2026-10-22-original-contract.md). Commands live in [README.md](README.md); dated installed results live in [release records](docs/releases/2026-10-30-sync-recovery.md).
