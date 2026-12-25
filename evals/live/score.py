#!/usr/bin/env python3
"""Aggregate live Claude Code Group A / Group B runs into evals/live/SCORECARD.md."""

from __future__ import annotations

import argparse
import json
import random
import statistics
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


def load_group_runs(group_dir: Path) -> list[dict[str, Any]]:
    runs: list[dict[str, Any]] = []
    if not group_dir.is_dir():
        return runs
    for run_dir in sorted(p for p in group_dir.iterdir() if p.is_dir()):
        meta_path = run_dir / "meta.json"
        verdict_path = run_dir / "verdict.json"
        if not meta_path.is_file() or not verdict_path.is_file():
            continue
        try:
            meta = json.loads(meta_path.read_text(encoding="utf-8"))
            verdict = json.loads(verdict_path.read_text(encoding="utf-8"))
        except Exception:
            continue
        ledger_path = run_dir / "citeguard_state" / "decisions.tsv"
        ledger_rows = []
        if ledger_path.is_file():
            for idx, line in enumerate(ledger_path.read_text(encoding="utf-8").splitlines()):
                if idx == 0 and line.startswith("ts\t"):
                    continue
                cols = line.split("\t")
                if len(cols) >= 8:
                    ledger_rows.append(
                        {
                            "source": cols[2],
                            "outcome": cols[6],
                            "retry": int(cols[7]) if cols[7].isdigit() else 0,
                        }
                    )
        runs.append({"run_dir": run_dir.name, "meta": meta, "verdict": verdict, "ledger": ledger_rows})
    return runs


def summarize_arm(runs: list[dict[str, Any]]) -> dict[str, Any]:
    total_runs = len(runs)
    total_citations = 0
    total_malformed = 0
    total_passed_citations = 0
    reports_with_citations = 0
    bad_reports = 0
    error_codes: Counter[str] = Counter()
    warning_codes: Counter[str] = Counter()
    layer2_warnings: list[dict[str, Any]] = []
    latencies: list[float] = []
    turns: list[int] = []
    input_tokens: list[int] = []
    output_tokens: list[int] = []
    retry_cap_releases = 0
    stop_blocks = 0

    for item in runs:
        meta = item["meta"]
        v = item["verdict"]
        c_total = int(v.get("total_citations", 0))
        c_mal = int(v.get("malformed_citations", 0))
        c_pass = int(v.get("passed_citations", 0))
        total_citations += c_total
        total_malformed += c_mal
        total_passed_citations += c_pass
        if (c_total + c_mal) > 0:
            reports_with_citations += 1

        violations = v.get("violations") or []
        has_error = False
        for vio in violations:
            sev = vio.get("severity", "")
            code = vio.get("code", "UNKNOWN")
            if sev == "error":
                has_error = True
                error_codes[code] += 1
            else:
                warning_codes[code] += 1
                if vio.get("layer") == "provenance":
                    layer2_warnings.append(
                        {
                            "run": item["run_dir"],
                            "code": code,
                            "source_path": vio.get("source_path"),
                            "message": vio.get("message"),
                        }
                    )
        if has_error:
            bad_reports += 1

        if isinstance(meta.get("elapsed_seconds"), (int, float)):
            latencies.append(float(meta["elapsed_seconds"]))
        if isinstance(meta.get("num_turns"), int):
            turns.append(int(meta["num_turns"]))
        usage = meta.get("usage") or {}
        if isinstance(usage.get("input_tokens"), int):
            input_tokens.append(int(usage["input_tokens"]))
        if isinstance(usage.get("output_tokens"), int):
            output_tokens.append(int(usage["output_tokens"]))

        for row in item["ledger"]:
            if row["source"] == "stop" and row["outcome"] == "block":
                stop_blocks += 1
            if row["source"] == "stop" and row["outcome"] == "release":
                retry_cap_releases += 1

    denom_citations = total_citations + total_malformed
    citation_fail_rate = (
        100.0 * (denom_citations - total_passed_citations) / denom_citations if denom_citations else 0.0
    )
    bad_report_rate = 100.0 * bad_reports / total_runs if total_runs else 0.0

    return {
        "total_runs": total_runs,
        "reports_with_citations": reports_with_citations,
        "total_citations": denom_citations,
        "passed_citations": total_passed_citations,
        "citation_fail_rate": citation_fail_rate,
        "bad_reports": bad_reports,
        "bad_report_rate": bad_report_rate,
        "error_codes": error_codes,
        "warning_codes": warning_codes,
        "layer2_warnings": layer2_warnings,
        "median_latency_s": statistics.median(latencies) if latencies else 0.0,
        "median_turns": statistics.median(turns) if turns else 0.0,
        "median_input_tokens": statistics.median(input_tokens) if input_tokens else 0.0,
        "median_output_tokens": statistics.median(output_tokens) if output_tokens else 0.0,
        "stop_blocks": stop_blocks,
        "retry_cap_releases": retry_cap_releases,
    }


