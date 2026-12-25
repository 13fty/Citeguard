# `citeguard` Design Specification

## 1. Core Design Principles

1. **Pure Functional Verification Core (`citeguard-core`)**
   - Input: `(markdown: &str, evidence: &[EvidenceRecord], sandbox: &WorkspaceSandbox, policy: VerifyPolicy)`.
   - Output: `ValidationVerdict` (zero async runtime, zero network, zero CLI, zero LLM).
   - Both the MCP server (`citeguard mcp`), the Stop hook (`citeguard hook stop`), and the CLI (`citeguard check`) delegate to this exact same kernel.
2. **Verify the Exact Text the User Sees**
   - `citeguard hook stop` extracts the final assistant message directly from Claude Code's `Stop` payload / `transcript_path` JSONL rather than trusting a self-reported tool receipt.
3. **Strict Fail-Open Hook Semantics**
   - Hooks wrap execution in `std::panic::catch_unwind` and return `exit 0` with empty stdout whenever internal parsing, I/O, or runtime errors occur, appending a `HOOK_INTERNAL_ERROR` entry to `.citeguard/decisions.tsv`.
   - `citeguard` bugs must never wedge an active coding session.
4. **Sandboxed Path Confinement**
   - All file lookups resolve inside `$CLAUDE_PROJECT_DIR` (or `--root` / payload `cwd`) via `WorkspaceSandbox`, blocking `../` traversal, NUL bytes, absolute path citations, and symlink escapes outside the repository root.

---

## 2. Subsystem Design

### 2.1 PostToolUse Read & Mutation Evidence (`hook post-read`)

Subscribes to Claude Code `PostToolUse` events matching `Read|Grep|Edit|Write|MultiEdit|NotebookEdit` and appends normalized `EvidenceRecord` JSON lines to `.citeguard/evidence/<session>.jsonl`:

| Tool | Extracted Fields | Recorded Evidence |
| :--- | :--- | :--- |
| `Read` | `tool_response.file.{filePath, startLine, numLines}` (fallback: `tool_input.{file_path, offset=1, limit=2000}`) | Clamped `[start_line, end_line]` + current file `sha256` (`kind: "read"`) |
| `Grep` (`content` mode) | Structured `matches[]` or ripgrep `path:line:` / `path-line-` text lines (supporting hyphenated paths & single-file output) | Coalesced hit line spans + current file `sha256` (`kind: "read"`) |
| `Edit` / `Write` / `MultiEdit` / `NotebookEdit` | `tool_input.file_path` | Mutation marker (`kind: "mutate"`) + post-edit `sha256` |
| `Bash` (`cat`, `sed -n`) | Not parsed in v1 | Layer 2 defaults to **warning-only** in Phase 1 so Bash-based reads do not cause blocking false positives before live empirical measurement |

Files outside the project sandbox (e.g., `/tmp/...` or `~/.claude/...`) are ignored gracefully without failing the hook.

### 2.2 Stop Hook (`hook stop`)

1. Reads Claude Code `Stop` JSON from stdin (`session_id`, `transcript_path`, `cwd`, `last_assistant_message`, `stop_hook_active`).
2. Extracts the final assistant text and active human prompt `turn_key` from `transcript_path` (filtering out `tool_result`, `isMeta`, `isSidechain`, and prior citeguard feedback frames).
3. Parses Markdown; if there are no `[[...]]` citations, malformed tags, or plain references, allows immediately.
4. Loads `.citeguard/evidence/<session>.jsonl` and executes 3-layer verification.
5. Behavior on outcome:
   - **All pass** (or warnings only): resets consecutive retry count, appends `pass`/`warn` row to `decisions.tsv`, outputs empty stdout (Allow).
   - **Observe-only (`--observe-only`)**: appends `warn` row with failure codes to `decisions.tsv`, outputs empty stdout (never blocks).
   - **Enforce (`--enforce`)**: tracks retries in `.citeguard/state/<session>.json` using both `turn_key` and `stop_hook_active` consecutive-block counter (preventing infinite retry loops even if synthetic user UUIDs are inserted during feedback turns).
     - `retry < max_retries` (default `3`): increments retry count, records `block`, emits `{"decision":"block","reason":"..."}` with actionable line-level repair feedback.
     - `retry >= max_retries`: resets consecutive counter, records `release` (triggering `RETRY_CAP_RELEASED` in `audit`), and emits empty stdout (Allow).

### 2.3 Stdio MCP Server (`citeguard mcp`)

Built with the official Rust MCP SDK (`rmcp`, stdio transport) exposing a single deterministic tool:

- `verify_citations(markdown: string, enforce_provenance?: bool)`
  - Resolves Layer-2 provenance from the most recently modified file in `.citeguard/evidence/*.jsonl` (since MCP processes do not receive Claude Code's `session_id`). If no session evidence file exists, Layer 2 is skipped and explicitly noted in `layer2_note`.
  - Records every call to `.citeguard/decisions.tsv` with `source = "mcp"`.
  - Returns JSON `{ passed, session_evidence_used, layer2_note, verdict, repair_feedback }`.

### 2.4 Decision Ledger & Zero-Token `Attention` Audit (`decisions.tsv` + `citeguard audit`)

Every verification event appends a tab-separated row to `.citeguard/decisions.tsv`:

```text
ts	session	source	total	passed	codes	outcome	retry
```

`citeguard audit [--session <ID>] [--json]` scans the ledger and session evidence with zero LLM tokens to flag five deterministic anomalies:

| Attention Code | Trigger Condition |
| :--- | :--- |
| `RETRY_CAP_RELEASED` | Session reached `max_retries` on `Stop` and was released with unresolved citation errors |
| `CITED_UNREAD_FILE` | Session cited at least one file never observed via `Read`/`Grep` |
| `SELF_MUTATED_AFTER_READ` | SHA-256 drift detected after read (annotated when `Edit`/`Write` occurred in the same session) |
| `NO_SELF_CHECK` | Session emitted citations without ever invoking MCP `verify_citations` |
| `HOOK_INTERNAL_ERROR` | A hook encountered an internal error or panic and failed open |

### 2.5 Idempotent Installer (`citeguard install`)

- Updates `.claude/settings.json` (`PostToolUse` + `Stop` hooks), preserving all unrelated user hooks.
- In `--mode enforce` (or `--with-mcp`), registers `mcpServers.citeguard` in `.mcp.json`, preserving all other MCP servers.
- Upserts a delimited `<!-- citeguard:begin --> ... <!-- citeguard:end -->` syntax guidance block in `CLAUDE.md`.
- `citeguard install --uninstall` cleanly reverses all managed entries idempotently.
