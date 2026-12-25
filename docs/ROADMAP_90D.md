# 90-Day Engineering Roadmap & Execution Status

Scope priorities follow **MoSCoW** (`[Must]`, `[Should]`, `[Could / Stretch]`). All Phase 1-3 deliverables plus the `v1.1` Reliability, Adversarial Verification & Engineering Guardrails upgrades are implemented and verified.

---

## Phase 1 (Days 1-30): Task Lifecycle, Fenced SQLite Queue & Early Real-LLM Slice (`v0.1.0`)

- [x] **[Must]** Standardize Python 3.12 via `uv`, Alembic baseline (`0001_initial_schema`), `ruff`, and strict `mypy`.
- [x] **[Must]** Implement canonical `TaskStatus` state machine (`src/ratm/domain/state_machine.py`) and unit tests.
- [x] **[Must]** Implement `BEGIN IMMEDIATE` `TaskRepository`, `Idempotency-Key` dedup/409 conflict, FIFO composite index (`ix_tasks_queue_poll`) with `EXPLAIN QUERY PLAN` guard, monotonic `lease_epoch` fencing, and lease reaper.
- [x] **[Must]** Implement cooperative cancellation, exponential-backoff retries, path-whitelisted `WorkspaceSandbox`, threaded read tools, `OpenAICompatibleProvider`, FastAPI (`127.0.0.1` + Bearer auth + SSE), and Typer/Rich CLI.

---

## Phase 2 (Days 31-60): W1-W7 Crash Recovery, Context Folding & Citation Integrity (`v0.2.0`)

- [x] **[Must]** Implement two-phase checkpointing (`PLANNING_LLM` -> Checkpoint 1 `STEP_PLANNED` -> per-tool Checkpoint 2) across all `W1`-`W7` crash windows and prompt-injection sandbox guard.
- [x] **[Must]** Implement pure `build_messages` context reconstruction, pinned `update_plan` (`0002_research_plan_and_cli_trust`), and sliding-window observation folding.
- [x] **[Must]** Implement `ReadPdfPagesTool` (`document_snapshots` cache), `ListDirectoryTool`, `SearchCorpusTool`, and deterministic 3-layer `CitationIntegrityVerifier` with bounded self-correction feedback.

---

## Phase 3 (Days 61-90): Dual-Track Evaluation, Verifiable Bundles & Web Console (`v1.0.0`)

- [x] **[Must]** Populate 3 pinned corpora (`corpus_01_mini_service`, `corpus_02_mixed_docs_pdf`, `corpus_03_pinned_oss`), `gold_tasks.jsonl`, `CassetteLLMProvider`, and Track A/B scorecards.
- [x] **[Must]** Implement self-contained `report.md` + sealed `trace_bundle.json` exporter and offline `ratm verify-report` re-verification.
- [x] **[Should]** Build React + Vite + TypeScript traceability console (`web/`) with side-by-side live disk SHA-256 citation inspection.

---

## v1.1 Upgrade: Adversarial Verification, Formal Stateful Testing & Inverted Trust Pyramid

- [x] **Runtime & Storage Hardening**: Split `TaskRepository` into cohesive internal mixins (`_base`, `_queue_ops`, `_execution_ops`), fixed heartbeat immediate cooperative cancellation, added targeted `acquire_lease_for_task` for `ratm run`, progressive context compaction with persistent `keep_recent_steps`, `os.walk` directory pruning + PDF LRU cache, and Alembic-backed `ensure_database_ready`.
- [x] **Layer-4 Cross-Model Adversarial Critic & Decision Ledger (`0003_critic_and_decisions_ledger`)**: Independent `RATM_CRITIC_*` provider with empirical disk counter-evidence filtering (auto-discarding unverified nitpicks), append-only `decision_entries` exported as `decisions.tsv`, zero-token `Attention` anomaly scanner, `ratm audit`, and `POST /api/v1/tasks/{id}/audit`.
- [x] **Formal Stateful Verification & Drift-Proof Statechart**: Hypothesis `RuleBasedStateMachine` driving real SQLite + `TaskRepository` (7 invariants + mutation falsification) and code-derived `docs/STATECHART.md` + `/api/v1/statechart`.
- [x] **Full Track A/B Evaluation & Control CLI**: Expanded CLI Track A to all 8 cases (`W1`-`W7` + prompt injection), upgraded Track B with `mock|live|record|replay`, `--runs N` median/range reporting, and `--critic-ablation`; added `ratm doctor --e2e --json`, AST architecture guardrails (`tests/architecture/`), lean `AGENTS.md`, and 5 modular Feature Maps (`docs/features/`).
- [x] **Modular Bearer-SSE Web Console**: Split `App.tsx` into focused components, replaced 1.5s polling with `fetch` `ReadableStream` Bearer SSE (`Last-Event-ID`), added `decisions.tsv` / `Attention` / Critic audit tab and live SVG statechart panel, and wired `web/` build + `ratm doctor --e2e --json` into GitHub Actions CI.
