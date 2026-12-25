//! `TraceableReportBundle` v2 schema, SQLite trace assembler, and offline 3-layer verifier.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use ratm_domain::config::Settings;
use ratm_domain::enums::{StepPhase, ToolExecutionStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::llm::LlmResponse;
use ratm_domain::models::{
    CriticVerdict, DecisionEntry, EvidenceMeta, ExtractorVersion, ResearchPlan, ResearchReport,
    TaskBudget, TaskSummary, ValidationVerdict, ValidationViolationCode, ViolationCode,
    ViolationLayer,
};
use ratm_domain::redaction::{redact_json_value, redact_text};
use ratm_storage::{PersistedToolRecord, TaskRepository};
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_verification::critic::build_deterministic_attention_items;
use ratm_verification::verifier::{CitationIntegrityVerifier, PdfSnapshotMap, coalesce_intervals};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const PREVIEW_MAX_CHARS: usize = 320;

/// Inclusive 1-based line interval `[start_line, end_line]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoalescedInterval {
    pub start_line: i64,
    pub end_line: i64,
}

/// Aggregated provenance entry for a file (or PDF page) inspected during task execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceLedgerEntry {
    pub source_path: String,
    #[serde(default)]
    pub page: Option<i64>,
    pub coalesced_spans: Vec<CoalescedInterval>,
    pub file_sha256: String,
    #[serde(default)]
    pub extractor_version: ExtractorVersion,
    pub read_count: usize,
}

/// Serializable execution record of a single tool invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolTraceEntry {
    pub id: String,
    pub tool_index: i64,
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: ToolExecutionStatus,
    pub attempt_count: i64,
    pub arguments: Value,
    pub result_preview: String,
    #[serde(default)]
    pub evidence_meta: Option<EvidenceMeta>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Serializable execution record of a single LLM reasoning turn and its tool calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepTraceEntry {
    pub id: String,
    pub step_seq: i64,
    pub phase: StepPhase,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub assistant_thought: String,
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
    #[serde(default)]
    pub latency_ms: Option<i64>,
    #[serde(default)]
    pub tools: Vec<ToolTraceEntry>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Serializable record of a 3-layer Citation Integrity check attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationTraceEntry {
    pub id: String,
    pub step_id: String,
    pub retry_seq: i64,
    pub schema_passed: bool,
    pub provenance_passed: bool,
    pub anchor_passed: bool,
    #[serde(default)]
    pub violations: Vec<ValidationViolationCode>,
    pub created_at: DateTime<Utc>,
}

/// Serializable lifecycle audit event entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditTraceEntry {
    pub id: i64,
    pub lease_epoch: i64,
    pub event_type: String,
    pub actor: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

fn default_pypdf_v1() -> String {
    "pypdf-v1".to_string()
}

/// Cached canonical `pypdf-v1` virtual lines bundled for deterministic offline checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedPdfSnapshot {
    pub source_path: String,
    pub file_sha256: String,
    #[serde(default = "default_pypdf_v1")]
    pub extractor_version: String,
    pub pages: BTreeMap<String, Vec<String>>,
}

fn default_bundle_version() -> String {
    "ratm-bundle-v2".to_string()
}

/// Self-contained deliverable combining verified `ResearchReport` with full execution trace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceableReportBundle {
    #[serde(default = "default_bundle_version")]
    pub bundle_version: String,
    pub exported_at: DateTime<Utc>,
    pub task: TaskSummary,
    pub budget: TaskBudget,
    #[serde(default)]
    pub research_plan: Option<ResearchPlan>,
    #[serde(default)]
    pub report: Option<ResearchReport>,
    #[serde(default)]
    pub read_evidence: Vec<EvidenceMeta>,
    #[serde(default)]
    pub evidence_ledger: Vec<EvidenceLedgerEntry>,
    #[serde(default)]
    pub pdf_snapshots: Vec<CachedPdfSnapshot>,
    #[serde(default)]
    pub steps: Vec<StepTraceEntry>,
    #[serde(default)]
    pub validations: Vec<ValidationTraceEntry>,
    #[serde(default)]
    pub decisions: Vec<DecisionEntry>,
    #[serde(default)]
    pub audit_events: Vec<AuditTraceEntry>,
    #[serde(default)]
    pub verification: Option<ValidationVerdict>,
    #[serde(default)]
    pub critic_verdict: Option<CriticVerdict>,
    #[serde(default)]
    pub attention_items: Vec<String>,
    #[serde(default)]
    pub bundle_sha256: String,
}

