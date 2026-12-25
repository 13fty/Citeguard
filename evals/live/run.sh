#!/usr/bin/env bash
set -euo pipefail

# Live evaluation runner for citeguard (Group A observe-only baseline vs Group B enforced blocking).
# Usage:
#   evals/live/run.sh --group A [--runs 3] [--filter ratm_01] [--max-tasks 20]
#   evals/live/run.sh --group B [--runs 3] [--filter ratm_01] [--max-tasks 20]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
RESULTS_DIR="$SCRIPT_DIR/results"
REPOS_DIR="$RESULTS_DIR/repos"
LOCK_FILE="$SCRIPT_DIR/repos.lock"
TASKS_FILE="$SCRIPT_DIR/tasks.jsonl"

GROUP="A"
RUNS=3
FILTER=""
MAX_TASKS=100

while [[ $# -gt 0 ]]; do
  case "$1" in
    --group) GROUP="$2"; shift 2 ;;
    --runs) RUNS="$2"; shift 2 ;;
    --filter) FILTER="$2"; shift 2 ;;
    --max-tasks) MAX_TASKS="$2"; shift 2 ;;
    -h|--help)
      sed -n '3,7p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [[ "$GROUP" != "A" && "$GROUP" != "B" ]]; then
  echo "ERROR: --group must be A or B (got '$GROUP')" >&2
  exit 2
fi

if ! command -v claude >/dev/null 2>&1; then
  echo "ERROR: 'claude' CLI not found on PATH." >&2
  exit 1
fi

if ! claude auth status 2>/dev/null | grep -q '"loggedIn": true' && [[ -z "${ANTHROPIC_API_KEY:-}" ]]; then
  echo "ERROR: Claude Code is not authenticated. Run 'claude auth login' or export ANTHROPIC_API_KEY first." >&2
  exit 1
fi

echo "==> Building release citeguard binary..."
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" --bin citeguard
CITEGUARD_BIN="$ROOT_DIR/target/release/citeguard"

mkdir -p "$REPOS_DIR"

