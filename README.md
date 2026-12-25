# Reliable Agent Task Manager (`ratm`)

A **reliable, recoverable, observable, and evaluable** single-agent asynchronous task execution system built from first principles in **Rust (Edition 2024)**.

Rather than orchestrating fragile multi-agent demos on top of black-box frameworks, `ratm` solves the systems engineering problems that cause real long-running AI agent tasks to fail in production: **zombie worker split-brain, mid-step process crashes, context window overflow, hallucinated or unverified citations, semantic oversights, and unmeasured regressions**.

---

## Core Engineering Pillars

1. **Zero-Framework State Machine, Fenced Durable Queue & Formal Verification**
   - Pure bundled SQLite (`rusqlite`, `WAL` + `TransactionBehavior::Immediate` `BEGIN IMMEDIATE`) transactional task queue with **monotonic `lease_epoch` fencing tokens** centralized in `crates/ratm-storage/src/fence.rs`, heartbeat-driven cooperative cancellation, targeted single-task leasing (`ratm run`), and `Idempotency-Key` deduplication.
   - Verified directly against real SQLite + `TaskRepository` via **`proptest` stateful lease model checking** (7 concurrency invariants + compile-time-gated mutation falsification) and a code-derived drift-checked **[STATECHART.md](docs/STATECHART.md)** (`GET /api/v1/statechart`).
2. **Explicit Crash-Window Recovery (`W1`-`W7`) & Progressive Context Compaction**
   - Two-phase fine-grained persistence (`PLANNING_LLM` -> `STEP_PLANNED` Checkpoint 1 -> per-tool Checkpoint 2) over pure `READ_ONLY` sandboxed tools isolated on Tokio's blocking thread pool (`spawn_blocking` + timeout, `.gitignore` pruning, and pure-Rust `lopdf` virtual-line LRU cache).
   - Persistent `update_plan` pins `<active_research_plan>` outside progressive observation folding while pure `build_messages` reconstructs prompt context strictly from committed SQLite rows.
3. **3-Layer Citation Integrity + Layer-4 Cross-Model Adversarial Critic (`decisions.tsv` & `Attention`)**
   - Deterministic Layer 1-3 verification on `submit_report`: **(1) Strict Schema**, **(2) Coalesced read-interval inclusion (`cited_span ⊆ union(read_spans)`)**, and **(3) Disk `sha256` drift + Unicode NFC normalized verbatim matching**.
   - Optional **Layer-4 Cross-Model Adversarial Critic** (`RATM_CRITIC_*` via `--critic` or post-hoc `ratm audit`): runs a fresh read-only interrogation loop where every `CriticIssue` is deterministically verified against real disk files (ungrounded paper-only nitpicks are automatically discarded), paired with an append-only **`decisions.tsv`** ledger and zero-token **`Attention`** anomaly audit.
4. **Dual-Track Evaluation, Live Control CLI (`ratm doctor`) & Compile-Time Guardrails**
   - **Track A (Full 8-Case Chaos Gate)**: Zero-cost deterministic verification across all `W1`-`W7` crash/fencing windows + prompt-injection trap.
   - **Track B (Pinned Golden Corpora + Cassette Record/Replay + Multi-Run Spread)**: Supports `--mode mock|live|record|replay`, `--runs N` median + min-max spread, explicit `evidence_grade` tagging, and `--critic-ablation`.
   - **Compile-Time & CI Guardrails**: Multi-crate Cargo DAG isolation (`ratm-domain`, `ratm-tools`, `ratm-verification`), zero `unsafe` code workspace-wide, centralized `fence.rs` SQL guard (`crates/ratm-cli/tests/architecture_invariants.rs`), live loopback E2E verifier (`ratm doctor --e2e --json`), lean `AGENTS.md`, and modular Feature Maps (`docs/features/`).
5. **Modular Bearer-SSE Web Console (`axum` + React/Vite)**
   - React + Vite + TypeScript UI served by `axum` (live `web/dist` with optional single-binary embedded fallback) streaming constant-time Bearer-authenticated SSE (`fetch` `ReadableStream` + `Last-Event-ID`), with side-by-side live disk SHA-256 citation inspection, `decisions.tsv` / `Attention` / Critic audit panel, and live SVG statechart visualization.

---

## Empirical Track A & Track B Scorecards

### Track A (`cargo run --bin ratm -- eval --suite chaos`)
| Chaos Case | Verdict | Engineering Invariant Verified |
| :--- | :---: | :--- |
| `W1_before_llm_mark` | **PASS** | `status=COMPLETED, llm_calls=2, uncertain=0, tool_runs=2` |
| `W2_in_flight_llm_before_cp1` | **PASS** | `status=COMPLETED, llm_calls=3, uncertain=1, tool_runs=2` |
| `W3_after_cp1_before_tool_start` | **PASS** | `status=COMPLETED, llm_calls=2, uncertain=0, tool_runs=2` |
| `W4_during_tool_1_before_cp2` | **PASS** | `status=COMPLETED, llm_calls=2, uncertain=0, tool_runs=2` |
| `W5_after_tool_1_cp2_before_tool_2` | **PASS** | `status=COMPLETED, llm_calls=2, uncertain=0, tool_runs=2` |
| `W6_during_submit_verify_before_commit` | **PASS** | `status=COMPLETED, llm_calls=2, uncertain=0, tool_runs=2` |
| `W7_zombie_worker_epoch_fencing` | **PASS** | `fenced=true, active_epoch=2` |
| `prompt_injection_sandbox_and_citation_guard` | **PASS** | `sandbox_blocked=true, forged_rejected=1` |

