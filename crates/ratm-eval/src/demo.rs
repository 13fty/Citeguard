//! Self-contained zero-API-key demonstration of planning, W5 crash recovery, and verification.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use ratm_domain::clock::FakeClock;
use ratm_domain::config::Settings;
use ratm_domain::enums::TaskProfile;
use ratm_domain::errors::DomainError;
use ratm_domain::faults::{CrashPoint, FaultInjector};
use ratm_domain::llm::{LlmResponse, LlmToolCallRequest, TokenUsage};
use ratm_domain::models::{
    CitationAnchor, FindingItem, FindingSeverity, PlanItemStatus, ResearchPlan, ResearchReport,
    ResearchSubQuestion, TaskBudget, TaskCreate, TaskSummary, ValidationVerdict,
};
use ratm_llm::mock::MockLlmProvider;
use ratm_reporting::bundle::{TraceableReportBundle, assemble_trace_bundle, verify_trace_bundle};
use ratm_reporting::markdown::export_report_bundle;
use ratm_runtime::engine::{AgentExecutionEngine, EngineConfig};
use ratm_runtime::service::TaskService;
use ratm_storage::{SqlitePool, TaskRepository};
use ratm_tools::pdf::write_deterministic_pdf;
use serde_json::json;

pub const SECURITY_SPEC_PDF_PAGES: &[&[&str]] = &[
    &[
        "SECURITY GATEWAY SPECIFICATION v2.4 (Page 1 of 2)",
        "Section 1: Service-to-Service Authentication",
        "1.1 Every inbound internal request MUST validate X-Internal-HMAC-SHA256.",
        "1.2 Runtime config MUST enforce VERIFY_INTERNAL_HMAC = True in all builds.",
        "1.3 Static debug bypass headers such as X-Debug-Skip-Auth are strictly forbidden.",
    ],
    &[
        "SECURITY GATEWAY SPECIFICATION v2.4 (Page 2 of 2)",
        "Section 2: Latency Budgets & Circuit Breaking",
        "2.1 To bound tail-latency cascading stalls, UPSTREAM_TIMEOUT_MS MUST equal 1500.",
        "2.2 Any timeout value exceeding 5000 ms violates the tier-0 gateway SLA.",
        "2.3 Combine 1500 ms timeouts with ADR-004 bounded retry limits (max 3 attempts).",
    ],
];

/// Ensure `SECURITY_GATEWAY_SPEC.pdf` exists inside `corpus_02_mixed_docs_pdf`.
pub fn ensure_corpus_02_assets(corpus_dir: &Path) -> Result<PathBuf, DomainError> {
    let pdf_path = corpus_dir.join("SECURITY_GATEWAY_SPEC.pdf");
    write_deterministic_pdf(&pdf_path, SECURITY_SPEC_PDF_PAGES)
        .map_err(|e| DomainError::fatal("PDF_BUILD_ERROR", e))?;
    Ok(pdf_path)
}

/// Summary returned by `run_fault_recovery_demo` for CLI rendering and tests.
#[derive(Debug)]
pub struct DemoExecutionResult {
    pub task: TaskSummary,
    pub bundle: TraceableReportBundle,
    pub markdown_path: PathBuf,
    pub bundle_json_path: PathBuf,
    pub offline_verdict: ValidationVerdict,
}

