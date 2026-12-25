# Reliable Agent Task Manager (`ratm`) — Architecture Specification

## 1. Design Goals & Non-Goals

### Goals
1. **Deterministic Single-Agent Control**: Explicit state transitions, bounded budgets (`max_steps`, `max_context_tokens`, `max_total_tokens`), cooperative cancellation, and exponential-backoff transient retries without opaque agent frameworks.
2. **Split-Brain & Crash Resilience**: Monotonic `lease_epoch` fencing tokens on every worker write, `BEGIN IMMEDIATE` write transactions on SQLite (`WAL`), threaded isolation (`asyncio.to_thread` + timeout) for blocking tools, and explicit recovery behavior across all 7 failure windows (`W1`–`W7`).
3. **Deterministic Context Reconstruction**: Stateless in-memory worker execution—every LLM turn is reconstructed from committed SQL rows via a pure `build_messages(...)` function with per-tool truncation and sliding-window old observation folding.
4. **Citation Integrity**: Verifiable 3-layer deterministic checks (`Schema` + `Interval Inclusion ⊆ Read Trace` + `SHA-256 Drift & Normalized Quote Match`) on `submit_report` tool calls, paired with bounded self-correction feedback.
5. **Quantifiable Engineering Value**: Dual-track evaluation combining zero-cost CI chaos tests (Track A) with pinned golden corpora, cassette record/replay, and mechanism ablation scorecards (Track B).

### Non-Goals (v1 Scope Pruning)
- **Multi-Agent Orchestration**: No agent-to-agent delegation in v1; reliability of one single agent loop comes first.
- **Priority Scheduling**: v1 uses **strict FIFO by schedulable time (`available_at ASC, id ASC`)** as a deliberate scope reduction (the corpus research domain has no preemption requirement, avoiding priority starvation and aging policies). If priority is needed later, add a column via Alembic migration and update the single poll query in `TaskRepository`.
- **External Mutating Side-Effect Tools**: All v1 corpus inspection tools are strictly `READ_ONLY`; the sole terminal state mutation (`submit_report`) commits atomically inside the fenced SQLite transaction.
- **Online Semantic Entailment Guarantee**: The online 3-layer verifier enforces **citation integrity** (the cited span was actually read, the file has not mutated, and the normalized quote exists verbatim inside the cited line span), not logical/semantic proof that the quote entails the claim.

---

## 2. Task Lifecycle State Machine

Canonical states: `PENDING`, `RUNNING`, `COMPLETED`, `FAILED`, `CANCELLED` (paired with `cancel_requested: bool` for cooperative running-task cancellation).

| Current State | Event / Condition | Next State | Invariants & Side Effects |
| :--- | :--- | :--- | :--- |
| `PENDING` | Worker claims lease (`available_at <= now`) | `RUNNING` | `lease_epoch += 1`, sets `lease_owner`, `lease_expires_at`, `started_at` (if null). |
| `PENDING` | Client requests cancel | `CANCELLED` | Immediate terminal transition; sets `finished_at`. |
| `RUNNING` | `submit_report` passes 3-layer verifier | `COMPLETED` | Requires matching `(lease_owner, lease_epoch)`; writes `final_output_json`, `finished_at`. |
| `RUNNING` | Worker observes `cancel_requested = true` | `CANCELLED` | Fenced write; clears lease fields, sets `finished_at`. |
| `RUNNING` | `TransientRetryableError` (`attempt_count < max_attempts`) | `PENDING` | Fenced write; `attempt_count += 1`, `available_at = now + backoff`, clears lease. |
| `RUNNING` | Lease expired (`lease_expires_at < now`) & `cancel_requested = false` | `PENDING` | Reaper clears stale `lease_owner`, increments `resume_count`, makes eligible for takeover. |
| `RUNNING` | Lease expired & `cancel_requested = true` | `CANCELLED` | Reaper transitions directly to `CANCELLED`, sets `finished_at`. |
| `RUNNING` | Fatal error / retries or validation or budget exhausted | `FAILED` | Fenced write; records `last_error_code`, `last_error_message`, `finished_at`. |

Terminal states (`COMPLETED`, `FAILED`, `CANCELLED`) allow **zero outgoing transitions**.

---

## 3. Fenced Lease Protocol & SQLite Locking

### 3.1 `BEGIN IMMEDIATE` Write Transactions
SQLite deferred transactions that `SELECT` candidate rows and subsequently issue an `UPDATE` trigger a `SHARED -> RESERVED` lock upgrade, which fails immediately with `SQLITE_BUSY` under contention without honoring `busy_timeout`.
- All repository write transactions MUST open with `BEGIN IMMEDIATE`.
- Connection initialization enforces:
  - `PRAGMA journal_mode=WAL;`
  - `PRAGMA synchronous=NORMAL;`
  - `PRAGMA foreign_keys=ON;`
  - `PRAGMA busy_timeout=5000;`

