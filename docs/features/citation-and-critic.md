# Feature Map: 3-Layer Citation Verifier & Layer-4 Adversarial Critic

## Sub-features
- Layer 1-3 deterministic verification on `submit_report` (`crates/ratm-verification/src/verifier.rs`): strict schema validation, coalesced read-interval inclusion (`cited_span ⊆ union(read_spans)`), SHA-256 drift detection, and Unicode NFC normalized verbatim matching (`>= 15` chars, no `...` stitching).
- Layer-4 Cross-Model Adversarial Critic (`crates/ratm-verification/src/critic.rs`): fresh read-only interrogation loop using independent `RATM_CRITIC_*` provider; every `CriticIssue` is verified against the critic's own read spans and disk text (unverified paper-only nitpicks are discarded).
- Zero-token deterministic `Attention` scanner flagging crash recoveries, W2 uncertain calls, self-repair retries, unresolved plan sub-questions, context compactions, and same-model critic overlap.
- Standalone offline re-verification (`ratm verify-report`) and post-hoc interrogation (`ratm audit`).

## How to get to it
- Entrypoints: `ratm run --critic`, `ratm verify-report <PATH|ID>`, `ratm audit <PATH|ID> [--deterministic-only]`, `POST /api/v1/tasks/{id}/audit`.
- Code: `crates/ratm-verification/src/{verifier,critic}.rs`, `crates/ratm-reporting/src/bundle.rs`.

## Driving it with CLI
```bash
cargo test -p ratm-verification
cargo run --bin ratm -- audit ./reports/<TASK_ID> --deterministic-only
```

## Gotchas
- `CitationIntegrityVerifier` guarantees citation provenance and verbatim disk text, NOT semantic entailment; enable `--critic` or run `ratm audit` with a distinct model family when semantic adversarial review is required.
- If `critic_model == author_model`, `CriticVerdict.same_model_warning` is set and surfaced in `Attention`.
- `ratm-verification` depends strictly on `ratm-domain` and `ratm-tools` only (enforced by Cargo DAG and `crates/ratm-cli/tests/architecture_invariants.rs`).
