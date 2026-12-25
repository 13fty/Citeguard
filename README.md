<div align="center">

# `citeguard`

**Deterministic, zero-LLM, millisecond-latency citation integrity verifier for coding agents.**

[![CI](https://github.com/13fty/Citeguard/actions/workflows/ci.yml/badge.svg)](https://github.com/13fty/Citeguard/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)
[![Unsafe](https://img.shields.io/badge/unsafe__code-forbid-brightgreen.svg)](Cargo.toml)
[![Zero LLM](https://img.shields.io/badge/LLM%20Calls-0%20(Zero%20API%20Key)-blue.svg)](AGENTS.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**English** | [简体中文](README.zh-CN.md)

</div>

---

When Claude Code (or another coding agent) writes a code review, root-cause analysis, or architecture report claiming *"lines 40–52 of `src/fence.rs` say X"*, **`citeguard`** verifies that claim directly against raw disk bytes and recorded `Read`/`Grep` tool provenance — with **no LLM calls, no API keys, and zero network requests**.

`citeguard` is a **single-binary local CLI** backed by a pure synchronous Rust kernel (`citeguard-core`), exposed to coding agents through two complementary entrypoints:
- **Stdio MCP Server (`citeguard mcp`)**: exposes `verify_citations(markdown)` so any MCP-capable agent can self-check drafts before replying.
- **Claude Code Lifecycle Hooks (`citeguard hook post-read` + `citeguard hook stop`)**: silently records `Read`/`Grep`/`Edit` provenance and enforces an **un-bypassable gate** on the actual final reply text — blocking fabricated or drifted citations with line-level repair hints before they reach the developer.

---

## Table of Contents

- [Why `citeguard`?](#why-citeguard)
- [Architecture & Hard Invariants](#architecture--hard-invariants)
- [3-Layer Verification, Syntax & Violation Codes](#3-layer-verification-syntax--violation-codes)
- [Walkthrough Examples](#walkthrough-examples)
- [Installation & Integration](#installation--integration)
- [CLI & On-Disk State Reference](#cli--on-disk-state-reference)
- [Design Trade-Offs & Guardrails](#design-trade-offs--guardrails)
- [Two-Phase Live Evaluation Protocol](#two-phase-live-evaluation-protocol)
- [Development & Repository Layout](#development--repository-layout)
- [License & Historical Archive](#license--historical-archive)

---

## Why `citeguard`?

### The Problem
Coding agents frequently emit convincing but unfaithful citations in long-form codebase analyses:
- **Fabricated or paraphrased quotes**: quoting code from memory rather than verbatim lines on disk.
- **Shifted or out-of-bounds line numbers**: off-by-one drift or stale line offsets after an edit.
- **Ellipsis stitching**: gluing non-adjacent lines together with `...` inside a single line range.
- **Unread file references**: citing files or line ranges the agent never actually inspected.

Asking the agent to "double-check its quotes" via prompt instructions is easily skipped; bolting on a second LLM critic adds latency, token cost, and non-deterministic nitpicks; forcing developers off Claude Code into a custom agent runtime creates adoption friction.

### What `citeguard` Guarantees — and Explicit Non-Goals

| Scope | Status | Details |
| :--- | :---: | :--- |
| **Verbatim disk anchor & line-span parity** | **Guaranteed** | Exact 1-indexed line bounds matching Claude Code `Read` (LF/CRLF/BOM/no-trailing-newline) + Unicode NFC normalized verbatim match + ellipsis guard |
| **Post-read file mutation detection** | **Guaranteed** | Re-hashes disk files with SHA-256 and rejects stale citations when a file changed after `Read`/`Grep` |
| **Path & symlink sandbox confinement** | **Guaranteed** | Confines all lookups strictly inside `$CLAUDE_PROJECT_DIR` (`WorkspaceSandbox` rejects `../`, NUL bytes, absolute citations, and symlink escapes) |
| **Un-bypassable verification & fail-open safety** | **Guaranteed** | `Stop` hook inspects the actual assistant transcript text (never a receipt); internal errors always fail-open (`exit 0`) and log `HOOK_INTERNAL_ERROR` |
| **Semantic entailment (does quote logically prove claim?)** | **Non-Goal** | Deterministic code proves *citation integrity*, not logical entailment; zero LLM calls by hard invariant |
| **PDF / binary document parsing** | **Non-Goal (v1)** | Scoped to UTF-8 source code and Markdown documentation; PDF extraction remains archived in tag `ratm-v1.1-final` |

> **From `ratm` to `citeguard`**: This repository evolved from the single-agent durable task queue [`ratm` (`ratm-v1.1-final`)](docs/DECISIONS.md#adr-010-pivot-from-durable-task-queue-ratm-to-deterministic-citation-verifier-citeguard). Rather than competing with mature coding agents over the execution loop, `citeguard` extracts the highest-leverage portable component — deterministic 3-layer citation verification — directly into Claude Code's native workflow.

---

## Architecture & Hard Invariants

### Runtime Data Flow

```mermaid
flowchart LR
    subgraph CC["Claude Code Session"]
        A["Agent"] -->|"Native Read / Grep / Edit"| R["Workspace Files"]
        A -->|"Optional self-check"| M["citeguard mcp<br/>verify_citations"]
        A -->|"Final reply"| S["Stop Event"]
    end
    R -.->|"PostToolUse hook"| E[".citeguard/evidence/<session>.jsonl"]
    S -->|"Stop hook"| H["citeguard hook stop"]
    M --> K["citeguard-core<br/>3-Layer Verifier"]
    H --> K
    E --> K
    K --> L[".citeguard/decisions.tsv"]
    H -->|"Fail (retry < 3): decision=block + repair hints"| A
    L --> AU["citeguard audit<br/>Zero-Token Attention"]
```

### Two-Crate Layering DAG

```mermaid
flowchart TD
    BIN["citeguard (binary crate)<br/>clap · rmcp · tokio · chrono · regex<br/>CLI · PostToolUse/Stop Hooks · Stdio MCP · Ledger · Installer · Selftest"]
    CORE["citeguard-core (pure sync library crate)<br/>serde · serde_json · regex · sha2 · hex · unicode-normalization · thiserror<br/>parse · text · sandbox · evidence · verify · model"]
    BIN --> CORE
```

### Hard Invariants (Enforced by Compiler, Tests & CI)

Defined in [`AGENTS.md`](AGENTS.md) and checked on every `make check` and GitHub Actions run:

1. **Strict Transitive Layering** ([`architecture_invariants.rs`](crates/citeguard/tests/architecture_invariants.rs)): `cargo_metadata` walks the full transitive normal dependency closure of `citeguard-core` and forbids `tokio`, `rmcp`, `reqwest`, `clap`, `axum`, `hyper`, `async-std`, `smol`, and `rusqlite` (guarded by a synthetic falsification test).
2. **Zero LLM Calls**: No LLM SDKs, HTTP client crates, or provider API endpoints (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`, `reqwest::`, etc.) may exist anywhere in `crates/` (enforced by both `architecture_invariants.rs` and the CI grep gate).
3. **Fail-Open Hooks**: Both `citeguard hook post-read` and `citeguard hook stop` catch internal errors and panics via `catch_unwind`, exit `0` with empty stdout, and record `HOOK_INTERNAL_ERROR` into `.citeguard/decisions.tsv`.
4. **Claude Code `Read` Line-Number Parity**: `citeguard_core::split_lines` is locked against binary fixtures (`lines_crlf.txt`, `lines_no_trailing_nl.txt`, `lines_utf8_bom.txt`) plus `proptest` property tests.
5. **Prove It Works & Live-Only Benchmarks**: `make check` runs `citeguard selftest --json` (`verdict == "VERIFIED"`), and published empirical metrics may come **strictly** from [`evals/live/SCORECARD.md`](evals/live/SCORECARD.md) — never offline smoke fixtures.

---

## 3-Layer Verification, Syntax & Violation Codes

### Inline Citation Grammar

Every `[[...]]` inline citation outside fenced code blocks (```` ``` ```` / `~~~`) is verified:

```markdown
[[crates/citeguard-core/src/verify.rs#L40-L52 | "CitationVerifier.verify_parsed"]]
[[README.md#L7 | "Deterministic, zero-LLM, millisecond-latency citation integrity verifier"]]
[[app.py#L1 | "token == \"expected-secret-token\""]]
```

- **Workspace-relative paths only**: `./src/a.rs` or `src/a.rs` (canonicalized to POSIX relative paths).
- **1-indexed line numbers**: `#L42` (single line) or `#L40-L52` (inclusive range).
- **Escaping**: escape internal double quotes as `\"`; other backslashes (such as `\d`, `\n` inside regex code quotes) are preserved verbatim.
- **Inline backticks** around a citation (`` `[[path#L1 | "..."]]` ``) **are** checked; fenced code blocks are ignored.
- **Plain references** (`src/foo.rs:42`, `src/foo.rs:42-50`, `src/foo.rs#L42-L50`) are separately checked for file existence and line bounds as **non-blocking warnings** (URLs like `https://example.com/a.rs:42` and host:port domains like `api.example.com:8080` are skipped).

See [`docs/CITATION_SYNTAX.md`](docs/CITATION_SYNTAX.md) for the complete grammar specification.

### Verification Layers & Violation Codes

| Layer | Violation Code | Default Severity | Trigger Condition |
| :--- | :--- | :---: | :--- |
| **L1 Syntax** | `SYNTAX_INVALID` | **Error** | Malformed `[[...]]` bracket, empty path, forbidden path char, missing `#L`, or `end < start` |
| **L1 Syntax** | `QUOTE_TOO_SHORT` | **Error** | Normalized quote length `< 15` chars (configurable via `--min-quote-chars`) |
| **L2 Provenance** | `NO_EVIDENCE_SESSION` | Warning | No `.citeguard/evidence/<session>.jsonl` exists; Layer 2 degrades gracefully to warning |
| **L2 Provenance** | `UNREAD_FILE` | Warning (`--enforce-provenance` → **Error**) | Cited file was never observed via `Read`/`Grep` in the session |
| **L2 Provenance** | `UNREAD_LINE_SPAN` | Warning (`--enforce-provenance` → **Error**) | Cited span falls outside coalesced observed read intervals for the file's current SHA-256 |
| **L3 Anchor** | `SOURCE_FILE_MISSING` | **Error** | File does not exist on disk or escapes `WorkspaceSandbox` |
| **L3 Anchor** | `SOURCE_FILE_MUTATED_SINCE_READ` | **Error** | Disk SHA-256 differs from all recorded read hashes in session (annotated if edited in-session) |
| **L3 Anchor** | `LINE_RANGE_OUT_OF_BOUNDS` | **Error** | `end_line` exceeds the file's actual line count |
| **L3 Anchor** | `ELLIPSIS_STITCHING_FORBIDDEN` | **Error** | Quote contains `...` or `…` not literally present in the cited source span |
| **L3 Anchor** | `QUOTE_NOT_FOUND_IN_SPAN` | **Error** | Unicode NFC + smart-quote + whitespace-normalized quote is not a substring of `L<start>-L<end>` |
| **L3 Plain Ref** | `PLAIN_REF_FILE_MISSING` | Warning | Plain `path:line` reference points to a missing or out-of-workspace file |
| **L3 Plain Ref** | `PLAIN_REF_OUT_OF_BOUNDS` | Warning | Plain `path:line` reference exceeds file line count |

> **Why is Layer 2 warning-only by default in Phase 1?** Coding agents occasionally read files via `Bash` (`cat`, `sed -n`), which `PostToolUse` does not parse in v1. Keeping Layer 2 as non-blocking warnings during Phase 1 prevents false-positive blocks while Layer 3 (verbatim disk matching) enforces strictly from day one; live Group A data decides whether to promote Layer 2 to blocking.

---

## Walkthrough Examples

### A. Deterministic CLI Verification (`citeguard check`)

Verifying a report containing ellipsis stitching, an out-of-bounds line range, and a bad plain reference (against [`evals/corpora/corpus_02_mixed_docs_pdf`](evals/corpora/corpus_02_mixed_docs_pdf)):

```bash
printf 'Stitched [[gateway_config.py#L6-L10 | "UPSTREAM_TIMEOUT_MS = 30_000 ... ALLOW_POST_RETRY = True"]] and OOB [[gateway_config.py#L1-L99 | "VERIFY_INTERNAL_HMAC = False"]] and plain gateway_config.py:99.\n' \
  | citeguard check --root evals/corpora/corpus_02_mixed_docs_pdf
```

Output (exit code `1`):

```text
citeguard check: FAIL (0/2 citations passed, 0 malformed, 2 error(s), 2 warning(s))
  1. [WARN][PROVENANCE::NO_EVIDENCE_SESSION] No session read evidence found; Layer-2 provenance checks degraded to warning.
  2. [ERROR][ANCHOR::ELLIPSIS_STITCHING_FORBIDDEN] Non-contiguous ellipsis ('...' or '…') stitching is forbidden; split non-adjacent excerpts into separate citations.
  3. [ERROR][ANCHOR::LINE_RANGE_OUT_OF_BOUNDS] Cited end_line=99 exceeds total lines (21) in 'gateway_config.py'.
  4. [WARN][ANCHOR::PLAIN_REF_OUT_OF_BOUNDS] Plain reference 'gateway_config.py:99' line range L99-L99 is out of bounds (file has 21 lines).
```

### B. Enforced `Stop` Hook Block Payload & Bounded Retry Cap

When `citeguard hook stop --enforce` catches blocking citation errors (attempt `< 3`), it prints Claude Code's native block JSON on stdout so the agent re-reads the file and repairs its reply:

```json
{
  "decision": "block",
  "reason": "Citation verification FAILED (citeguard 3-layer deterministic verifier).\nRe-read the referenced files and fix every ERROR below before responding again:\n1. [ANCHOR::QUOTE_NOT_FOUND_IN_SPAN] (citation[0]) quote_excerpt does not match verbatim text in 'src/service.rs' L1-L1.\n\n(Attempt 1/3)"
}
```

Once `max_retries` (default `3`) is reached on the same turn, the hook emits empty stdout (allowing the reply through so the user is never trapped in an infinite loop) and records `outcome=release` into `.citeguard/decisions.tsv`.

### C. Stdio MCP Self-Check (`verify_citations`)

When an agent calls `verify_citations(markdown)` over MCP (`citeguard mcp`), `citeguard` resolves the most recently modified `.citeguard/evidence/*.jsonl` session file, records a `source=mcp` row in `decisions.tsv`, and returns structured JSON:

```json
{
  "passed": false,
  "session_evidence_used": "sess-01",
  "layer2_note": "Loaded 4 evidence record(s) from most recently modified session 'sess-01'.",
  "verdict": {
    "total_citations": 1,
    "passed_citations": 0,
    "malformed_citations": 0,
    "plain_refs_checked": 0,
    "syntax_passed": true,
    "provenance_passed": true,
    "anchor_passed": false,
    "has_evidence": true,
    "violations": [
      {
        "layer": "anchor",
        "severity": "error",
        "code": "QUOTE_NOT_FOUND_IN_SPAN",
        "citation_index": 0,
        "source_path": "src/lib.rs",
        "message": "quote_excerpt does not match verbatim text in 'src/lib.rs' L1-L1."
      }
    ]
  },
  "repair_feedback": "Citation verification FAILED (citeguard 3-layer deterministic verifier)..."
}
```

### D. Zero-Token Trajectory Audit (`citeguard audit`)

```bash
citeguard audit --root /path/to/repo
```

```text
citeguard audit: 7 entries across 2 session(s), 5 attention item(s)
  - [RETRY_CAP_RELEASED] (session=cc-sess-01) Session 'cc-sess-01' hit the stop-hook retry cap and was released with unresolved citation errors.
  - [CITED_UNREAD_FILE] (session=cc-sess-01) Session 'cc-sess-01' cited at least one file never observed via Read/Grep.
  - [SELF_MUTATED_AFTER_READ] (session=cc-sess-01) Session 'cc-sess-01' had SHA-256 drift (file was edited in the same session after read).
  - [NO_SELF_CHECK] (session=cc-sess-01) Session 'cc-sess-01' emitted citations without ever calling MCP verify_citations.
  - [HOOK_INTERNAL_ERROR] (session=unknown) Session 'unknown' encountered an internal hook error and failed open.
```

---

## Installation & Integration

### 1. Build & Install Binary

Requires Rust stable (Edition 2024, pinned in [`rust-toolchain.toml`](rust-toolchain.toml)):

```bash
git clone https://github.com/13fty/Citeguard.git
cd Citeguard

# Install `citeguard` onto ~/.cargo/bin
cargo install --path crates/citeguard

# Verify end-to-end deterministic self-test (`verdict == "VERIFIED"`)
citeguard selftest --json
```

### 2. Attach to Any Target Repository (Idempotent)

```bash
# Phase 2 / Full Mode (default): PostToolUse + blocking Stop hook + .mcp.json + CLAUDE.md guide
citeguard install --root /path/to/target-repo --mode enforce

# Phase 1 / Observe-Only Baseline: PostToolUse + non-blocking Stop hook (no .mcp.json by default)
citeguard install --root /path/to/target-repo --mode observe

# Cleanly reverse all citeguard hooks, .mcp.json entry, and CLAUDE.md block
citeguard install --root /path/to/target-repo --uninstall
```

### 3. Generated Configuration Files

`citeguard install --mode enforce` merges cleanly into existing files without clobbering unrelated hooks or MCP servers:

- **`.claude/settings.json`**:
  ```json
  {
    "hooks": {
      "PostToolUse": [
        {
          "matcher": "Read|Grep|Edit|Write|MultiEdit|NotebookEdit",
          "hooks": [{ "type": "command", "command": "citeguard hook post-read" }]
        }
      ],
      "Stop": [
        {
          "hooks": [{ "type": "command", "command": "citeguard hook stop --enforce" }]
        }
      ]
    }
  }
  ```
- **`.mcp.json`**:
  ```json
  {
    "mcpServers": {
      "citeguard": {
        "type": "stdio",
        "command": "citeguard",
        "args": ["mcp"]
      }
    }
  }
  ```
- **`CLAUDE.md`**: upserts a delimited `<!-- citeguard:begin --> ... <!-- citeguard:end -->` syntax block.

---

## CLI & On-Disk State Reference

### Subcommands

| Command | Description | Key Flags |
| :--- | :--- | :--- |
| `citeguard check` | Verify Markdown (stdin or `--file`) or the last assistant reply in a Claude Code JSONL `--transcript` | `--root`, `--file`, `--transcript`, `--session`, `--latest-session`, `--evidence`, `--enforce-provenance`, `--no-plain-refs`, `--min-quote-chars <N>`, `--record-ledger`, `--json` |
| `citeguard hook post-read` | `PostToolUse` stdin hook capturing `Read`/`Grep` intervals and `Edit`/`Write` mutation markers (strictly fail-open) | `--root` |
| `citeguard hook stop` | `Stop` stdin hook verifying final assistant reply with bounded retries (strictly fail-open) | `--root`, `--observe-only`, `--enforce`, `--enforce-provenance`, `--max-retries <N>` (default `3`) |
| `citeguard mcp` | Run stdio MCP server (`rmcp`) exposing `verify_citations(markdown, enforce_provenance?)` | `--root`, `--enforce-provenance` |
| `citeguard audit` | Scan `.citeguard/decisions.tsv` and evidence JSONL files for 5 deterministic Attention codes | `--root`, `--session`, `--json` |
| `citeguard install` | Idempotently install/uninstall `.claude/settings.json`, `.mcp.json`, and `CLAUDE.md` block | `--root`, `--mode observe\|enforce`, `--bin-path`, `--with-mcp`, `--no-mcp`, `--no-claude-md`, `--uninstall` |
| `citeguard selftest` | Run isolated end-to-end self-test covering hooks, verifier, SHA drift, MCP, fail-open, audit & install | `--json` |

### Project-Local `.citeguard/` Directory

All runtime files are plain text (JSONL / JSON / TSV) and `.gitignore`d:

```text
<project_root>/
└── .citeguard/
    ├── evidence/
    │   └── <sanitized_session_id>.jsonl   # Append-only Read / Grep / Mutate records + SHA-256
    ├── state/
    │   └── <sanitized_session_id>.json    # Per-turn & consecutive Stop-hook retry counters
    └── decisions.tsv                      # ts | session | source | total | passed | codes | outcome | retry
```

---

## Design Trade-Offs & Guardrails

1. **Strict Fail-Open Hook Execution**: Every hook entrypoint runs inside `std::panic::catch_unwind`. Corrupted stdin JSON, unreadable paths, or unexpected runtime errors never block the user's session — hooks exit `0` with empty stdout and append `HOOK_INTERNAL_ERROR` to `decisions.tsv`.
2. **Infinite-Loop-Proof Retry Cap**: Claude Code may append synthetic `user` frames when delivering Stop-hook repair feedback. `citeguard` both filters `isMeta`/`isSidechain`/citeguard-feedback frames in transcript parsing **and** tracks `consecutive_retries` whenever `stop_hook_active == true`, guaranteeing hard termination at `max_retries`.
3. **SHA-Scoped Read Interval Coalescing**: Overlapping/adjacent reads (`[10, 40] ∪ [35, 70] → [10, 70]`) coalesce seamlessly, while stale intervals observed under an older file SHA-256 are ignored once the file is edited and partially re-read.
4. **Line-Numbering Parity with Claude Code `Read`**: `split_lines` strips a leading UTF-8 BOM (`\u{feff}`), normalizes LF and CRLF identically, preserves internal blank lines, and avoids phantom extra lines on EOF trailing newlines.
5. **MCP Latest-Session Fallback**: Because stdio MCP servers do not receive Claude Code's `session_id`, `citeguard mcp` reads the most recently modified `.citeguard/evidence/*.jsonl` file and clearly reports in `layer2_note` when no evidence exists yet (skipping Layer 2 while enforcing Layers 1 & 3).

---

## Two-Phase Live Evaluation Protocol

Per `AGENTS.md` Hard Invariant #5, this README publishes **live Claude Code experimental data only** from [`evals/live/SCORECARD.md`](evals/live/SCORECARD.md) — never offline smoke numbers.

### Pinned Benchmark Setup ([`docs/EXPERIMENT.md`](docs/EXPERIMENT.md))

| # | Repository | Language | Tasks | Pinned Commit ([`evals/live/repos.lock`](evals/live/repos.lock)) |
| :---: | :--- | :---: | :---: | :--- |
| 1 | `ratm-v1.1-final` (local git tag) | Rust (~20k LOC) | 7 | `404148d634cc8f4c76be347489d75f237f4fced2` |
| 2 | `encode/httpx` | Python | 7 | `e347fb5e93b91f7cf63a575f595f33db8d90fe20` |
| 3 | `colinhacks/zod` | TypeScript | 6 | `43ef1883df72bf73116cd49c5f9e5be057a6ced1` |

- **Arms**: **Arm A** (observe-only baseline, 20 tasks × 3 runs = 60 runs) vs **Arm B** (enforced Stop-hook blocking, 60 runs).
- **Go / No-Go Gate after Arm A**:
  - Bad-report rate (`>= 1` blocking citation error) **≥ 10%** → proceed to Arm B and public benchmark release.
  - **< 3%** → stop-loss (real-world failure rate is negligible; conclude as portfolio project).
  - **3%–10%** → expand evaluation suite to 50 tasks before deciding.
- **Current Scorecard Status**: **Pending live run** (requires authenticated `claude` CLI via `claude auth login` or `ANTHROPIC_API_KEY`).

### Running the Live Suite

```bash
claude auth login
evals/live/run.sh --group A --runs 3   # Observe-only baseline -> updates evals/live/SCORECARD.md
evals/live/run.sh --group B --runs 3   # Enforced blocking comparison
```

---

## Development & Repository Layout

### Quality Gate

```bash
make check
```

`make check` runs all five stages in order:
1. `zero-llm-check` (static grep gate across `crates/`)
2. `cargo fmt --all -- --check`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace` (unit tests, `proptest` property tests, architecture invariant & falsification tests, end-to-end hook/MCP stdio tests, and offline smoke fixtures in `evals/corpora/`)
5. `cargo run --quiet --bin citeguard -- selftest --json` (asserts `"verdict": "VERIFIED"`)

### Repository Layout

```text
.
├── AGENTS.md                  # Hard invariants enforced by compiler, tests & CI
├── Cargo.toml                 # Edition 2024 workspace (`unsafe_code = "forbid"`)
├── Makefile                   # make check = zero-llm-check + fmt + clippy + test + selftest
├── LICENSE                    # MIT License
├── .github/workflows/ci.yml   # GitHub Actions CI gate
├── crates/
│   ├── citeguard-core/        # Pure sync library (parse, text, sandbox, evidence, verify, model)
│   └── citeguard/             # Binary (CLI, PostToolUse/Stop hooks, rmcp stdio MCP, ledger, install, selftest)
├── docs/
│   ├── DESIGN.md              # Core kernel, hooks, MCP, retry cap & Attention specification
│   ├── CITATION_SYNTAX.md     # Inline citation & plain-ref grammar + violation codes
│   ├── ARCHITECTURE.md        # Crate DAG, on-disk state schema & architectural guardrails
│   ├── EXPERIMENT.md          # Two-phase live experiment design & 10%/3% gate
│   └── DECISIONS.md           # Architectural Decision Records (ADR-001..ADR-010)
└── evals/
    ├── corpora/               # Legacy small corpora retained strictly for offline CI smoke tests
    └── live/                  # repos.lock, tasks.jsonl (20 tasks), run.sh, score.py, SCORECARD.md
```

---

## License & Historical Archive

- Licensed under the [MIT License](LICENSE).
- The prior single-agent durable SQLite task queue (`ratm` v1.1) is preserved intact at git tag `ratm-v1.1-final` (`404148d634cc8f4c76be347489d75f237f4fced2`). See [`ADR-010`](docs/DECISIONS.md#adr-010-pivot-from-durable-task-queue-ratm-to-deterministic-citation-verifier-citeguard) for the full architectural pivot rationale.