### 3.2 Canonical FIFO Poll Query & ULID Tie-Breaking
Centralized exclusively in `TaskRepository.build_poll_candidate_stmt(now)`:
```sql
SELECT id
  FROM tasks
 WHERE status = 'PENDING'
   AND available_at <= :now
 ORDER BY available_at ASC, id ASC
 LIMIT 1;
```
- Primary key `id` is a **lexicographically monotonic ULID** (48-bit millisecond timestamp + monotonic 80-bit randomness), making `id ASC` a deterministic chronological tie-breaker when `available_at` timestamps match.
- Exponential-backoff retries update `available_at = now + backoff`, naturally placing retried tasks behind currently ready tasks.
- Covered by composite index `ix_tasks_queue_poll (status, available_at, id)` and guarded by an `EXPLAIN QUERY PLAN` integration test asserting index usage without `USE TEMP B-TREE FOR ORDER BY`.

### 3.3 Monotonic `lease_epoch` Fencing
Every worker-originated mutation (`renew_lease`, `mark_step_planning`, `save_step_planned`, `mark_tool_running`, `record_tool_result`, `record_validation`, `complete_task`, `fail_task`, `schedule_retry`, `confirm_cancelled`) executes an atomic fencing guard inside the same `BEGIN IMMEDIATE` transaction:
```sql
UPDATE tasks
   SET updated_at = :now
 WHERE id = :task_id
   AND status = 'RUNNING'
   AND lease_owner = :worker_id
   AND lease_epoch = :expected_epoch;
```
If `rowcount != 1`, the transaction rolls back and raises `StaleLeaseFencingError`, preventing stalled/zombie workers (`SIGSTOP` -> lease expiry -> `SIGCONT`) from corrupting state after another worker takes over at `lease_epoch + 1`.

---

## 4. Crash Windows & Recovery Matrix (`W1`–`W7`)

| Window | Fault Hook Name | Committed DB State at Crash | Recovery Action (`epoch + 1`) | Duplicate LLM Call? | Duplicate Tool Run? | Token Accounting |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **W1** | `before_llm_mark` | Prior step `STEP_COMPLETED` | Start next `step_seq` normally | No | No | Exact |
| **W2** | `in_flight_llm_before_cp1` | Step in `PLANNING_LLM` | Increment `uncertain_llm_calls`, re-issue LLM turn | **Yes (at-least-once window)** | No | Committed tokens exact; `uncertain_llm_calls` tracked separately |
| **W3** | `after_cp1_before_tool_start` | Step `STEP_PLANNED`, tools `PENDING` | Reuse saved `llm_response_json`, run tools from index 0 | **No** | No | Exact |
| **W4** | `during_tool_1_before_cp2` | `Tool_1` `RUNNING`, `Tool_2` `PENDING` | Re-execute `READ_ONLY` `Tool_1` (`attempt_count + 1`), then `Tool_2` | **No** | `Tool_1` re-runs safely | Exact |
| **W5** | `after_tool_1_cp2_before_tool_2` | `Tool_1` `SUCCEEDED`, `Tool_2` `PENDING` | Skip `Tool_1`, execute `Tool_2` directly | **No** | **No (`Tool_1` skipped)** | Exact |
| **W6** | `during_submit_verify_before_commit` | `submit_report` args saved, verdict uncommitted | Re-run deterministic 3-layer verifier and commit verdict | **No** | Read tools skipped | Exact |
| **W7** | `zombie_pause_sigstop_before_write` | Worker-1 stalled past lease expiry; Worker-2 owns `epoch=2` | Worker-1 write hits `rowcount=0` -> `StaleLeaseFencingError` | Blocked | Blocked | Zero corruption (`stale_lease_fenced_total + 1`) |

---

## 5. Deterministic Context Builder & Compaction

`build_messages(task, committed_steps, policy) -> BuiltContext` is a pure function:
1. **Budgets**: `max_total_tokens` caps cumulative billing across the whole task (`BudgetExceededError` -> `FAILED`); `max_context_tokens` governs a single LLM request window.
2. **Untrusted Data Framing**: Tool outputs are wrapped in explicit `<untrusted_corpus_data>` delimiters with system-level anti-prompt-injection rules.
3. **Compaction**:
   - Single read calls truncate at configured line/byte caps with pagination hints.
   - When estimated prompt size exceeds `0.75 * max_context_tokens`, tool outputs from steps older than `current_step - keep_recent_steps` fold into provenance stubs (`path`, `start_line..end_line`, `sha256`), while `tool_executions.evidence_meta_json` remains intact in SQLite for Layer-2 provenance checks.
   - If the folded prompt still exceeds `max_context_tokens`, `build_messages` progressively shrinks `keep_recent_steps` down to `1` and halves `max_tool_result_chars` (down to 512 chars) before folding the final step to `0`, preventing immediate re-read loops on the latest observation; tightened `keep_recent_steps` persists across subsequent turns in the same run.
   - Provider `ContextLengthExceededError` is handled as `AgentRecoverableError`, tightening `keep_recent_steps`, logging a `compaction` decision entry, and retrying the turn.

