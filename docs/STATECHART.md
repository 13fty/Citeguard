# RATM Task Lifecycle Statechart & Concurrency Invariants

> **Auto-generated from `crates/ratm-domain/src/statechart.rs` and `state_machine.rs`.**
> Do not hand-edit. Refresh via `make statechart`; verified by `cargo test --workspace`.

## 1. Canonical Lifecycle State Diagram

```mermaid
stateDiagram-v2
    [*] --> PENDING : create_task (Idempotency-Key)
    PENDING --> RUNNING : acquire_next_lease / acquire_lease_for_task
    PENDING --> CANCELLED : request_cancel while PENDING
    RUNNING --> COMPLETED : submit_report passes Layer 1-3 (+ optional Layer 4)
    RUNNING --> FAILED : fatal error / budget or validation retries exhausted
    RUNNING --> CANCELLED : cooperative worker exit OR reaper sees expired lease + cancel_requested
    RUNNING --> PENDING : schedule_retry (transient backoff) OR reaper recovers expired lease
    COMPLETED --> [*]
    FAILED --> [*]
    CANCELLED --> [*]
```

## 2. Transition & Fencing Invariant Table

| Source | Target | Trigger | Fencing Guard | Guaranteed Invariant |
| :--- | :--- | :--- | :--- | :--- |
| `PENDING` | `RUNNING` | acquire_next_lease / acquire_lease_for_task | `BEGIN IMMEDIATE + lease_epoch = lease_epoch + 1` | At most one active `(lease_owner, lease_epoch)` owns a RUNNING task. |
| `PENDING` | `CANCELLED` | request_cancel while PENDING | `BEGIN IMMEDIATE status == PENDING` | Terminal immediately; sets `finished_at` and `cancel_requested = true`. |
| `RUNNING` | `COMPLETED` | submit_report passes Layer 1-3 (+ optional Layer 4) | `fenced_task_update(worker_id, expected_epoch)` | Atomic W6 commit clears lease and persists `final_output_json`. |
| `RUNNING` | `FAILED` | fatal error / budget or validation retries exhausted | `fenced_task_update(worker_id, expected_epoch)` | Terminal; records redacted `last_error_code` and clears lease. |
| `RUNNING` | `CANCELLED` | cooperative worker exit OR reaper sees expired lease + cancel_requested | `fenced_task_update OR reaper lease_expires_at < now` | Expired cancelled task never re-enters PENDING. |
| `RUNNING` | `PENDING` | schedule_retry (transient backoff) OR reaper recovers expired lease | `fenced_task_update OR reaper lease_expires_at < now` | Clears stale lease; bumps `attempt_count` or `resume_count`. |

## 3. Crash-Window Recovery Boundaries (`W1`-`W7`)

| Window | Fault Hook | Recovery Guarantee |
| :---: | :--- | :--- |
| **W1** | `before_llm_mark` | Prior step committed; resume starts next step_seq cleanly. |
| **W2** | `in_flight_llm_before_cp1` | Step in PLANNING_LLM; increments uncertain_llm_calls. |
| **W3** | `after_cp1_before_tool_start` | Reuses saved llm_response_json; skips duplicate LLM. |
| **W4** | `during_tool_1_before_cp2` | Re-runs READ_ONLY Tool_1 (`attempt_count + 1`). |
| **W5** | `after_tool_1_cp2_before_tool_2` | Skips SUCCEEDED Tool_1; resumes directly at Tool_2. |
| **W6** | `during_submit_verify_before_commit` | Re-runs deterministic verifier; commits once. |
| **W7** | `zombie_pause_sigstop_before_write` | Stale epoch hits rowcount=0 -> fenced. |
