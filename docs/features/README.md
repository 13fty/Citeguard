# RATM Behavioral Feature Maps

Compact, behavior-oriented maps for humans and coding agents. Read only the map matching the subsystem you touch to keep context minimal.

## Top-Down Regression Order

1. [queue-and-fencing.md](queue-and-fencing.md) — SQLite WAL, `BEGIN IMMEDIATE`, FIFO index, `lease_epoch` fencing, idempotency, reaping, cooperative cancel.
2. [execution-and-recovery.md](execution-and-recovery.md) — W1-W7 two-phase checkpoints, progressive context folding, `update_plan`, `os.walk` + PDF cache, `decisions.tsv`.
3. [citation-and-critic.md](citation-and-critic.md) — Layer 1-3 Citation Integrity, Layer-4 Cross-Model Adversarial Critic, unverified nitpick filter, `ratm audit`.
4. [api-sse-web.md](api-sse-web.md) — FastAPI Bearer auth, REST + SSE `/events`, `/source`, `/audit`, `/statechart`, modular React console (`web/`).
5. [eval-and-doctor.md](eval-and-doctor.md) — Track A W1-W7 chaos suite, Track B multi-mode/multi-run ablation, `ratm doctor --e2e --json`, AST & Hypothesis gates.
6. [desktop-live-monitor.md](desktop-live-monitor.md) — Tauri v2 macOS desktop app, 3-layer real-time agent folder monitor (`ratm-watch`), Spotlight viewport, DVR replay, Hook ingest, and SHA-256 guarded revert.
