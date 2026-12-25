# Feature Map: Rust Desktop App & Real-Time Agent Live Monitor

## Sub-features
- **3-Layer Real-Time Sensing (`crates/ratm-watch/`)**:
  - **Layer 1 (Zero-config OS FS Watcher + Line Diff)**: Debounced (`120ms`) `notify` (`FSEvents` on macOS, `inotify` on Linux) + ephemeral in-memory baseline snapshot + `similar` line-level Myers/Patience diffing handling creates, edits, atomic temp-file renames, and deletes down to exact line spans.
  - **Layer 2 (Active Agent Process Radar)**: Safe zero-`unsafe` periodic scan (`ps` + targeted `lsof -a -p <pids> -d cwd`) attributing edits to active coding agents (`Claude Code`, `OpenAI Codex`, `Cursor`, `Aider`, `Windsurf`, `Antigravity`, `Gemini CLI`, `RATM CLI`, etc.).
  - **Layer 3 (External Hook Ingest + Live RATM Streaming)**: `POST /api/v1/watch/activity` supporting both canonical JSON and raw Claude Code `PreToolUse`/`PostToolUse` stdin JSON; `ratm-runtime` `EngineConfig.tool_activity_hook` streams RATM's own `read_file_lines` / `search_corpus` / `list_dir` calls live into the same Spotlight Viewport.
- **Safety Guardrails & Intervention**:
  - Strictly read-only during passive watching, respecting `.gitignore` and excluding noisy build/temp artifacts (`target/`, `node_modules/`, `.git/`, `.DS_Store`, `*.tmp`, `*-wal`).
  - Real-time sensitive-file & deletion alerts (`.env*`, `*.key`/`*.pem`, `Cargo.toml`, `package.json`, `.github/workflows/*`, file deletions).
  - Explicit manual one-click revert (`before_event` or `session_baseline`) with live disk SHA-256 `409 Conflict` protection and FSEvents self-write echo suppression.
- **Tauri v2 Native Desktop Shell (`desktop/src-tauri/`) & Upgraded Studio UI (`web/src/components/watch/`)**:
  - Native macOS folder picker (`tauri-plugin-dialog`) & Finder drag-and-drop (`WindowEvent::DragDrop`).
  - Auto-provisioned per-session random Bearer token + loopback embedded `ratm-api` + worker (defaults to `127.0.0.1:18420`, falls back to ephemeral port) with strict desktop-only loopback CORS.
  - 3-pane "Computer Use" Studio: File Tree Heatmap + Auto-Follow Spotlight Code/Diff Viewport with floating Agent Cursor + Chronological DVR Timeline Replay, plus top-bar switching to the full RATM Research & Audit Console.

## How to get to it
- Dev launch (macOS): `make desktop-setup && make desktop-dev`
- Native `.app` bundle build: `make desktop-build` (outputs `desktop/src-tauri/target/release/bundle/macos/RATM Desktop.app`)
- Code: `crates/ratm-watch/src/`, `crates/ratm-api/src/lib.rs` (`/api/v1/watch/*`), `web/src/components/watch/`, `desktop/src-tauri/src/main.rs`.

## Driving it with CLI
```bash
cargo test -p ratm-watch
cargo test -p ratm-cli --test watch_api_and_streaming
make desktop-check
make desktop-build
```

## Gotchas
- `desktop/src-tauri` is intentionally listed in root `Cargo.toml` `[workspace].exclude` so Linux CI (`ubuntu-latest`) runs `make check` cleanly without requiring WebKitGTK system libraries, while all core watch/diff/revert/SSE code lives in root workspace crates (`ratm-watch`, `ratm-api`).
- Watch sessions are single-folder and ephemeral in memory (capped at 500 events / 64 MiB snapshots) with zero changes to `ratm.db` migrations.
- Non-desktop `ratm serve` strictly enforces `RATM_ALLOWED_WORKSPACE_ROOTS` on `POST /api/v1/watch/start`; desktop mode (`desktop_mode = true`) dynamically trusts only the folder explicitly opened/dropped by the local user.
