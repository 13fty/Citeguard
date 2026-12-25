# Feature Map: Dual-Track Evaluation, Doctor CLI & Guardrails

## Sub-features
- Track A chaos gate (`TrackAChaosRunner`): deterministic zero-token sweep of W1-W7 crash windows plus prompt-injection sandbox/citation trap (`crates/ratm-eval/src/chaos.rs`).
- Track B benchmark & ablation (`TrackBBenchmarkRunner`): pinned corpora (`evals/corpora/corpus_01..03`), `mock | live | record | replay` modes (`CassetteLlmProvider`), `--runs N` median + min-max spread, and optional `--critic-ablation` (`crates/ratm-eval/src/benchmark.rs`).
- Project Control CLI (`ratm doctor [--e2e] [--json]` in `crates/ratm-cli/src/doctor.rs`) emitting `VERIFIED | NOT_VERIFIED | INCONCLUSIVE` JSON after live loopback Axum + Worker + REST + SSE + offline verify proof.
- Inverted Trust Pyramid CI gates: Cargo DAG layering, `fence.rs`-only `UPDATE tasks`, migration roundtrip (`crates/ratm-cli/tests/architecture_invariants.rs`), and `proptest` stateful lease model + mutation falsification (`crates/ratm-storage/src/formal_tests.rs`).

## How to get to it
- Entrypoints: `ratm eval --suite chaos`, `ratm eval --suite benchmark --ablation`, `ratm doctor --e2e --json`, `make check`.
- Code: `crates/ratm-eval/src/{chaos,benchmark,demo}.rs`, `crates/ratm-cli/src/doctor.rs`, `crates/ratm-cli/tests/`, `crates/ratm-storage/src/formal_tests.rs`.

## Driving it with CLI
```bash
cargo run --bin ratm -- doctor --e2e --json
cargo run --bin ratm -- eval --suite chaos
cargo run --bin ratm -- eval --suite benchmark --ablation --critic-ablation --runs 3
make check
```

## Gotchas
- Track B scorecards explicitly stamp `evidence_grade` (`mock-scripted`, `cassette-replay`, or `live-measured`); never present `mock-scripted` runs as live LLM benchmarks.
- Recording real cassettes requires setting `RATM_LLM_PROVIDER=openai_compat` + `RATM_OPENAI_API_KEY` and running `cargo run --bin ratm -- eval --suite benchmark --mode record --cassette-dir evals/cassettes`.
- Every architectural guardrail and formal stateful check includes a falsification test proving it catches real mutations.
