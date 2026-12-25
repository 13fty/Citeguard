# RATM Web Observability Timeline (Phase 3 — `Should`)

To keep Phases 1–2 focused on backend correctness (SQLite `BEGIN IMMEDIATE` fencing, `W1`–`W7` crash recovery, context folding, and 3-layer Citation Integrity), the TypeScript frontend is intentionally scoped as a **focused, read-only event timeline & citation inspector** scheduled for **Phase 3 (Week 11)**.

## Planned Scope (`React + Vite + TypeScript`)
- **Read-Only Task Overview**: Inspect task lifecycle status, `lease_epoch`, `attempt_count`, `resume_count`, token consumption, and validation retries.
- **Live SSE Audit Stream**: Subscribe to `GET /api/v1/tasks/{task_id}/events` using `audit_events.id` as `Last-Event-ID` cursor for lossless reconnects.
- **Citation Integrity Inspector**: Click any `CitationAnchor` in `final_output_json` to inspect its coalesced read-evidence provenance (`step_seq`, `file_sha256`) alongside the verified source lines.

Task submission, worker control, and benchmark execution remain CLI/API-driven (`ratm submit`, `ratm cancel`, `ratm worker`, `ratm eval`) to avoid CRUD bloat.
