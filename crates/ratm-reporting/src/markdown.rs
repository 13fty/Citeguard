//! Publication-grade Markdown renderer, `decisions.tsv` serializer, and disk exporter.

use std::path::{Path, PathBuf};

use ratm_domain::errors::DomainError;
use ratm_domain::models::DecisionEntry;

use crate::bundle::TraceableReportBundle;

fn tsv_cell(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

/// Render append-only decision entries as a canonical tab-separated `decisions.tsv`.
#[must_use]
pub fn render_decisions_tsv(decisions: &[DecisionEntry]) -> String {
    let mut rows = vec![
        "timestamp\tstep_seq\tlease_epoch\tphase\tdecision\trationale\tevidence_pointer\toutcome"
            .to_string(),
    ];
    for entry in decisions {
        let ts = entry
            .created_at
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        rows.push(
            [
                tsv_cell(&ts),
                entry.step_seq.to_string(),
                entry.lease_epoch.to_string(),
                tsv_cell(&entry.phase),
                tsv_cell(&entry.decision),
                tsv_cell(&entry.rationale),
                tsv_cell(&entry.evidence_pointer),
                tsv_cell(&entry.outcome),
            ]
            .join("\t"),
        );
    }
    format!("{}\n", rows.join("\n"))
}

/// Render a self-contained, human-readable Markdown report with evidence and execution trace.
#[must_use]
pub fn render_markdown_report(bundle: &TraceableReportBundle) -> String {
    let t = &bundle.task;
    let total_tokens = t.prompt_tokens + t.completion_tokens;
    let verdict_badge = match &bundle.verification {
        None => "N/A (Not Completed)".to_string(),
        Some(v) if v.passed() => {
            "PASSED (Schema + Read Provenance + SHA-256 & Verbatim Anchor)".to_string()
        }
        Some(v) => format!("FAILED ({} violation(s))", v.violations.len()),
    };

    let mut lines: Vec<String> = vec![
        "# RATM 可验证研究报告 (Verifiable Research Report)".to_string(),
        String::new(),
        "| 元数据项 | 值 |".to_string(),
        "| :--- | :--- |".to_string(),
        format!("| **Task ID** | `{}` |", t.id),
        format!("| **任务状态** | `{}` |", t.status.as_str()),
        format!("| **研究目标目录** | `{}` |", t.workspace_root),
        format!(
            "| **模型与提示词版本** | `{}` (`{}`) |",
            t.model_name, t.prompt_version
        ),
        format!(
            "| **总步数 / Token 消耗** | `{}` 步 / `{total_tokens}` tokens (prompt={}, completion={}) |",
            bundle.steps.len(),
            t.prompt_tokens,
            t.completion_tokens
        ),
        format!(
            "| **租约代数 / 故障恢复次数** | `epoch={}` / `resumes={}` (attempts={}, uncertain_llm={}) |",
            t.lease_epoch, t.resume_count, t.attempt_count, t.uncertain_llm_calls
        ),
        format!("| **验证打回自愈次数** | `{}` |", t.validation_retry_count),
        format!("| **三层引用完整性校验** | **{verdict_badge}** |"),
        format!(
            "| **报告包指纹 (Bundle SHA-256)** | `{}` |",
            bundle.bundle_sha256
        ),
        format!(
            "| **导出时间 (UTC)** | `{}` |",
            bundle.exported_at.to_rfc3339()
        ),
        String::new(),
        "---".to_string(),
        String::new(),
        "## 1. 研究问题 (Research Question)".to_string(),
        String::new(),
        t.goal_prompt.clone(),
        String::new(),
    ];

    match &bundle.report {
        None => {
            lines.extend([
                "## 2. 执行结果说明".to_string(),
                String::new(),
                format!(
                    "该任务尚未生成最终通过校验的研究报告 (当前状态: `{}`, 错误码: `{}`).",
                    t.status.as_str(),
                    t.last_error_code.as_deref().unwrap_or("-")
                ),
                String::new(),
            ]);
        }
        Some(rep) => {
            lines.extend([
                "## 2. 核心结论摘要 (Executive Summary)".to_string(),
                String::new(),
                rep.summary.clone(),
                String::new(),
            ]);

            if !rep.detailed_analysis.trim().is_empty() {
                lines.extend([
                    "## 3. 深度研究分析 (Detailed Analysis)".to_string(),
                    String::new(),
                    rep.detailed_analysis.trim().to_string(),
                    String::new(),
                ]);
            }

            lines.extend([
                "## 4. 研究发现与真实文件证据 (Grounded Findings & File Evidence)".to_string(),
                String::new(),
            ]);
            for (f_idx, finding) in rep.findings.iter().enumerate() {
                lines.extend([
                    format!(
                        "### 4.{} [{}] {}",
                        f_idx + 1,
                        finding.severity.as_upper(),
                        finding.title
                    ),
                    String::new(),
                    finding.claim.clone(),
                    String::new(),
                    "**真实文件证据锚点 (Verified Citations):**".to_string(),
                    String::new(),
                ]);
                for (c_idx, cit) in finding.citations.iter().enumerate() {
                    let page_label = cit
                        .page
                        .map_or_else(String::new, |p| format!(" (Page {p})"));
                    lines.push(format!(
                        "- **证据 #{}**: `{}`{} **L{}-L{}**",
                        c_idx + 1,
                        cit.source_path,
                        page_label,
                        cit.start_line,
                        cit.end_line
                    ));
                    lines.push("  ```text".to_string());
                    for q_line in cit.quote_excerpt.lines() {
                        lines.push(format!("  {q_line}"));
                    }
                    lines.push("  ```".to_string());
                }
                lines.push(String::new());
            }

            if !rep.limitations.is_empty() {
                lines.push("## 5. 研究局限与边界说明 (Limitations)".to_string());
                lines.push(String::new());
                for lim in &rep.limitations {
                    lines.push(format!("- {lim}"));
                }
                lines.push(String::new());
            }
        }
    }

    lines.extend([
        "---".to_string(),
        String::new(),
        "## 6. 真实文件证据与 SHA-256 指纹台账 (File Evidence & SHA-256 Ledger)".to_string(),
        String::new(),
    ]);
    if bundle.evidence_ledger.is_empty() {
        lines.push("_本次执行未记录文件行级读取证据。_".to_string());
    } else {
        lines.extend([
            "| # | 文件路径 | 页码 | 合并已读行区间 | 读取次数 | 提取器 | 文件 SHA-256 |"
                .to_string(),
            "| :---: | :--- | :---: | :--- | :---: | :---: | :--- |".to_string(),
        ]);
        for (idx, entry) in bundle.evidence_ledger.iter().enumerate() {
            let spans_str = entry
                .coalesced_spans
                .iter()
                .map(|sp| format!("L{}-L{}", sp.start_line, sp.end_line))
                .collect::<Vec<_>>()
                .join(", ");
            let page_col = entry
                .page
                .map_or_else(|| "-".to_string(), |p| p.to_string());
            lines.push(format!(
                "| {} | `{}` | {page_col} | `{spans_str}` | {} | `{}` | `{}` |",
                idx + 1,
                entry.source_path,
                entry.read_count,
                entry.extractor_version.as_str(),
                entry.file_sha256
            ));
        }
    }
    lines.push(String::new());

    if let Some(ref plan) = bundle.research_plan {
        lines.extend([
            "---".to_string(),
            String::new(),
            format!(
                "## 7. 自主研究规划快照 (Research Plan @ Step {})",
                plan.updated_at_step
            ),
            String::new(),
            format!("**研究总目标**: {}", plan.objective),
            String::new(),
            "| ID | 子问题 | 状态 | 假设与已确认证据线索 |".to_string(),
            "| :---: | :--- | :---: | :--- |".to_string(),
        ]);
        for sq in &plan.sub_questions {
            let mut note_parts = Vec::new();
            if !sq.hypothesis.trim().is_empty() {
                note_parts.push(sq.hypothesis.trim());
            }
            if !sq.evidence_notes.trim().is_empty() {
                note_parts.push(sq.evidence_notes.trim());
            }
            let notes = if note_parts.is_empty() {
                "-".to_string()
            } else {
                note_parts.join(" / ")
            };
            let safe_q = sq.question.replace('|', "\\|");
            let safe_notes = notes.replace('|', "\\|");
            lines.push(format!(
                "| `{}` | {safe_q} | `{}` | {safe_notes} |",
                sq.id,
                sq.status.as_str()
            ));
        }
        if !plan.next_actions.is_empty() {
            lines.push(String::new());
            lines.push("**后续行动项**:".to_string());
            for act in &plan.next_actions {
                lines.push(format!("- {act}"));
            }
        }
        lines.push(String::new());
    }

    lines.extend([
        "---".to_string(),
        String::new(),
        "## 8. 可追溯执行过程与故障恢复时间线 (Traceable Execution & Recovery Log)".to_string(),
        String::new(),
        "### 8.1 逐步推理与工具检索轨迹 (Step-by-Step Execution Trace)".to_string(),
        String::new(),
    ]);
    if bundle.steps.is_empty() {
        lines.push("_暂无已记录步骤。_".to_string());
    } else {
        lines.extend([
            "| Step | 阶段 | 调用工具 | Tokens (P/C) | 延迟 | 关键检索与验证结果摘要 |".to_string(),
            "| :---: | :---: | :--- | :---: | :---: | :--- |".to_string(),
        ]);
        for st in &bundle.steps {
            let tool_names = if st.tools.is_empty() {
                "-".to_string()
            } else {
                st.tools
                    .iter()
                    .map(|tr| format!("`{}`({})", tr.tool_name, tr.status.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let summaries = if !st.tools.is_empty() {
                st.tools
                    .iter()
                    .map(|tr| tr.result_preview.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            } else if !st.assistant_thought.is_empty() {
                st.assistant_thought.chars().take(120).collect()
            } else {
                "-".to_string()
            };
            let safe_sum = summaries.replace('|', "\\|").replace('\n', " ");
            let lat = st
                .latency_ms
                .map_or_else(|| "-".to_string(), |ms| format!("{ms}ms"));
            lines.push(format!(
                "| {} | `{}` | {tool_names} | {}/{} | {lat} | {safe_sum} |",
                st.step_seq,
                st.phase.as_str(),
                st.prompt_tokens,
                st.completion_tokens
            ));
        }
    }
    lines.push(String::new());

    if !bundle.validations.is_empty() {
        lines.extend([
            "### 8.2 三层引用完整性校验历史 (3-Layer Citation Verification History)".to_string(),
            String::new(),
        ]);
        for (v_idx, val) in bundle.validations.iter().enumerate() {
            let status_str = if val.schema_passed
                && val.provenance_passed
                && val.anchor_passed
                && val.violations.is_empty()
            {
                "PASSED"
            } else {
                "REJECTED -> SELF-REPAIR TRIGGERED"
            };
            lines.push(format!(
                "- **Attempt #{}** (`retry_seq={}`, schema=`{}`, provenance=`{}`, anchor=`{}`) -> **{status_str}**",
                v_idx + 1,
                val.retry_seq,
                val.schema_passed,
                val.provenance_passed,
                val.anchor_passed
            ));
            for viol in &val.violations {
                lines.push(format!(
                    "  - `[{}::{}]` {}",
                    viol.layer.as_upper(),
                    viol.code.as_str(),
                    viol.message
                ));
            }
        }
        lines.push(String::new());
    }

    lines.extend([
        "### 8.3 生命周期与故障恢复审计事件流 (Durable Lifecycle Audit Stream)".to_string(),
        String::new(),
    ]);
    for ev in &bundle.audit_events {
        lines.push(format!(
            "- `#{:03}` `{}` **[epoch={}]** `{}` by `{}` — `{}`",
            ev.id,
            ev.created_at.to_rfc3339(),
            ev.lease_epoch,
            ev.event_type,
            ev.actor,
            ev.payload
        ));
    }
    lines.push(String::new());

    if !bundle.decisions.is_empty()
        || !bundle.attention_items.is_empty()
        || bundle.critic_verdict.is_some()
    {
        lines.extend([
            "---".to_string(),
            String::new(),
            "## 9. 决策台账与跨模型审计警示 (`decisions.tsv` & Attention)".to_string(),
            String::new(),
        ]);
        if let Some(ref cv) = bundle.critic_verdict {
            lines.extend([
                format!(
                    "- **Adversarial Critic Verdict**: **{}** (judge=`{}` vs author=`{}`, steps=`{}`, tokens=`{}` [prompt={}, completion={}], verified_issues=`{}`, discarded_unverified=`{}`)",
                    cv.verdict.as_str(),
                    cv.critic_model,
                    cv.author_model,
                    cv.steps_used,
                    cv.total_tokens(),
                    cv.prompt_tokens,
                    cv.completion_tokens,
                    cv.issues.len(),
                    cv.discarded_unverified_issues
                ),
                format!("- **Critic Summary**: {}", cv.summary),
                String::new(),
            ]);
            for (idx, issue) in cv.issues.iter().enumerate() {
                let pg = issue.page.map_or_else(String::new, |p| format!(" p{p}"));
                lines.push(format!(
                    "  {}. `[{}::{}]` `{}{} L{}-L{}` — {}",
                    idx + 1,
                    issue.severity.as_upper(),
                    issue.category.as_str(),
                    issue.source_path,
                    pg,
                    issue.start_line,
                    issue.end_line,
                    issue.explanation
                ));
            }
            if !cv.issues.is_empty() {
                lines.push(String::new());
            }
        }

        if !bundle.attention_items.is_empty() {
            lines.push("### Attention".to_string());
            lines.push(String::new());
            for item in &bundle.attention_items {
                lines.push(format!("- {item}"));
            }
            lines.push(String::new());
        }

        if !bundle.decisions.is_empty() {
            lines.extend([
                "### Key Decision Ledger (`decisions.tsv`)".to_string(),
                String::new(),
                "| Step | Epoch | Phase | Decision | Evidence | Outcome |".to_string(),
                "| :---: | :---: | :--- | :--- | :--- | :--- |".to_string(),
            ]);
            for d in &bundle.decisions {
                let safe_dec = d.decision.replace('|', "\\|");
                let safe_ev = if d.evidence_pointer.is_empty() {
                    "-".to_string()
                } else {
                    d.evidence_pointer.replace('|', "\\|")
                };
                lines.push(format!(
                    "| {} | {} | `{}` | {safe_dec} | `{safe_ev}` | `{}` |",
                    d.step_seq, d.lease_epoch, d.phase, d.outcome
                ));
            }
            lines.push(String::new());
        }
    }

    lines.join("\n")
}

/// Write `<output_dir>/<task_id>/{report.md, trace_bundle.json, decisions.tsv}`.
pub fn export_report_bundle(
    bundle: &TraceableReportBundle,
    output_dir: &Path,
) -> Result<(PathBuf, PathBuf), DomainError> {
    let base = output_dir
        .canonicalize()
        .unwrap_or_else(|_| output_dir.to_path_buf());
    let task_dir = base.join(&bundle.task.id);
    std::fs::create_dir_all(&task_dir).map_err(|e| {
        DomainError::fatal(
            "EXPORT_IO_ERROR",
            format!("Failed creating '{}': {e}", task_dir.display()),
        )
    })?;

    let markdown_path = task_dir.join("report.md");
    let bundle_json_path = task_dir.join("trace_bundle.json");
    let decisions_tsv_path = task_dir.join("decisions.tsv");

    std::fs::write(&markdown_path, render_markdown_report(bundle)).map_err(|e| {
        DomainError::fatal("EXPORT_IO_ERROR", format!("Write report.md failed: {e}"))
    })?;
    let json_pretty = serde_json::to_string_pretty(bundle)
        .map_err(|e| DomainError::fatal("EXPORT_JSON_ERROR", e.to_string()))?;
    std::fs::write(&bundle_json_path, json_pretty).map_err(|e| {
        DomainError::fatal(
            "EXPORT_IO_ERROR",
            format!("Write trace_bundle.json failed: {e}"),
        )
    })?;
    std::fs::write(&decisions_tsv_path, render_decisions_tsv(&bundle.decisions)).map_err(|e| {
        DomainError::fatal(
            "EXPORT_IO_ERROR",
            format!("Write decisions.tsv failed: {e}"),
        )
    })?;

    Ok((markdown_path, bundle_json_path))
}
