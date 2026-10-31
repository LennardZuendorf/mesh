# Meshed specification

The current root spec lives in [docs/spec](docs/spec/product.md), selected by `.vibe/spec.json`. Resolve it with `vibe-spec root`.

- [Product](docs/spec/product.md): running service and approved application direction.
- [Technical contract](docs/spec/tech.md): implemented R1–R6, reconciliation and planned architecture.
- [Operations](docs/spec/tech-operations.md): owned exclusion, privacy, migration recovery and release evidence.
- [Delivery state](docs/spec/plan.md): completed work, pending features and gates.
- [Lessons](docs/spec/lessons.md): failures and durable prevention rules.

Node is implemented. Rust, daily checkpoint history, the daemon, file MCP and Tauri remain planned. Product approval does not establish implementation or live deployment approval.

Original delivery/activation authorization is preserved as [historical evidence](docs/releases/2026-10-22-original-contract.md). Commands live in [README.md](README.md); dated installed results live in [release records](docs/releases/2026-10-30-sync-recovery.md).
