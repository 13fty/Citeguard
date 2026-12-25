# Architectural Decision Records (ADRs)

## ADR-001: Pin Python 3.12 via `uv` (`.python-version` + `uv.lock`)
- **Problem**: Local macOS environments often carry Apple's older system Python (`3.9`) alongside bleeding-edge Homebrew builds (`3.14`), causing native C-extension wheel failures or "green locally, red in CI" drift.
- **Decision**: Standardize on Python `3.12` managed via `uv`, committing both `.python-version` and `uv.lock` and running `uv sync --locked` in GitHub Actions.
- **Trade-off**: Requires installing `uv` (`brew install uv`), in exchange for deterministic resolution across macOS dev and Ubuntu CI.

## ADR-002: SQLite (`WAL` + `BEGIN IMMEDIATE`) Durable Queue with `lease_epoch` Fencing
- **Problem**: Introducing Redis/Celery creates dual-write consistency hazards between queue broker state and SQL checkpoint state, while naive SQLite deferred transactions suffer `SQLITE_BUSY` on read-to-write lock upgrades and naive heartbeats fail under stalled-worker (`SIGSTOP` / blocked event loop) split-brain.
- **Decision**: Keep all queue state, checkpoints, and audit logs in SQLite (`WAL`), open write transactions with `BEGIN IMMEDIATE`, isolate blocking tools with `asyncio.to_thread`, and enforce monotonic `lease_epoch` fencing on every worker write. PostgreSQL adaptation is deferred as a Phase 3 Stretch item.

## ADR-003: Strict FIFO by `available_at` (`ORDER BY available_at ASC, id ASC`) in v1
- **Problem**: Supporting arbitrary integer task priorities introduces starvation/aging semantics and query complexity unnecessary for a single-user/team corpus research engine.
- **Decision**: Prune `priority` from v1 scope. Poll strictly by `(status = 'PENDING' AND available_at <= :now)` ordered by `available_at ASC, id ASC` using lexicographically monotonic ULIDs as tie-breakers and a matching composite index `ix_tasks_queue_poll (status, available_at, id)`. Centralize the poll query in `TaskRepository` so future priority support only requires one Alembic migration and a single query update.

## ADR-004: `submit_report` Terminal Tool Call over `response_format` JSON Schema
- **Problem**: Many OpenAI-compatible model providers reject `response_format={"type": "json_schema"}` when combined with tool definitions or implement structured output inconsistently.
- **Decision**: Deliver the final `ResearchReport` exclusively through a registered `submit_report` terminal tool call, turning malformed JSON or Citation Integrity violations into standard `AgentRecoverableError` tool-result feedback turns.

## ADR-005: Read-Only Inspection Tools Only in v1 (No Unverified External `MUTATING` Tier)
- **Problem**: Designing an external side-effect idempotency tier without any real external mutating tool in the flagship corpus-research scenario creates dead, untested abstraction.
- **Decision**: Scope v1 tools strictly to `READ_ONLY` corpus inspection (`list_dir`, `search_corpus`, `read_file_lines`, `read_pdf_pages`) plus the transactionally fenced `submit_report` control tool.

## ADR-006: Dual-Mode Cross-Model Adversarial Critic with Empirical Counter-Evidence Filtering
- **Problem**: Deterministic 3-layer citation verification proves provenance and verbatim disk text, not semantic entailment or completeness; yet forcing a second LLM on every small task burns tokens, and paper-only LLM reviewers generate false-positive stylistic nitpicks.
- **Decision**: Support an independent `RATM_CRITIC_*` model family in two modes: opt-in in-loop Layer-4 gate (`--critic`) and standalone post-hoc `ratm audit` (plus zero-token `--deterministic-only` trajectory `Attention` auditing over `decisions.tsv`). Every `CriticIssue` is deterministically verified against the critic's own read spans and disk text; unverified nitpicks are discarded automatically.