---

## 6. Three-Layer Citation Integrity Specification

Final answers MUST be delivered via the `submit_report(report: ResearchReport)` terminal tool call.

1. **Layer 1 — Structural Schema**: Strict Pydantic v2 validation (`ResearchReport`, non-empty `findings`, each having `>= 1` `CitationAnchor`).
2. **Layer 2 — Coalesced Read-Interval Inclusion**:
   - Aggregate all `SUCCEEDED` read evidence intervals for `(source_path, page)` and coalesce overlapping/adjacent spans (`[10, 40] ∪ [35, 70] -> [10, 70]`).
   - Every cited `[start_line, end_line]` MUST satisfy `[start_line, end_line] ⊆ coalesced_span`; otherwise emit `UNREAD_LINE_SPAN`.
3. **Layer 3 — File Hash Consistency & Normalized Verbatim Match**:
   - Re-verify `sha256(source_path)` against `evidence_meta.file_sha256`; mismatch emits `SOURCE_FILE_MUTATED_SINCE_READ`.
   - For PDFs (`page >= 1`), look up canonical page-segmented virtual lines in `document_snapshots` keyed by `(source_path, file_sha256, extractor_version="pypdf-v1")`.
   - Apply `normalize_quote(text)` (Unicode `NFC` -> smart-quote normalization -> whitespace/newline collapse to single space -> strip).
   - Reject stitched ellipses (`...` or `…` not literally present in source span -> `ELLIPSIS_STITCHING_FORBIDDEN`) and quotes shorter than 15 normalized characters (`QUOTE_TOO_SHORT`).
   - Assert `normalize_quote(quote_excerpt)` is a contiguous substring of `normalize_quote(target_span_text)`.

---

## 7. Layer-4 Cross-Model Adversarial Critic, `decisions.tsv` & `Attention` Audit

1. **Writer-Reviewer Separation**: An independent `RATM_CRITIC_*` model inspects the submitted `ResearchReport` in a fresh read-only context (`list_dir`, `search_corpus`, `read_file_lines`, `read_pdf_pages`, `submit_critic_verdict`), either as an opt-in Layer-4 completion gate (`--critic`) or post-hoc via `ratm audit` / `POST /api/v1/tasks/{id}/audit`.
2. **Empirical Counter-Evidence Filter**: Every `CriticIssue` must cite a file/page line span that the critic actually read during its interrogation, with a verbatim `counter_evidence_quote` verified on disk. Ungrounded paper-only nitpicks are discarded and counted in `discarded_unverified_issues`.
3. **Append-Only Decision Ledger (`decision_entries` -> `decisions.tsv`)**: Key lifecycle decisions (plan updates, crash recoveries, context compaction, validation rejections, critic verdicts, terminal transitions) are recorded atomically in `decision_entries` and exported alongside `report.md` and `trace_bundle.json`.
4. **Zero-Token `Attention` Scanner**: Highlights crash/lease recoveries, W2 uncertain LLM calls, verification self-repairs, unresolved plan sub-questions, context compactions, and same-model critic overlap.

---

## 8. Formal Stateful Verification, Code-Derived Statechart & AST Guardrails

1. **Stateful Concurrency Model (`tests/formal/test_stateful_lease_protocol.py`)**: Drives real SQLite `WAL` + `TaskRepository` across multi-worker interleavings using Hypothesis `RuleBasedStateMachine`, checking 7 protocol invariants plus a mutation-falsification test proving broken `lease_epoch` fencing fails immediately.
2. **Drift-Proof Statechart (`src/ratm/domain/statechart.py` -> `docs/STATECHART.md`)**: Auto-generated directly from `ALLOWED_TRANSITIONS`, exposed via `GET /api/v1/statechart`, and guarded by CI drift tests.
3. **Inverted Trust Pyramid AST Guardrails (`tests/architecture/test_invariants.py`)**: Enforces layer import isolation, fenced-only `TaskORM` updates, and exact Alembic-vs-ORM schema parity, backed by synthetic violation falsification tests and the `ratm doctor --e2e --json` live loopback control CLI.
