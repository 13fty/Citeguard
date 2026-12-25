# Smoke-Test Corpora Fixtures

Legacy small code corpora retained from `ratm-v1.1-final` strictly for **deterministic offline smoke tests** (`evals/corpora/gold_tasks.jsonl`, executed by `cargo test --test e2e_hooks`).

- `corpus_01_mini_service/`: Small Python service files with SQL interpolation and hardcoded token defects.
- `corpus_02_mixed_docs_pdf/`: Gateway config + Markdown ADR (`SECURITY_GATEWAY_SPEC.pdf` is ignored in v1 because `citeguard` v1 is text/code-only).
- `corpus_03_pinned_oss/`: Async TTL cache and retry dispatcher Python files.

> **Note**: Numbers from these offline smoke fixtures are **never** published in `README.md`. All published empirical measurements must come strictly from live Claude Code runs in `evals/live/SCORECARD.md`.