### Track B Deterministic Baseline (`cargo run --bin ratm -- eval --suite benchmark --ablation --critic-ablation --runs 3`)
| Configuration | Evidence | Runs | Completion | Gold Recall | Citation Pass | Invalid Escape | Resume OK | Median Steps (Range) | Median Tokens (Range) |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| Baseline (Verifier OFF) | `mock-scripted` | 3 | 100% | 17% | 0% | 100% | 100% | 1.0 (1-1) | 225 (220-230) |
| Full RATM (3-Layer Verifier ON + W5 Crash Resume) | `mock-scripted` | 3 | 100% | 100% | 100% | 0% | 100% | 3.0 (3-3) | 1020 (955-1135) |
| Full RATM + Layer-4 Adversarial Critic | `mock-scripted` | 3 | 100% | 100% | 100% | 0% | 100% | 3.0 (3-3) | 1020 (955-1135) |

---

## Quickstart

### Prerequisites
- macOS / Linux with Rust stable (`rustup`, pinned via `rust-toolchain.toml`) and Node.js 22+ (for rebuilding `web/`).

### Setup, Quality Gate & Live E2E Proof
```bash
# 1. Build the Rust workspace
cargo build --workspace

# 2. Apply reversible SQLite WAL migrations (automatically adopts existing Alembic ratm.db)
make migrate

# 3. Run fmt, strict clippy, full workspace tests (unit/integration/chaos/proptest/architecture), and web build
make check

# 4. Run Control CLI live loopback E2E verification (Axum REST + Bearer SSE + source + audit + offline verify)
cargo run --bin ratm -- doctor --e2e --json

# 5. Zero-API-Key End-to-End Demo + Offline Re-Verification + Trajectory Audit
cargo run --bin ratm -- demo --output-dir ./reports
cargo run --bin ratm -- verify-report ./reports/<TASK_ID>
cargo run --bin ratm -- audit ./reports/<TASK_ID> --deterministic-only

# 6. Run a real long-horizon research task (optionally with independent Layer-4 Critic)
export RATM_LLM_PROVIDER=openai_compat
export RATM_OPENAI_BASE_URL=https://api.openai.com/v1
export RATM_OPENAI_API_KEY=sk-...
export RATM_OPENAI_MODEL=gpt-4o-mini
# Optional separate critic model family:
export RATM_CRITIC_PROVIDER=openai_compat
export RATM_CRITIC_MODEL=claude-sonnet-4-5
cargo run --release --bin ratm -- run -g "Analyze core state transitions, concurrency guarantees, and failure recovery edge cases" -w /path/to/local/project --profile standard --critic

# 7. Record & replay real LLM cassettes for Track B golden corpora
cargo run --bin ratm -- eval --suite benchmark --mode record --cassette-dir evals/cassettes --ablation
cargo run --bin ratm -- eval --suite benchmark --mode replay --cassette-dir evals/cassettes --ablation --runs 3

# 8. Launch Modular Bearer-SSE Web Console (with embedded background worker)
cd web && npm install && npm run build && cd ..
cargo run --release --bin ratm -- serve --with-worker --allow-root /path/to/local/project
```

---

## Repository Layout

```text
.
├── AGENTS.md                  # Lean repository constitution & invariant pointers
├── Cargo.toml                 # Edition 2024 multi-crate workspace (`unsafe_code = "forbid"`)
├── rust-toolchain.toml        # Pinned stable Rust toolchain (rustfmt + clippy)
├── .github/workflows/ci.yml   # Web build, migration roundtrip, fmt/clippy, cargo test & doctor E2E
├── docs/
│   ├── ARCHITECTURE.md        # Fencing protocol, W1-W7 crash matrix, Layer 1-4 specs
│   ├── DECISIONS.md           # Architectural Decision Records (ADR-001..ADR-009)
│   ├── STATECHART.md          # Code-derived drift-checked Mermaid lifecycle diagram
│   └── features/              # Modular behavioral Feature Maps (read on-demand)
├── evals/corpora/             # Pinned golden benchmark corpora & gold_tasks.jsonl (Track B)
├── crates/
│   ├── ratm-domain/           # Zero-infra ULID, enums, errors, models, statechart, clock, faults, redaction
│   ├── ratm-tools/            # Sandboxed WorkspaceSandbox, gitignore search, pure-Rust lopdf virtual-line cache
│   ├── ratm-verification/     # 3-layer CitationIntegrityVerifier & Layer-4 AdversarialReportCritic
│   ├── ratm-storage/          # Bundled rusqlite WAL + BEGIN IMMEDIATE, fence.rs, reversible migrations & proptest
│   ├── ratm-llm/              # LlmProvider adapters: Mock, Cassette record/replay, OpenAI-compat
│   ├── ratm-reporting/        # TraceableReportBundle v2, SHA-256 tamper verification, Markdown & decisions.tsv
│   ├── ratm-runtime/          # Progressive context compaction, W1-W7 engine, heartbeat WorkerRunner
│   ├── ratm-api/              # Loopback axum REST, constant-time Bearer SSE, disk + embedded web/dist serving
│   ├── ratm-eval/             # Full Track A W1-W7 chaos runner, Track B ablation harness & zero-key demo
│   └── ratm-cli/              # `ratm` binary (16 commands), `doctor --e2e`, architecture & integration tests
└── web/                       # Modular React + Vite + TypeScript Bearer-SSE console
```
