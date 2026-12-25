# AGENTS.md — `citeguard`

Deterministic, zero-LLM, millisecond-latency 3-layer citation integrity verifier, Claude Code lifecycle hooks (`PostToolUse` + `Stop`), stdio MCP server (`rmcp`), and zero-token `Attention` ledger built in Rust (Edition 2024, `unsafe_code = "forbid"`).

## Hard Invariants (Enforced by Compiler, Tests & CI — Do Not Bypass)

1. **Strict Layering (`crates/citeguard/tests/architecture_invariants.rs`)**: `citeguard-core` is a pure synchronous library and MUST NOT depend (directly or transitively) on `tokio`, `rmcp`, `reqwest`, `clap`, or any async/network/CLI crate. Verified via `cargo_metadata`.
2. **Zero LLM Calls**: No LLM provider endpoints, SDKs, or HTTP client crates (`reqwest`, `openai`, `anthropic`, etc.) may exist anywhere in `crates/`. Enforced by `architecture_invariants.rs` and the CI grep check.
3. **Fail-Open Hooks**: All hook entrypoints (`citeguard hook post-read`, `citeguard hook stop`) MUST catch internal errors and panics, allow the user session to continue (`exit 0`, empty stdout), and record `HOOK_INTERNAL_ERROR` into `.citeguard/decisions.tsv`. Covered by `tests/e2e_hooks.rs`.
4. **Claude Code `Read` Line-Number Parity**: `citeguard_core::split_lines` MUST match Claude Code's 1-indexed `Read` numbering across LF, CRLF, missing trailing newline, and UTF-8 BOM inputs. Locked by binary fixtures under `crates/citeguard/tests/fixtures/claude_code/`.
5. **Prove It Works & Live-Only Benchmarks**: Never ship on "compiles". Run `make check` and `cargo run --bin citeguard -- selftest --json` (`verdict == "VERIFIED"`). Any empirical failure/catch metrics published in `README.md` MUST come strictly from `evals/live/SCORECARD.md` (never offline smoke fixtures).

## Verification Commands

- Full quality gate: `make check` (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, zero-LLM grep gate, `cargo test --workspace`, `citeguard selftest --json`)
- Deterministic E2E self-test: `cargo run --bin citeguard -- selftest --json`
- Live evaluation harness: `evals/live/run.sh --group A` (observe-only baseline) and `evals/live/run.sh --group B` (enforced blocking)

## Documentation Index

- [docs/DESIGN.md](docs/DESIGN.md) — Core kernel, hooks, MCP, retry cap, ledger & Attention spec
- [docs/CITATION_SYNTAX.md](docs/CITATION_SYNTAX.md) — Inline `[[path#Lstart-Lend | "quote"]]` & plain-ref rules
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Crate DAG, data flow, and architectural guardrails
- [docs/EXPERIMENT.md](docs/EXPERIMENT.md) — Two-phase live evaluation protocol and 10%/3% go/no-go gate
- [docs/DECISIONS.md](docs/DECISIONS.md) — Architectural Decision Records (including ADR-010 pivot from `ratm`)