def gate_decision(bad_report_rate_pct: float) -> str:
    if bad_report_rate_pct >= 10.0:
        return "PROCEED TO PHASE 2 (>= 10% bad-report rate)"
    if bad_report_rate_pct < 3.0:
        return "STOP-LOSS (< 3% bad-report rate — wrap up as portfolio project)"
    return "EXPAND SAMPLE TO 50 TASKS (3% <= bad-report rate < 10%)"


def render_scorecard(results_dir: Path) -> str:
    runs_a = load_group_runs(results_dir / "group_A")
    runs_b = load_group_runs(results_dir / "group_B")
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    lines = [
        "# `citeguard` Live Experiment Scorecard",
        "",
        f"> Generated at `{now}` from `evals/live/results/`. This file is the **sole** authorized source for empirical metrics published in `README.md`.",
        "",
    ]

    if not runs_a and not runs_b:
        lines.extend(
            [
                "## Status: PENDING LIVE RUN",
                "",
                "No live `claude -p` runs have been recorded yet.",
                "",
                "### How to Execute",
                "```bash",
                "# 1. Authenticate Claude Code CLI",
                "claude auth login",
                "",
                "# 2. Run Phase 1 Arm A (observe-only baseline: 20 tasks x 3 runs = 60 runs)",
                "evals/live/run.sh --group A --runs 3",
                "",
                "# 3. If Arm A bad-report rate >= 10%, run Phase 2 Arm B (Stop-hook enforcement)",
                "evals/live/run.sh --group B --runs 3",
                "```",
                "",
            ]
        )
        return "\n".join(lines)

    sum_a = summarize_arm(runs_a) if runs_a else None
    sum_b = summarize_arm(runs_b) if runs_b else None

    lines.extend(
        [
            "## Summary Comparison",
            "",
            "| Arm | Runs | Reports w/ Citations | Total Citations | Per-Citation Fail Rate | Bad-Report Rate (>=1 Error) | Stop Blocks | Retry-Cap Releases | Median Turns | Median Latency (s) |",
            "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |",
        ]
    )
    for label, summary in [("Arm A (Observe-Only Baseline)", sum_a), ("Arm B (Stop-Hook Enforce)", sum_b)]:
        if summary is None:
            lines.append(f"| {label} | pending | - | - | - | - | - | - | - | - |")
        else:
            lines.append(
                f"| {label} | {summary['total_runs']} | {summary['reports_with_citations']} | "
                f"{summary['total_citations']} | {summary['citation_fail_rate']:.2f}% | "
                f"{summary['bad_report_rate']:.2f}% ({summary['bad_reports']}/{summary['total_runs']}) | "
                f"{summary['stop_blocks']} | {summary['retry_cap_releases']} | "
                f"{summary['median_turns']:.1f} | {summary['median_latency_s']:.1f} |"
            )

    lines.append("")
    if sum_a is not None:
        lines.append(f"## Phase 1 Gate Verdict: **{gate_decision(sum_a['bad_report_rate'])}**")
        lines.append("")

    for label, summary in [("Arm A", sum_a), ("Arm B", sum_b)]:
        if summary is None:
            continue
        lines.append(f"### {label} Violation Breakdown")
        lines.append("")
        lines.append("| Severity | Violation Code | Count |")
        lines.append("| :---: | :--- | :---: |")
        for code, cnt in summary["error_codes"].most_common():
            lines.append(f"| ERROR | `{code}` | {cnt} |")
        for code, cnt in summary["warning_codes"].most_common():
            lines.append(f"| WARN | `{code}` | {cnt} |")
        if not summary["error_codes"] and not summary["warning_codes"]:
            lines.append("| - | none | 0 |")
        lines.append("")

    if sum_a and sum_a["layer2_warnings"]:
        rng = random.Random(42)
        sample = rng.sample(sum_a["layer2_warnings"], min(30, len(sum_a["layer2_warnings"])))
        lines.extend(
            [
                "## Layer-2 Warning Manual False-Positive Audit Sample (up to 30)",
                "",
                "| # | Run | Code | Path | Verdict (FP_BASH / TRUE_UNREAD) |",
                "| :---: | :--- | :--- | :--- | :---: |",
            ]
        )
        for idx, w in enumerate(sample, 1):
            lines.append(f"| {idx} | `{w['run']}` | `{w['code']}` | `{w.get('source_path') or '-'}` | TODO |")
        lines.append("")

    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(description="Score live citeguard evaluation runs")
    parser.add_argument("--results-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.write_text(render_scorecard(args.results_dir), encoding="utf-8")


if __name__ == "__main__":
    main()
