# `citeguard` Architecture

## 1. Crate Layering DAG

`citeguard` splits cleanly into two crates in a single Cargo Edition 2024 workspace (`unsafe_code = "forbid"`):

```mermaid
flowchart TD
    BIN["citeguard (binary)<br/>clap, rmcp, tokio, chrono, regex<br/>CLI · PostToolUse/Stop Hooks · Stdio MCP · Ledger · Installer"]
    CORE["citeguard-core (pure sync library)<br/>serde, serde_json, regex, sha2, hex, unicode-normalization, thiserror<br/>parse · text · sandbox · evidence · verify · model"]
    BIN --> CORE
```

### Compile-Time & Automated Architectural Guardrails
Enforced on every `cargo test` by [`crates/citeguard/tests/architecture_invariants.rs`](../crates/citeguard/tests/architecture_invariants.rs):

1. **Transitive Layer Isolation**: Uses `cargo_metadata` to walk the entire transitive normal dependency closure of `citeguard-core` and asserts none of `tokio`, `rmcp`, `reqwest`, `clap`, `axum`, `hyper`, `async-std`, `smol`, or `rusqlite` appear (with synthetic falsification test).
2. **Zero-LLM Static Guard**: Scans all Rust sources under `crates/` and `Cargo.toml` normal dependencies to guarantee zero LLM SDKs, HTTP clients, or provider API endpoints (with synthetic falsification test).
3. **Line-Number Parity Fixture Guard**: Reads binary fixture files (`lines_crlf.txt`, `lines_no_trailing_nl.txt`, `lines_utf8_bom.txt`) to guarantee `split_lines` never drifts from Claude Code `Read`.

---

## 2. On-Disk Runtime State (`.citeguard/`)

All runtime state is project-local, plain text (JSONL / JSON / TSV), and `.gitignore`d:

```text
<project_root>/
└── .citeguard/
    ├── evidence/
    │   └── <sanitized_session_id>.jsonl   # Append-only Read/Grep/Edit EvidenceRecords
    ├── state/
    │   └── <sanitized_session_id>.json    # Per-turn & consecutive Stop-hook retry counts
    └── decisions.tsv                      # Append-only verification & hook audit ledger
```

---

## 3. Verification Data Flow

1. **Evidence Capture (`PostToolUse`)**: Claude Code executes `Read`, `Grep`, or `Edit`/`Write` and pipes tool metadata JSON to `citeguard hook post-read`. `post_read` canonicalizes paths inside `WorkspaceSandbox`, hashes the file with SHA-256, clamps line intervals against `split_lines`, and appends JSONL records.
2. **Optional Self-Check (`MCP`)**: Before replying, the agent may call `verify_citations(markdown)` over stdio MCP (`citeguard mcp`). The MCP server loads the most recently modified `.citeguard/evidence/*.jsonl` file, runs `CitationVerifier`, logs a `source=mcp` row to `decisions.tsv`, and returns structured violations + repair hints.
3. **Final Gate (`Stop`)**: When the agent finishes, Claude Code pipes `Stop` JSON to `citeguard hook stop`. The hook extracts the final assistant message from `last_assistant_message` or `transcript_path`, loads `.citeguard/evidence/<session>.jsonl`, runs `CitationVerifier`, appends a `source=stop` row to `decisions.tsv`, and either allows (`exit 0`, empty stdout) or blocks (`{"decision":"block","reason":...}`) up to `max_retries`.
4. **Post-Hoc Audit (`citeguard audit`)**: Reads `decisions.tsv` and evidence JSONL files offline to emit zero-token `AttentionItem` diagnostics.
