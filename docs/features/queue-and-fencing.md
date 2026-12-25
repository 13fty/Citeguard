# Feature Map: Queue, Lease Fencing & State Machine

## Sub-features
- Strictly monotonic ULID primary keys (`crates/ratm-domain/src/ids.rs`) and canonical `TaskStatus` transitions (`crates/ratm-domain/src/state_machine.rs`, `docs/STATECHART.md`).
- Durable bundled SQLite `WAL` + `TransactionBehavior::Immediate` (`BEGIN IMMEDIATE`) transactions (`crates/ratm-storage/src/connection.rs`, `crates/ratm-storage/src/migrations.rs`).
- FIFO polling (`available_at ASC, id ASC`) via `ix_tasks_queue_poll`, targeted single-task leasing (`acquire_lease_for_task`), and `Idempotency-Key` deduplication/409 conflict detection (`crates/ratm-storage/src/queue_ops.rs`).
- Centralized `lease_epoch` fencing (`crates/ratm-storage/src/fence.rs`), lease reaping (`reap_expired_leases`), heartbeat cooperative cancellation (`crates/ratm-runtime/src/worker.rs`).

## How to get to it
- Entrypoints: `ratm submit`, `ratm worker`, `ratm cancel`, `ratm list`, `POST /api/v1/tasks`, `POST /api/v1/tasks/{id}/cancel`.
- Code: `crates/ratm-storage/src/{connection,fence,migrations,queue_ops,records,repository}.rs`, `crates/ratm-runtime/src/worker.rs`, `crates/ratm-domain/src/{state_machine,statechart}.rs`.

## Driving it with CLI
```bash
cargo test -p ratm-domain -p ratm-storage
make statechart
```

## Gotchas
- Never open deferred SQLite transactions that read then write; all write operations must flow through `SqlitePool::with_immediate_tx` (`TransactionBehavior::Immediate`).
- Every `UPDATE tasks` statement MUST live exclusively inside `crates/ratm-storage/src/fence.rs` (enforced by `crates/ratm-cli/tests/architecture_invariants.rs`).
- A task with `cancel_requested = true` whose lease expires MUST transition directly to `CANCELLED` in `reap_expired_leases`, never back to `PENDING`.