## ADR-007: Real-Code Hypothesis Stateful Model Checking & AST Inverted Trust Pyramid Guardrails
- **Problem**: Hand-written prose rules in docs are ignored by agents over time, and separate toy formal specifications drift away from production SQLite/repository code.
- **Decision**: Enforce layering boundaries, `_fenced_task_update` write discipline, and Alembic-vs-ORM schema parity via AST/introspection tests (`tests/architecture/test_invariants.py`), verify multi-worker lease concurrency directly against real SQLite WAL + `TaskRepository` via Hypothesis `RuleBasedStateMachine` (`tests/formal/test_stateful_lease_protocol.py`) with mutation falsification, and auto-generate `docs/STATECHART.md` from `ALLOWED_TRANSITIONS`.

## ADR-008: Bearer-Authenticated `fetch` `ReadableStream` SSE Replacing Frontend Polling
- **Problem**: Native browser `EventSource` cannot attach custom `Authorization: Bearer` headers, leading earlier UI code to fall back to 1.5s `setInterval` polling over `/trace`.
- **Decision**: Stream `/api/v1/tasks/{id}/events?follow=true` in `web/src/api/sse.ts` via `fetch` + `ReadableStream` with `Authorization` headers and `Last-Event-ID` cursor resumption, keeping tokens out of URLs while delivering live push updates.

## ADR-009: Full Rust (Edition 2024) Multi-Crate Workspace Rewrite with Bundled `rusqlite`
- **Problem**: Enforcing strict layering isolation, fenced `lease_epoch` SQLite writes, blocking tool thread-pool isolation, and single-binary distribution in Python required runtime AST lint tests and `uv`/C-extension environment management.
- **Decision**: Rewrite the entire backend, runtime, verification, evaluation harness, and CLI in Rust (Edition 2024, `unsafe_code = "forbid"`) across 10 Cargo workspace crates (`ratm-domain`, `ratm-tools`, `ratm-verification`, `ratm-storage`, `ratm-llm`, `ratm-reporting`, `ratm-runtime`, `ratm-api`, `ratm-eval`, `ratm-cli`). Use bundled `rusqlite` with explicit `TransactionBehavior::Immediate` (`BEGIN IMMEDIATE`), centralize every `UPDATE tasks` statement inside `crates/ratm-storage/src/fence.rs`, use pure-Rust `lopdf` with `pypdf-v1` virtual-line parity, adopt legacy `alembic_version` databases seamlessly, and serve the untouched React/Vite `web/` console via `axum` with optional compile-time asset embedding.

## ADR-010: Pivot from Durable Task Queue (`ratm`) to Deterministic Citation Verifier (`citeguard`)
- **Problem**: While `ratm` proved out lease-fenced SQLite execution, W1–W7 crash recovery, and 3-layer citation integrity end-to-end, real developers already run mature coding agents (Claude Code, Codex, Gemini CLI) that own the model loop, tool permissions, and IDE ergonomics. Asking users to replace their primary agent with a bespoke SQLite task-queue runtime creates massive adoption friction, whereas the **single most portable, highest-leverage component** of `ratm` — its zero-LLM deterministic 3-layer citation integrity kernel — solves a concrete failure mode inside *existing* coding agents (hallucinated quotes, off-by-one line ranges, ellipsis stitching, and post-edit line drift in code reviews and audit reports).
- **Decision**: Snapshot and tag the complete `ratm` workspace at `ratm-v1.1-final`, then pivot the repository in-place into **`citeguard`** — a single zero-LLM Rust binary with a pure synchronous verification kernel (`citeguard-core`), Claude Code lifecycle hooks (`PostToolUse` provenance recording + un-bypassable `Stop` verification on the real transcript), an official `rmcp` stdio MCP server (`verify_citations`), and a zero-token `decisions.tsv` / `Attention` ledger. Drop the SQLite queue, HTTP/SSE server, web/desktop UI, PDF extraction, and Layer-4 LLM critic from v1 scope, keep Layer-2 provenance warning-only in Phase 1 until live `claude -p` experiments measure Bash-read false-positive rates, and enforce strict fail-open semantics so hook bugs can never block a developer's session.
- **Trade-off**: Gives up owning the full multi-step execution engine and cross-model semantic critic in exchange for millisecond-latency, zero-API-key integration directly inside existing coding agents and an empirically falsifiable live benchmark gate (10% / 3% bad-report thresholds).
