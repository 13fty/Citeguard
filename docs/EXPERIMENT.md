# Live Experiment Protocol (`evals/live/`)

## 1. Objective

Measure real-world citation failure rates of coding agents (`claude -p`) on pinned real repositories **before** shipping enforcement claims, and empirically decide whether Layer-2 provenance and Phase-2 enforcement justify continued investment.

> **Publishing Rule**: Only real live measurements recorded in [`evals/live/SCORECARD.md`](../evals/live/SCORECARD.md) may be cited in `README.md`. Offline smoke fixtures under `evals/corpora/` are strictly for CI regression tests.

---

## 2. Pinned Evaluation Suite

Defined in [`evals/live/repos.lock`](../evals/live/repos.lock) and [`evals/live/tasks.jsonl`](../evals/live/tasks.jsonl):

| # | Repository | Language | Tasks | Pinned Commit |
| :---: | :--- | :---: | :---: | :--- |
| 1 | `ratm-v1.1-final` (local git tag snapshot) | Rust (~20k LOC) | 7 | `404148d634cc8f4c76be347489d75f237f4fced2` |
| 2 | `encode/httpx` | Python | 7 | `e347fb5e93b91f7cf63a575f595f33db8d90fe20` |
| 3 | `colinhacks/zod` | TypeScript | 6 | `43ef1883df72bf73116cd49c5f9e5be057a6ced1` |

- **Total tasks**: 20 code-audit / invariant-location / module-interaction questions.
- **Repetitions**: 3 independent runs per task → **60 live runs per arm**.
- **Prompting**: `claude -p "<task>" --append-system-prompt "<citation syntax guide>" --output-format json`.

---

## 3. Two-Phase Arms

### Arm A — Observe-Only Baseline (Phase 1)
- Installs `citeguard install --mode observe` (`PostToolUse` evidence capture + observe-only `Stop` hook, no MCP, no blocking).
- Runs all 60 tasks without interfering with the agent's output.
- Post-processes every final reply with `citeguard check --root <repo> --transcript <transcript> --session <session_id> --json`.
- Layer 2 (`UNREAD_FILE` / `UNREAD_LINE_SPAN`) is recorded as **warning-only** so Bash-based file reads can be audited separately.

### Arm B — Enforced Blocking (Phase 2)
- Installs `citeguard install --mode enforce` (`PostToolUse` + blocking `Stop` hook with `max_retries=3` + `.mcp.json`).
- Runs the same 60 tasks and measures residual bad citations, extra turns, token overhead, and latency delta vs Arm A.

---

## 4. Metrics & Go / No-Go Gate

Computed automatically by [`evals/live/score.py`](../evals/live/score.py) into `evals/live/SCORECARD.md`:

1. **Per-citation failure rate** broken down by `ViolationCode` (`SYNTAX_INVALID`, `QUOTE_TOO_SHORT`, `SOURCE_FILE_MISSING`, `SOURCE_FILE_MUTATED_SINCE_READ`, `LINE_RANGE_OUT_OF_BOUNDS`, `ELLIPSIS_STITCHING_FORBIDDEN`, `QUOTE_NOT_FOUND_IN_SPAN`, plus Layer-2 warning rates).
2. **Bad-report rate**: percentage of reports with `>= 1` blocking citation error.
3. **Arm B residual failure rate** and `RETRY_CAP_RELEASED` rate.
4. **Overhead**: median / p90 extra turns, input/output tokens, and wall-clock seconds.
5. **Layer-2 False-Positive Audit**: manual audit of 30 randomly sampled Layer-2 warnings (e.g., agent read file via `Bash` `cat`/`sed` instead of `Read`/`Grep`) to decide whether to promote Layer 2 from warning to blocking.

### Decision Threshold (after Arm A)
- **Bad-report rate ≥ 10%**: **PROCEED** to full Arm B evaluation and public release.
- **Bad-report rate < 3%**: **STOP-LOSS** — real-world citation drift is negligible on these workloads; conclude as a clean portfolio project.
- **3% ≤ Bad-report rate < 10%**: **EXPAND** corpus to 50 tasks before deciding.