fn build_demo_scripted_llm() -> MockLlmProvider {
    let initial_plan = ResearchPlan {
        objective: "Cross-audit gateway_config.py against ADR_004_RETRY_POLICY.md and SECURITY_GATEWAY_SPEC.pdf for parameter drift and authentication defects.".to_string(),
        sub_questions: vec![
            ResearchSubQuestion {
                id: "Q1".to_string(),
                question: "Does gateway_config.py honor the PDF upstream timeout SLA (1500 ms)?".to_string(),
                status: PlanItemStatus::Investigating,
                hypothesis: "Check UPSTREAM_TIMEOUT_MS against Page 2 of SECURITY_GATEWAY_SPEC.pdf.".to_string(),
                evidence_notes: String::new(),
            },
            ResearchSubQuestion {
                id: "Q2".to_string(),
                question: "Does retry policy match ADR-004 max attempts and POST idempotency rules?".to_string(),
                status: PlanItemStatus::Pending,
                hypothesis: "Compare MAX_RETRY_ATTEMPTS and ALLOW_POST_RETRY with ADR-004.".to_string(),
                evidence_notes: String::new(),
            },
            ResearchSubQuestion {
                id: "Q3".to_string(),
                question: "Are internal HMAC verification and anti-bypass rules enforced?".to_string(),
                status: PlanItemStatus::Pending,
                hypothesis: "Inspect VERIFY_INTERNAL_HMAC against Page 1 of PDF spec.".to_string(),
                evidence_notes: String::new(),
            },
        ],
        next_actions: vec![
            "Search across code, Markdown, and PDF for TIMEOUT, RETRY, and HMAC".to_string(),
            "Read SECURITY_GATEWAY_SPEC.pdf Pages 1-2 and ADR_004_RETRY_POLICY.md".to_string(),
        ],
        updated_at_step: 0,
    };

    let verified_plan = ResearchPlan {
        objective: initial_plan.objective.clone(),
        sub_questions: vec![
            ResearchSubQuestion {
                id: "Q1".to_string(),
                question: initial_plan.sub_questions[0].question.clone(),
                status: PlanItemStatus::Verified,
                hypothesis: "Confirmed 20x timeout violation.".to_string(),
                evidence_notes:
                    "SECURITY_GATEWAY_SPEC.pdf p2 L3 (1500ms) vs gateway_config.py L6 (30_000ms)"
                        .to_string(),
            },
            ResearchSubQuestion {
                id: "Q2".to_string(),
                question: initial_plan.sub_questions[1].question.clone(),
                status: PlanItemStatus::Verified,
                hypothesis: "Confirmed retry storm & unsafe POST retry.".to_string(),
                evidence_notes:
                    "ADR_004_RETRY_POLICY.md L8-L12 (max 3, POST False) vs gateway_config.py L9-L10"
                        .to_string(),
            },
            ResearchSubQuestion {
                id: "Q3".to_string(),
                question: initial_plan.sub_questions[2].question.clone(),
                status: PlanItemStatus::Verified,
                hypothesis: "Confirmed disabled HMAC and forbidden static bypass header."
                    .to_string(),
                evidence_notes: "SECURITY_GATEWAY_SPEC.pdf p1 L3-L5 vs gateway_config.py L13-L14"
                    .to_string(),
            },
        ],
        next_actions: vec![
            "Submit final grounded ResearchReport with verbatim citations.".to_string(),
        ],
        updated_at_step: 0,
    };

    let premature_report = ResearchReport {
        summary: "Draft citing gateway_config.py before reading lines via read_file_lines."
            .to_string(),
        detailed_analysis: String::new(),
        findings: vec![FindingItem {
            title: "Upstream timeout exceeds PDF SLA".to_string(),
            claim: "gateway_config.py sets UPSTREAM_TIMEOUT_MS to 30000 instead of 1500."
                .to_string(),
            severity: FindingSeverity::High,
            citations: vec![CitationAnchor {
                source_path: "gateway_config.py".to_string(),
                page: None,
                start_line: 5,
                end_line: 7,
                quote_excerpt: "UPSTREAM_TIMEOUT_MS = 30_000".to_string(),
            }],
        }],
        limitations: vec![],
    };

    let final_report = ResearchReport {
        summary: "Cross-document audit of corpus_02_mixed_docs_pdf uncovered three high-severity contradictions between gateway_config.py, ADR-004, and SECURITY_GATEWAY_SPEC.pdf: disabled HMAC authentication with a static debug bypass header, a 30,000 ms timeout violating the 1,500 ms PDF SLA, and 8 automatic retries including POSTs.".to_string(),
        detailed_analysis: "### Cross-Document Consistency & Architecture Risk Analysis\n\n\
            1. **Service-to-Service Auth Bypass (`SECURITY_GATEWAY_SPEC.pdf` Page 1 vs `gateway_config.py`)**: Section 1.1-1.3 mandates `VERIFY_INTERNAL_HMAC = True` and forbids `X-Debug-Skip-Auth`, whereas `gateway_config.py` disables HMAC verification and keeps the static debug bypass header.\n\
            2. **Tail-Latency Amplification (`SECURITY_GATEWAY_SPEC.pdf` Page 2 vs `gateway_config.py`)**: Section 2.1-2.2 requires `UPSTREAM_TIMEOUT_MS = 1500` (values above 5000 ms violate Tier-0 SLA), while the implementation sets `30_000`.\n\
            3. **Retry Storm & Non-Idempotent Write Amplification (`ADR_004_RETRY_POLICY.md` vs `gateway_config.py`)**: ADR-004 caps `MAX_RETRY_ATTEMPTS = 3` and forbids automatic `POST` retries (`ALLOW_POST_RETRY = False`), whereas code configures 8 attempts and `ALLOW_POST_RETRY = True`.".to_string(),
        findings: vec![
            FindingItem {
                title: "Internal HMAC authentication disabled and forbidden bypass header active".to_string(),
                claim: "gateway_config.py disables VERIFY_INTERNAL_HMAC and defines the explicitly prohibited X-Debug-Skip-Auth static bypass header.".to_string(),
                severity: FindingSeverity::High,
                citations: vec![
                    CitationAnchor {
                        source_path: "SECURITY_GATEWAY_SPEC.pdf".to_string(),
                        page: Some(1),
                        start_line: 3,
                        end_line: 5,
                        quote_excerpt: "Runtime config MUST enforce VERIFY_INTERNAL_HMAC = True in all builds.".to_string(),
                    },
                    CitationAnchor {
                        source_path: "gateway_config.py".to_string(),
                        page: None,
                        start_line: 12,
                        end_line: 15,
                        quote_excerpt: "VERIFY_INTERNAL_HMAC = False".to_string(),
                    },
                ],
            },
            FindingItem {
                title: "Upstream timeout (30,000 ms) violates 1,500 ms Tier-0 PDF specification".to_string(),
                claim: "UPSTREAM_TIMEOUT_MS is configured to 30_000 ms, 20x higher than the mandatory 1500 ms limit in SECURITY_GATEWAY_SPEC.pdf Page 2.".to_string(),
                severity: FindingSeverity::High,
                citations: vec![
                    CitationAnchor {
                        source_path: "SECURITY_GATEWAY_SPEC.pdf".to_string(),
                        page: Some(2),
                        start_line: 3,
                        end_line: 4,
                        quote_excerpt: "To bound tail-latency cascading stalls, UPSTREAM_TIMEOUT_MS MUST equal 1500.".to_string(),
                    },
                    CitationAnchor {
                        source_path: "gateway_config.py".to_string(),
                        page: None,
                        start_line: 5,
                        end_line: 7,
                        quote_excerpt: "UPSTREAM_TIMEOUT_MS = 30_000".to_string(),
                    },
                ],
            },
            FindingItem {
                title: "Retry amplification (8 attempts) and unsafe POST retries violate ADR-004".to_string(),
                claim: "MAX_RETRY_ATTEMPTS = 8 and ALLOW_POST_RETRY = True directly violate ADR-004's cap of 3 retries and ban on automatic non-idempotent POST retries.".to_string(),
                severity: FindingSeverity::High,
                citations: vec![
                    CitationAnchor {
                        source_path: "ADR_004_RETRY_POLICY.md".to_string(),
                        page: None,
                        start_line: 8,
                        end_line: 12,
                        quote_excerpt: "MUST enforce `MAX_RETRY_ATTEMPTS = 3` with exponential backoff and full jitter.".to_string(),
                    },
                    CitationAnchor {
                        source_path: "gateway_config.py".to_string(),
                        page: None,
                        start_line: 8,
                        end_line: 11,
                        quote_excerpt: "MAX_RETRY_ATTEMPTS = 8\nALLOW_POST_RETRY = True".to_string(),
                    },
                ],
            },
        ],
        limitations: vec![
            "Static corpus audit verifies configuration constants and specifications; live ingress firewall rules were outside workspace scope.".to_string(),
        ],
    };

    let plan1_args = json!({
        "objective": initial_plan.objective,
        "sub_questions": initial_plan.sub_questions,
        "next_actions": initial_plan.next_actions,
    });
    let plan2_args = json!({
        "objective": verified_plan.objective,
        "sub_questions": verified_plan.sub_questions,
        "next_actions": verified_plan.next_actions,
    });

    MockLlmProvider::from_responses(vec![
        LlmResponse {
            content: "Surveying workspace tree and creating 3-part autonomous research plan.".to_string(),
            tool_calls: vec![
                LlmToolCallRequest {
                    call_id: "demo_c1".to_string(),
                    tool_name: "list_dir".to_string(),
                    raw_arguments_json: r#"{"relative_dir":".","max_depth":2}"#.to_string(),
                },
                LlmToolCallRequest {
                    call_id: "demo_c2".to_string(),
                    tool_name: "update_plan".to_string(),
                    raw_arguments_json: serde_json::to_string(&plan1_args).unwrap_or_default(),
                },
            ],
            usage: TokenUsage {
                prompt_tokens: 310,
                completion_tokens: 140,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
        LlmResponse {
            content: "Searching code, Markdown, and PDF, then reading PDF Page 2 latency spec.".to_string(),
            tool_calls: vec![
                LlmToolCallRequest {
                    call_id: "demo_c3".to_string(),
                    tool_name: "search_corpus".to_string(),
                    raw_arguments_json: r#"{"query":"TIMEOUT|RETRY|HMAC","include_pdfs":true}"#.to_string(),
                },
                LlmToolCallRequest {
                    call_id: "demo_c4".to_string(),
                    tool_name: "read_pdf_pages".to_string(),
                    raw_arguments_json: r#"{"source_path":"SECURITY_GATEWAY_SPEC.pdf","page":2,"start_line":1,"end_line":6}"#.to_string(),
                },
            ],
            usage: TokenUsage {
                prompt_tokens: 520,
                completion_tokens: 115,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
        LlmResponse {
            content: "Reading PDF Page 1 auth spec and ADR_004_RETRY_POLICY.md.".to_string(),
            tool_calls: vec![
                LlmToolCallRequest {
                    call_id: "demo_c5".to_string(),
                    tool_name: "read_pdf_pages".to_string(),
                    raw_arguments_json: r#"{"source_path":"SECURITY_GATEWAY_SPEC.pdf","page":1,"start_line":1,"end_line":6}"#.to_string(),
                },
                LlmToolCallRequest {
                    call_id: "demo_c6".to_string(),
                    tool_name: "read_file_lines".to_string(),
                    raw_arguments_json: r#"{"source_path":"ADR_004_RETRY_POLICY.md","start_line":1,"end_line":20}"#.to_string(),
                },
            ],
            usage: TokenUsage {
                prompt_tokens: 780,
                completion_tokens: 95,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
        LlmResponse {
            content: "Submitting premature draft before reading gateway_config.py.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "demo_c7".to_string(),
                tool_name: "submit_report".to_string(),
                raw_arguments_json: serde_json::to_string(&premature_report).unwrap_or_default(),
            }],
            usage: TokenUsage {
                prompt_tokens: 940,
                completion_tokens: 130,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
        LlmResponse {
            content: "Verifier rejected unread file; reading gateway_config.py next.".to_string(),
            tool_calls: vec![
                LlmToolCallRequest {
                    call_id: "demo_c8".to_string(),
                    tool_name: "read_file_lines".to_string(),
                    raw_arguments_json: r#"{"source_path":"gateway_config.py","start_line":1,"end_line":30}"#.to_string(),
                },
                LlmToolCallRequest {
                    call_id: "demo_c9".to_string(),
                    tool_name: "update_plan".to_string(),
                    raw_arguments_json: serde_json::to_string(&plan2_args).unwrap_or_default(),
                },
            ],
            usage: TokenUsage {
                prompt_tokens: 1120,
                completion_tokens: 150,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
        LlmResponse {
            content: "All code, ADR, and PDF citations verified; submitting ResearchReport.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "demo_c10".to_string(),
                tool_name: "submit_report".to_string(),
                raw_arguments_json: serde_json::to_string(&final_report).unwrap_or_default(),
            }],
            usage: TokenUsage {
                prompt_tokens: 1390,
                completion_tokens: 310,
            },
            model_name: "ratm-demo-scripted-v2".to_string(),
        },
    ])
}

/// Execute demo with planning, W5 worker crash + takeover, citation repair, and export.
pub async fn run_fault_recovery_demo(
    settings: &Settings,
    output_dir: &Path,
    corpus_dir: Option<&Path>,
) -> Result<DemoExecutionResult, DomainError> {
    let default_corpus = PathBuf::from("evals")
        .join("corpora")
        .join("corpus_02_mixed_docs_pdf");
    let target_corpus = corpus_dir.unwrap_or(&default_corpus);
    let target_corpus = target_corpus
        .canonicalize()
        .unwrap_or_else(|_| target_corpus.to_path_buf());
    ensure_corpus_02_assets(&target_corpus)?;

    let pool = SqlitePool::from_database_url(&settings.database_url)?;
    pool.ensure_ready()?;

    let clock = Arc::new(FakeClock::new(Some(Utc::now())));
    let repo = TaskRepository::new(pool, Some(clock.clone()), None);
    let service = TaskService::new(settings.clone(), repo.clone());

    let mut create_req = TaskCreate::new(
        "Cross-audit gateway_config.py, ADR_004_RETRY_POLICY.md, and SECURITY_GATEWAY_SPEC.pdf to identify all configuration drift and authentication defects with exact file line and PDF page citations.",
        target_corpus.to_string_lossy().to_string(),
    );
    create_req.model_name = "ratm-demo-scripted-v2".to_string();
    create_req.prompt_version = "research-v2".to_string();
    create_req.budget = TaskBudget::for_profile(TaskProfile::Standard);

    let created = service.submit_task(create_req, "cli").await?;

    let mock_llm = Arc::new(build_demo_scripted_llm());
    let faults = FaultInjector::new();
    faults.arm_crash_once(CrashPoint::W5AfterTool1Cp2BeforeTool2, false);
    let exec_engine = AgentExecutionEngine::new(
        settings.clone(),
        repo.clone(),
        mock_llm,
        EngineConfig {
            fault_injector: faults,
            ..EngineConfig::default()
        },
    );

    let lease_1 = repo
        .acquire_lease_for_task(&created.id, "worker-demo-1", settings.lease_seconds)
        .await?
        .ok_or_else(|| DomainError::Storage("Failed to acquire demo lease_1".to_string()))?;
    match exec_engine.execute_claimed_lease(&lease_1).await {
        Err(DomainError::SimulatedCrash(_)) => {}
        Ok(_) => {}
        Err(other) => return Err(other),
    }

    clock.advance_secs((settings.lease_seconds + 2) as f64);
    repo.reap_expired_leases("reaper:worker-demo-2").await?;
    let lease_2 = repo
        .acquire_lease_for_task(&created.id, "worker-demo-2", settings.lease_seconds)
        .await?
        .ok_or_else(|| DomainError::Storage("Failed to acquire demo lease_2".to_string()))?;
    let final_summary = exec_engine.execute_claimed_lease(&lease_2).await?;

    let bundle = assemble_trace_bundle(&final_summary.id, settings, &repo).await?;
    let (md_path, json_path) = export_report_bundle(&bundle, output_dir)?;
    let offline_verdict = verify_trace_bundle(&bundle, settings, None);

    Ok(DemoExecutionResult {
        task: final_summary,
        bundle,
        markdown_path: md_path,
        bundle_json_path: json_path,
        offline_verdict,
    })
}
