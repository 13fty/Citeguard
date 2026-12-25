# AGENTS.md — Reliable Agent Task Manager (`ratm`)

Single-agent asynchronous research engine in Rust (Edition 2024) on bundled SQLite (`WAL` + `BEGIN IMMEDIATE`), monotonic `lease_epoch` fencing, W1-W7 two-phase recovery, 3-layer citation integrity, and optional Layer-4 cross-model adversarial critic.

## Hard Invariants (Enforced by Compiler & CI — Do Not Bypass)

1. **Layering (`crates/ratm-cli/tests/architecture_invariants.rs` + Cargo DAG)**: `ratm-domain` has zero internal dependencies; `ratm-tools` depends only on `ratm-domain`; `ratm-verification` depends only on `ratm-domain` and `ratm-tools` (never `storage/runtime/api/cli`).
2. **Fenced Writes**: All `UPDATE tasks` SQL statements MUST live exclusively inside `crates/ratm-storage/src/fence.rs`, and all worker writes MUST flow through `fenced_task_update(..., LeaseFence { ... })`.
3. **Reversible Migration Parity**: Every SQLite schema change requires paired `.up.sql` and `.down.sql` migrations in `crates/ratm-storage/migrations/` passing `upgrade -> downgrade -> upgrade` roundtrip tests.
4. **Statechart Sync**: If `state_machine.rs` or `statechart.rs` changes, run `make statechart` to refresh `docs/STATECHART.md`.
5. **Prove It Works**: Never ship on "compiles" or mock-only claims. Run `make check` and `cargo run --bin ratm -- doctor --e2e --json` (`verdict == "VERIFIED"`).

## Verification Commands

- Full quality gate: `make check` (`cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace` incl. `proptest` formal & architecture invariants, `web` build)
- Live loopback E2E proof: `cargo run --bin ratm -- doctor --e2e --json`
- Chaos & benchmark scorecards: `cargo run --bin ratm -- eval --suite chaos` and `cargo run --bin ratm -- eval --suite benchmark --ablation --critic-ablation --runs 3`
- Refresh statechart: `make statechart`

## Behavioral Feature Maps (Read On-Demand by Module)

Open only the file matching the subsystem you are editing:
- [docs/features/README.md](docs/features/README.md) — regression order & module index
- [docs/features/queue-and-fencing.md](docs/features/queue-and-fencing.md)
- [docs/features/execution-and-recovery.md](docs/features/execution-and-recovery.md)
- [docs/features/citation-and-critic.md](docs/features/citation-and-critic.md)
- [docs/features/api-sse-web.md](docs/features/api-sse-web.md)
- [docs/features/eval-and-doctor.md](docs/features/eval-and-doctor.md)