fn summarize_tool_result(tr: &PersistedToolRecord) -> String {
    if tr.status != ToolExecutionStatus::Succeeded {
        let msg = tr
            .error_message
            .as_deref()
            .unwrap_or("Tool execution failed");
        let clipped: String = msg.chars().take(PREVIEW_MAX_CHARS).collect();
        return redact_text(&clipped);
    }

    let empty = Value::Object(serde_json::Map::new());
    let res = tr.result_json.as_ref().unwrap_or(&empty);
    match tr.tool_name.as_str() {
        "list_dir" => {
            let count = res
                .get("entries")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let dir = res.get("directory").and_then(Value::as_str).unwrap_or(".");
            let trunc = res
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            format!("Listed '{dir}' ({count} entries, truncated={trunc})")
        }
        "search_corpus" => {
            let count = res
                .get("matches")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let glob_note = res
                .get("file_glob")
                .and_then(Value::as_str)
                .map_or_else(String::new, |g| format!(" [glob={g}]"));
            let q = res.get("query").and_then(Value::as_str).unwrap_or("");
            format!("Query '{q}'{glob_note} -> {count} matches")
        }
        "read_file_lines" | "read_pdf_pages" if tr.evidence_meta.is_some() => {
            let ev = tr.evidence_meta.as_ref().expect("checked is_some");
            let page_note = ev.page.map_or_else(String::new, |p| format!(" page={p}"));
            let sha_short: String = ev.file_sha256.chars().take(12).collect();
            format!(
                "Read '{}'{} L{}-L{} (sha256={sha_short}...)",
                ev.source_path, page_note, ev.start_line, ev.end_line
            )
        }
        "update_plan" => {
            let verified = res
                .get("verified_count")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let total = res
                .get("sub_question_count")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            format!("Updated plan ({verified}/{total} sub-questions verified)")
        }
        "submit_report" => "Submitted verified ResearchReport".to_string(),
        _ => {
            let serialized = serde_json::to_string(&redact_json_value(res)).unwrap_or_default();
            if serialized.chars().count() > PREVIEW_MAX_CHARS {
                let clipped: String = serialized.chars().take(PREVIEW_MAX_CHARS).collect();
                format!("{clipped}...")
            } else {
                serialized
            }
        }
    }
}

fn build_evidence_ledger(read_evidence: &[EvidenceMeta]) -> Vec<EvidenceLedgerEntry> {
    type GroupedSpans = BTreeMap<(String, Option<i64>), Vec<(i64, i64)>>;
    let mut grouped: GroupedSpans = BTreeMap::new();
    let mut latest: HashMap<(String, Option<i64>), EvidenceMeta> = HashMap::new();
    let mut counts: HashMap<(String, Option<i64>), usize> = HashMap::new();

    for ev in read_evidence {
        let key = (ev.source_path.clone(), ev.page);
        grouped
            .entry(key.clone())
            .or_default()
            .push((ev.start_line, ev.end_line));
        latest.insert(key.clone(), ev.clone());
        *counts.entry(key).or_insert(0) += 1;
    }

    let mut entries = Vec::with_capacity(grouped.len());
    for (key, spans) in grouped {
        let coalesced = coalesce_intervals(&spans);
        let meta = &latest[&key];
        entries.push(EvidenceLedgerEntry {
            source_path: meta.source_path.clone(),
            page: meta.page,
            coalesced_spans: coalesced
                .into_iter()
                .map(|(s, e)| CoalescedInterval {
                    start_line: s,
                    end_line: e,
                })
                .collect(),
            file_sha256: meta.file_sha256.clone(),
            extractor_version: meta.extractor_version,
            read_count: counts[&key],
        });
    }
    entries
}

