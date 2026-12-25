# `citeguard` Live Experiment Scorecard

> This file is the **sole** authorized source for empirical metrics published in `README.md`.

## Status: PENDING LIVE RUN

No live `claude -p` runs have been executed yet (Claude Code CLI is not currently signed in on this machine).

### Pinned Experimental Setup
- **Repositories** ([`repos.lock`](repos.lock)):
  1. `ratm-v1.1-final` (Rust) @ `404148d634cc8f4c76be347489d75f237f4fced2` — 7 tasks
  2. `encode/httpx` (Python) @ `e347fb5e93b91f7cf63a575f595f33db8d90fe20` — 7 tasks
  3. `colinhacks/zod` (TypeScript) @ `43ef1883df72bf73116cd49c5f9e5be057a6ced1` — 6 tasks
- **Total**: 20 tasks × 3 runs = 60 runs per arm ([`tasks.jsonl`](tasks.jsonl)).
- **Decision Gate**:
  - Arm A bad-report rate **≥ 10%** → Proceed to Arm B enforcement & public release.
  - Arm A bad-report rate **< 3%** → Stop-loss (wrap up as portfolio project).
  - **3%–10%** → Expand corpus to 50 tasks before deciding.

### How to Execute
```bash
# 1. Authenticate Claude Code CLI
claude auth login

# 2. Run Phase 1 Arm A (observe-only baseline)
evals/live/run.sh --group A --runs 3

# 3. After inspecting Arm A gate decision, run Phase 2 Arm B (Stop-hook enforcement)
evals/live/run.sh --group B --runs 3
```
