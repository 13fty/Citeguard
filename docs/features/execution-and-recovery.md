# Feature Map: Execution Engine, Crash Recovery & Tools

## Sub-features
- Two-phase checkpoint loop across `W1`-`W7` (`crates/ratm-runtime/src/engine.rs`, `crates/ratm-storage/src/execution_ops.rs`).
- Pure deterministic prompt reconstruction (`build_messages`), pinned `<active_research_plan>`, and progressive sliding-window + character-cap compaction (`crates/ratm-runtime/src/context.rs`).
- Path-whitelisted `WorkspaceSandbox` (`crates/ratm-tools/src/sandbox.rs`) and read-only `spawn_blocking` tools (`list_dir`, `search_corpus` with `.gitignore` pruning, `read_file_lines`, `read_pdf_pages` with `(path, mtime_ns, size)` `lopdf` LRU cache in `crates/ratm-tools/src/{corpus_tools,pdf}.rs`).
- Append-only `decision_entries` ledger exported to `decisions.tsv` (`crates/ratm-reporting/src/markdown.rs`).

## How to get to it
- Entrypoints: `ratm demo`, `ratm run`, `ratm export <ID>`, `GET /api/v1/tasks/{id}/trace`, `GET /api/v1/tasks/{id}/export?format=decisions_tsv`.
- Code: `crates/ratm-runtime/src/{engine,context,prompts}.rs`, `crates/ratm-tools/src/*.rs`, `crates/ratm-reporting/src/{bundle,markdown}.rs`.

## Driving it with CLI
```bash
cargo test -p ratm-tools -p ratm-runtime
cargo run --bin ratm -- demo --output-dir ./reports
```

## Gotchas
- `search_corpus` previews do NOT count as Layer-2 read provenance; the agent must invoke `read_file_lines` or `read_pdf_pages`.
- Progressive compaction shrinks `keep_recent_steps` down to `1` and halves tool-result character caps before dropping `keep_recent_steps` to `0`, preventing immediate re-read loops on the latest step.
- Calling `submit_report` alongside read tools in the same turn is rejected with an actionable error so the agent inspects new outputs first.