/// Compute a deterministic SHA-256 integrity hash over canonical key-sorted JSON.
#[must_use]
pub fn compute_bundle_sha256(bundle: &TraceableReportBundle) -> String {
    let mut draft = bundle.clone();
    draft.bundle_sha256 = String::new();
    let val = serde_json::to_value(&draft).unwrap_or(Value::Null);
    compute_canonical_value_sha256(&val)
}

/// Compute bundle SHA-256 directly from a raw JSON `Value` (ensuring byte-for-byte
/// verification of historical Python-exported `trace_bundle.json` artifacts).
#[must_use]
pub fn compute_raw_json_bundle_sha256(raw_value: &Value) -> String {
    let mut val = raw_value.clone();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("bundle_sha256".to_string(), Value::String(String::new()));
    }
    compute_canonical_value_sha256(&val)
}

fn compute_canonical_value_sha256(val: &Value) -> String {
    // serde_json without `preserve_order` uses BTreeMap for all nested JSON objects,
    // matching Python `json.dumps(payload, sort_keys=True, separators=(",", ":"), ensure_ascii=False)`.
    let canonical = serde_json::to_string(val).unwrap_or_default();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// Hydrate a complete `TraceableReportBundle` for `task_id` from SQLite state.
pub async fn assemble_trace_bundle(
    task_id: &str,
    settings: &Settings,
    repository: &TaskRepository,
) -> Result<TraceableReportBundle, DomainError> {
    let task = repository
        .get_task(task_id)
        .await?
        .ok_or_else(|| DomainError::TaskNotFound(task_id.to_string()))?;
    let budget = repository
        .get_task_budget(task_id)
        .await?
        .ok_or_else(|| DomainError::TaskNotFound(task_id.to_string()))?;
    let raw_report = repository.get_final_report(task_id).await?;
    let report: Option<ResearchReport> = match raw_report {
        Some(val) => Some(
            serde_json::from_value(val)
                .map_err(|e| DomainError::Storage(format!("Invalid persisted report: {e}")))?,
        ),
        None => None,
    };

    let persisted_steps = repository.load_steps(task_id).await?;
    let persisted_validations = repository.load_validation_records(task_id).await?;
    let persisted_decisions = repository.list_decisions(task_id, 500).await?;
    let audit_rows = repository.list_audit_events(task_id, 0, 5_000).await?;
    let pdf_map = repository.load_pdf_snapshots(task_id).await?;

    let mut read_evidence = Vec::new();
    let mut step_entries = Vec::with_capacity(persisted_steps.len());

    for step in persisted_steps {
        let thought = step
            .llm_response_json
            .as_ref()
            .and_then(|v| serde_json::from_value::<LlmResponse>(v.clone()).ok())
            .map(|r| redact_text(&r.content))
            .unwrap_or_default();

        let mut tool_entries = Vec::with_capacity(step.tools.len());
        for tr in step.tools {
            if tr.status == ToolExecutionStatus::Succeeded
                && let Some(ref ev) = tr.evidence_meta
            {
                read_evidence.push(ev.clone());
            }
            let preview = summarize_tool_result(&tr);
            tool_entries.push(ToolTraceEntry {
                id: tr.id,
                tool_index: tr.tool_index,
                tool_call_id: tr.tool_call_id,
                tool_name: tr.tool_name,
                status: tr.status,
                attempt_count: tr.attempt_count,
                arguments: redact_json_value(&tr.arguments_json),
                result_preview: preview,
                evidence_meta: tr.evidence_meta,
                error_message: tr.error_message,
                duration_ms: tr.duration_ms,
                created_at: tr.created_at,
                finished_at: tr.finished_at,
            });
        }

        step_entries.push(StepTraceEntry {
            id: step.id,
            step_seq: step.step_seq,
            phase: step.phase,
            model_name: step.model_name,
            assistant_thought: thought,
            prompt_tokens: step.prompt_tokens,
            completion_tokens: step.completion_tokens,
            latency_ms: step.latency_ms,
            tools: tool_entries,
            created_at: step.created_at,
            completed_at: step.completed_at,
        });
    }

    let mut sorted_pdfs: Vec<_> = pdf_map.iter().collect();
    sorted_pdfs.sort_by_key(|(a, _)| *a);
    let pdf_snapshots: Vec<CachedPdfSnapshot> = sorted_pdfs
        .into_iter()
        .map(|((src_path, file_sha), pages)| CachedPdfSnapshot {
            source_path: src_path.clone(),
            file_sha256: file_sha.clone(),
            extractor_version: "pypdf-v1".to_string(),
            pages: pages
                .iter()
                .map(|(p, lines)| (p.to_string(), lines.clone()))
                .collect(),
        })
        .collect();

    let verification = if let Some(ref rep) = report {
        match WorkspaceSandbox::new(
            Path::new(&task.workspace_root),
            settings,
            !task.workspace_trusted,
        ) {
            Ok(sandbox) => {
                let raw_json = serde_json::to_string(rep).unwrap_or_default();
                Some(CitationIntegrityVerifier.verify(
                    &raw_json,
                    &read_evidence,
                    &sandbox,
                    Some(&pdf_map),
                ))
            }
            Err(exc) => Some(ValidationVerdict {
                schema_passed: true,
                provenance_passed: true,
                anchor_passed: false,
                violations: vec![ValidationViolationCode {
                    layer: ViolationLayer::Anchor,
                    code: ViolationCode::SourceFileMissing,
                    finding_index: None,
                    citation_index: None,
                    message: exc.to_string(),
                }],
            }),
        }
    } else {
        None
    };

    let mut seen_attention = HashSet::new();
    let mut merged_attention = Vec::new();
    for item in build_deterministic_attention_items(
        &task,
        &persisted_decisions,
        task.critic_verdict
            .as_ref()
            .map(|cv| cv.critic_model.as_str()),
    )
    .into_iter()
    .chain(
        task.critic_verdict
            .as_ref()
            .map(|cv| cv.attention_items.clone())
            .unwrap_or_default(),
    ) {
        if seen_attention.insert(item.clone()) {
            merged_attention.push(item);
        }
    }

    let evidence_ledger = build_evidence_ledger(&read_evidence);
    let mut bundle = TraceableReportBundle {
        bundle_version: default_bundle_version(),
        exported_at: Utc::now(),
        research_plan: task.research_plan.clone(),
        critic_verdict: task.critic_verdict.clone(),
        task,
        budget,
        report,
        read_evidence,
        evidence_ledger,
        pdf_snapshots,
        steps: step_entries,
        validations: persisted_validations
            .into_iter()
            .map(|v| ValidationTraceEntry {
                id: v.id,
                step_id: v.step_id,
                retry_seq: v.retry_seq,
                schema_passed: v.schema_passed,
                provenance_passed: v.provenance_passed,
                anchor_passed: v.anchor_passed,
                violations: v.violations,
                created_at: v.created_at,
            })
            .collect(),
        decisions: persisted_decisions,
        audit_events: audit_rows
            .into_iter()
            .map(|ev| AuditTraceEntry {
                id: ev.id,
                lease_epoch: ev.lease_epoch,
                event_type: ev.event_type,
                actor: ev.actor,
                payload: ev.payload,
                created_at: ev.created_at,
            })
            .collect(),
        verification,
        attention_items: merged_attention,
        bundle_sha256: String::new(),
    };
    bundle.bundle_sha256 = compute_bundle_sha256(&bundle);
    Ok(bundle)
}

/// Re-verify a raw `trace_bundle.json` string (including historical Python bundles) and all 3 citation layers.
pub fn verify_trace_bundle_json(
    raw_json: &str,
    settings: &Settings,
    workspace_override: Option<&Path>,
) -> Result<(TraceableReportBundle, ValidationVerdict), DomainError> {
    let raw_value: Value = serde_json::from_str(raw_json).map_err(|e| {
        DomainError::fatal("BUNDLE_INVALID_JSON", format!("Invalid bundle JSON: {e}"))
    })?;
    let bundle: TraceableReportBundle = serde_json::from_value(raw_value.clone()).map_err(|e| {
        DomainError::fatal(
            "BUNDLE_INVALID_SCHEMA",
            format!("Invalid bundle schema: {e}"),
        )
    })?;

    if !bundle.bundle_sha256.is_empty() {
        let computed_raw = compute_raw_json_bundle_sha256(&raw_value);
        let computed_struct = compute_bundle_sha256(&bundle);
        if computed_raw != bundle.bundle_sha256 && computed_struct != bundle.bundle_sha256 {
            let exp_short: String = bundle.bundle_sha256.chars().take(16).collect();
            let got_short: String = computed_raw.chars().take(16).collect();
            return Ok((
                bundle,
                ValidationVerdict {
                    schema_passed: false,
                    provenance_passed: false,
                    anchor_passed: false,
                    violations: vec![ValidationViolationCode {
                        layer: ViolationLayer::Schema,
                        code: ViolationCode::SchemaInvalid,
                        finding_index: None,
                        citation_index: None,
                        message: format!(
                            "Bundle SHA-256 integrity mismatch: trace_bundle.json has been modified after export (expected {exp_short}..., computed {got_short}...)."
                        ),
                    }],
                },
            ));
        }
    }

    let verdict = verify_trace_bundle_citations(&bundle, settings, workspace_override);
    Ok((bundle, verdict))
}

/// Re-verify bundle tamper digest and all 3 Citation Integrity layers against disk files.
#[must_use]
pub fn verify_trace_bundle(
    bundle: &TraceableReportBundle,
    settings: &Settings,
    workspace_override: Option<&Path>,
) -> ValidationVerdict {
    if !bundle.bundle_sha256.is_empty() {
        let expected_digest = compute_bundle_sha256(bundle);
        if expected_digest != bundle.bundle_sha256 {
            let exp_short: String = bundle.bundle_sha256.chars().take(16).collect();
            let got_short: String = expected_digest.chars().take(16).collect();
            return ValidationVerdict {
                schema_passed: false,
                provenance_passed: false,
                anchor_passed: false,
                violations: vec![ValidationViolationCode {
                    layer: ViolationLayer::Schema,
                    code: ViolationCode::SchemaInvalid,
                    finding_index: None,
                    citation_index: None,
                    message: format!(
                        "Bundle SHA-256 integrity mismatch: trace_bundle.json has been modified after export (expected {exp_short}..., computed {got_short}...)."
                    ),
                }],
            };
        }
    }
    verify_trace_bundle_citations(bundle, settings, workspace_override)
}

fn verify_trace_bundle_citations(
    bundle: &TraceableReportBundle,
    settings: &Settings,
    workspace_override: Option<&Path>,
) -> ValidationVerdict {
    let Some(ref report) = bundle.report else {
        return ValidationVerdict {
            schema_passed: false,
            provenance_passed: false,
            anchor_passed: false,
            violations: vec![ValidationViolationCode {
                layer: ViolationLayer::Schema,
                code: ViolationCode::SchemaInvalid,
                finding_index: None,
                citation_index: None,
                message: format!(
                    "Task {} has no completed ResearchReport to verify.",
                    bundle.task.id
                ),
            }],
        };
    };

    let target_root = workspace_override.unwrap_or_else(|| Path::new(&bundle.task.workspace_root));
    let sandbox = match WorkspaceSandbox::new(target_root, settings, false) {
        Ok(sb) => sb,
        Err(exc) => {
            return ValidationVerdict {
                schema_passed: true,
                provenance_passed: true,
                anchor_passed: false,
                violations: vec![ValidationViolationCode {
                    layer: ViolationLayer::Anchor,
                    code: ViolationCode::SourceFileMissing,
                    finding_index: None,
                    citation_index: None,
                    message: exc.to_string(),
                }],
            };
        }
    };

    let mut snapshots_map: PdfSnapshotMap = HashMap::new();
    for snap in &bundle.pdf_snapshots {
        let mut int_pages = BTreeMap::new();
        for (page_key, lines) in &snap.pages {
            if let Ok(p) = page_key.parse::<i64>() {
                int_pages.insert(p, lines.clone());
            }
        }
        snapshots_map.insert(
            (snap.source_path.clone(), snap.file_sha256.clone()),
            int_pages,
        );
    }

    let raw_report_json = serde_json::to_string(report).unwrap_or_default();
    CitationIntegrityVerifier.verify(
        &raw_report_json,
        &bundle.read_evidence,
        &sandbox,
        Some(&snapshots_map),
    )
}