echo "==> Preparing pinned repositories from $LOCK_FILE..."
while IFS=$'\t' read -r repo_id lang source_spec commit_sha; do
  [[ -z "${repo_id:-}" || "$repo_id" == \#* ]] && continue
  repo_dir="$REPOS_DIR/$repo_id"
  if [[ "$source_spec" == local-git-tag:* ]]; then
    tag_name="${source_spec#local-git-tag:}"
    if [[ ! -d "$repo_dir/.git" ]]; then
      git clone --no-checkout "$ROOT_DIR" "$repo_dir" >/dev/null 2>&1
    fi
    git -C "$repo_dir" fetch --tags "$ROOT_DIR" >/dev/null 2>&1 || true
    git -C "$repo_dir" checkout --force "$commit_sha" >/dev/null 2>&1
  else
    if [[ ! -d "$repo_dir/.git" ]]; then
      git clone --depth 1 "$source_spec" "$repo_dir" >/dev/null 2>&1
    fi
    current_sha="$(git -C "$repo_dir" rev-parse HEAD)"
    if [[ "$current_sha" != "$commit_sha" ]]; then
      git -C "$repo_dir" fetch --depth 1 origin "$commit_sha" >/dev/null 2>&1
      git -C "$repo_dir" checkout --force "$commit_sha" >/dev/null 2>&1
    fi
  fi
  echo "    [$repo_id] pinned at $(git -C "$repo_dir" rev-parse --short HEAD)"
done < "$LOCK_FILE"

CITATION_PROMPT='When reporting findings in your final answer, back every concrete code claim with at least one inline verbatim citation using the exact syntax:
[[relative/path.ext#L<start>-L<end> | "exact verbatim excerpt (>= 15 chars)"]]
Rules:
- Use workspace-relative paths (e.g. src/foo.rs, not absolute paths).
- Line numbers are 1-indexed matching Read output (#L42 or #L40-L52).
- Quotes must be verbatim contiguous text from those lines; escape internal " as \"; never stitch non-adjacent lines with "...".'

OUT_DIR="$RESULTS_DIR/group_${GROUP}"
mkdir -p "$OUT_DIR"

INSTALL_MODE="observe"
if [[ "$GROUP" == "B" ]]; then
  INSTALL_MODE="enforce"
fi

echo "==> Running Group $GROUP (mode=$INSTALL_MODE, runs=$RUNS)..."

task_idx=0
while IFS= read -r task_line; do
  [[ -z "$task_line" ]] && continue
  task_id="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task_id"])' "$task_line")"
  repo_id="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["repo_id"])' "$task_line")"
  prompt="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["prompt"])' "$task_line")"

  if [[ -n "$FILTER" && "$task_id" != *"$FILTER"* && "$repo_id" != *"$FILTER"* ]]; then
    continue
  fi

  task_idx=$((task_idx + 1))
  if (( task_idx > MAX_TASKS )); then
    break
  fi

  repo_dir="$REPOS_DIR/$repo_id"

  for run_num in $(seq 1 "$RUNS"); do
    run_key="${task_id}__r${run_num}"
    run_dir="$OUT_DIR/$run_key"
    mkdir -p "$run_dir"

    # Clean runtime .citeguard state & install exact arm configuration
    rm -rf "$repo_dir/.citeguard" "$repo_dir/.claude/settings.json" "$repo_dir/.mcp.json"
    "$CITEGUARD_BIN" install \
      --root "$repo_dir" \
      --mode "$INSTALL_MODE" \
      --bin-path "$CITEGUARD_BIN" \
      --no-claude-md >/dev/null

    echo "  -> [Group $GROUP] $run_key (repo=$repo_id)..."
    start_ts="$(python3 -c 'import time; print(f"{time.time():.3f}")')"

    set +e
    (
      cd "$repo_dir"
      CLAUDE_PROJECT_DIR="$repo_dir" claude -p "$prompt" \
        --append-system-prompt "$CITATION_PROMPT" \
        --allowedTools "Read,Grep,Glob,LS" \
        --output-format json \
        > "$run_dir/claude_output.json" \
        2> "$run_dir/claude_stderr.log"
    )
    claude_rc=$?
    set -e

    end_ts="$(python3 -c 'import time; print(f"{time.time():.3f}")')"
    elapsed="$(python3 -c "print(f'{float($end_ts) - float($start_ts):.3f}')")"

    # Archive .citeguard evidence & ledger produced during the run
    if [[ -d "$repo_dir/.citeguard" ]]; then
      cp -R "$repo_dir/.citeguard" "$run_dir/citeguard_state"
    fi

    # Extract final text and session_id from claude JSON output and run deterministic citeguard check
    python3 - "$run_dir/claude_output.json" "$run_dir/final_reply.md" "$run_dir/meta.json" \
      "$task_id" "$repo_id" "$GROUP" "$run_num" "$elapsed" "$claude_rc" <<'PYEOF'
import json, sys
out_path, md_path, meta_path, task_id, repo_id, group, run_num, elapsed, rc = sys.argv[1:]
session_id = ""
result_text = ""
num_turns = None
usage = {}
cost_usd = None
try:
    with open(out_path, "r", encoding="utf-8") as f:
        data = json.load(f)
    if isinstance(data, dict):
        session_id = str(data.get("session_id") or "")
        result_text = str(data.get("result") or "")
        num_turns = data.get("num_turns")
        usage = data.get("usage") or {}
        cost_usd = data.get("total_cost_usd")
except Exception:
    pass

with open(md_path, "w", encoding="utf-8") as f:
    f.write(result_text)

with open(meta_path, "w", encoding="utf-8") as f:
    json.dump({
        "task_id": task_id,
        "repo_id": repo_id,
        "group": group,
        "run": int(run_num),
        "session_id": session_id,
        "elapsed_seconds": float(elapsed),
        "claude_exit_code": int(rc),
        "num_turns": num_turns,
        "usage": usage,
        "total_cost_usd": cost_usd,
    }, f, indent=2)
PYEOF

    session_id="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("session_id",""))' "$run_dir/meta.json")"
    check_args=(check --root "$repo_dir" --file "$run_dir/final_reply.md" --json)
    if [[ -n "$session_id" && -f "$run_dir/citeguard_state/evidence/${session_id}.jsonl" ]]; then
      check_args+=(--evidence "$run_dir/citeguard_state/evidence/${session_id}.jsonl")
    else
      check_args+=(--latest-session)
    fi

    set +e
    "$CITEGUARD_BIN" "${check_args[@]}" > "$run_dir/verdict.json" 2> "$run_dir/check_stderr.log"
    set -e

    # Restore clean repo state after each run
    "$CITEGUARD_BIN" install --root "$repo_dir" --uninstall --no-claude-md >/dev/null || true
    rm -rf "$repo_dir/.citeguard"
  done
done < "$TASKS_FILE"

echo "==> Scoring results into $SCRIPT_DIR/SCORECARD.md..."
python3 "$SCRIPT_DIR/score.py" --results-dir "$RESULTS_DIR" --output "$SCRIPT_DIR/SCORECARD.md"
echo "==> Done. See $SCRIPT_DIR/SCORECARD.md"
