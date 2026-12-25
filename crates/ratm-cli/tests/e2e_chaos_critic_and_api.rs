//! End-to-end integration tests covering Track A/B evals, Layer-4 Critic, compaction,
//! HTTP Bearer auth + SSE, zero-key demo, and historical Python bundle verification.

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ratm_api::{AppBuilderOptions, build_app};
use ratm_domain::config::Settings;
use ratm_domain::enums::TaskStatus;
use ratm_domain::llm::{LlmResponse, LlmToolCallRequest};
use ratm_domain::models::{
    CitationAnchor, CriticCategory, CriticIssue, CriticSeverity, CriticVerdictKind, FindingItem,
    FindingSeverity, PlanItemStatus, ResearchPlan, ResearchReport, ResearchSubQuestion,
    TaskSummary,
};
use ratm_eval::benchmark::TrackBBenchmarkRunner;
use ratm_eval::chaos::TrackAChaosRunner;
use ratm_eval::demo::run_fault_recovery_demo;
use ratm_llm::mock::MockLlmProvider;
use ratm_reporting::bundle::verify_trace_bundle_json;
use ratm_runtime::context::{CommittedStepView, CommittedToolView, ContextPolicy, build_messages};
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_verification::critic::{
    AdversarialReportCritic, CriticSubmissionPayload, SUBMIT_CRITIC_VERDICT_TOOL_NAME,
};
use serde_json::json;
use tower::ServiceExt;

fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

#[tokio::test]
async fn track_a_all_8_chaos_windows_pass() {
    let summary = TrackAChaosRunner.run_all().await.expect("track a chaos");
    assert_eq!(summary.cases.len(), 8);
    for c in &summary.cases {
        assert!(c.passed, "Chaos case {} failed: {}", c.case_name, c.detail);
    }
    assert!(summary.all_passed());
}

#[tokio::test]
async fn track_b_ablation_and_critic_scorecard_match_expected_metrics() {
    let corpora = repo_root().join("evals/corpora");
    let runner = TrackBBenchmarkRunner::new(corpora, "mock".to_string(), None, None);
    let rows = runner
        .run_ablation_suite(true, true, 2)
        .await
        .expect("track b ablation");
    assert_eq!(rows.len(), 3);

    let baseline = &rows[0];
    assert_eq!(baseline.evidence_grade, "mock-scripted");
    assert!((baseline.citation_final_pass_rate - 0.0).abs() < f64::EPSILON);
    assert!((baseline.invalid_citation_escape_rate - 1.0).abs() < f64::EPSILON);

    let full = &rows[1];
    assert!((full.task_completion_rate - 1.0).abs() < f64::EPSILON);
    assert!((full.gold_finding_recall - 1.0).abs() < f64::EPSILON);
    assert!((full.citation_final_pass_rate - 1.0).abs() < f64::EPSILON);
    assert!((full.invalid_citation_escape_rate - 0.0).abs() < f64::EPSILON);
    assert!((full.resume_success_rate - 1.0).abs() < f64::EPSILON);

    let with_critic = &rows[2];
    assert!((with_critic.citation_final_pass_rate - 1.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn layer_4_critic_discards_unverified_nitpicks_and_keeps_disk_verified_counter_evidence() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().canonicalize().unwrap();
    std::fs::write(
        ws.join("config.py"),
        "TIMEOUT_MS = 1500\nENABLE_TLS = True\nMAX_RETRIES = 3\n",
    )
    .unwrap();
    let settings = Settings {
        allowed_workspace_roots: vec![ws.clone()],
        ..Settings::default()
    };
    let sandbox = WorkspaceSandbox::new(&ws, &settings, true).unwrap();

    let task = TaskSummary {
        id: "01TESTTASK0000000000000000".to_string(),
        status: TaskStatus::Running,
        cancel_requested: false,
        goal_prompt: "Audit config.py TLS and timeout settings".to_string(),
        workspace_root: ws.to_string_lossy().to_string(),
        lease_owner: Some("w1".to_string()),
        lease_epoch: 1,
        attempt_count: 0,
        resume_count: 0,
        uncertain_llm_calls: 0,
        validation_retry_count: 0,
        prompt_tokens: 100,
        completion_tokens: 50,
        model_name: "author-model-a".to_string(),
        prompt_version: "research-v2".to_string(),
        workspace_trusted: true,
        enable_critic: true,
        critic_model_name: Some("critic-model-b".to_string()),
        critic_verdict: None,
        research_plan: None,
        last_error_code: None,
        last_error_message: None,
        created_at: chrono::Utc::now(),
        started_at: Some(chrono::Utc::now()),
        finished_at: None,
    };

    let report = ResearchReport {
        summary: "Claims TLS is disabled in config.py without checking line 2.".to_string(),
        detailed_analysis: String::new(),
        findings: vec![FindingItem {
            title: "TLS claim".to_string(),
            claim: "Claims ENABLE_TLS is False in config.py.".to_string(),
            severity: FindingSeverity::High,
            citations: vec![CitationAnchor {
                source_path: "config.py".to_string(),
                page: None,
                start_line: 1,
                end_line: 2,
                quote_excerpt: "TIMEOUT_MS = 1500".to_string(),
            }],
        }],
        limitations: vec![],
    };

    // Critic reads config.py, submits 1 verified high-severity issue + 1 ungrounded paper-only nitpick
    let submission = CriticSubmissionPayload {
        verdict: CriticVerdictKind::Reject,
        summary: "Found real contradiction on line 2 plus one unverified nitpick.".to_string(),
        issues: vec![
            CriticIssue {
                severity: CriticSeverity::High,
                category: CriticCategory::ContradictingEvidence,
                finding_index: Some(0),
                source_path: "config.py".to_string(),
                page: None,
                start_line: 1,
                end_line: 3,
                counter_evidence_quote: "ENABLE_TLS = True".to_string(),
                explanation: "Line 2 explicitly sets ENABLE_TLS = True, contradicting the claim."
                    .to_string(),
            },
            CriticIssue {
                severity: CriticSeverity::High,
                category: CriticCategory::MissedDefect,
                finding_index: None,
                source_path: "unread_ghost.py".to_string(),
                page: None,
                start_line: 1,
                end_line: 2,
                counter_evidence_quote: "fabricated non-existent quote".to_string(),
                explanation: "Paper-only unverified complaint about unread file.".to_string(),
            },
        ],
    };

    let critic_llm = MockLlmProvider::from_responses(vec![
        LlmResponse {
            tool_calls: vec![LlmToolCallRequest {
                call_id: "cr1".to_string(),
                tool_name: "read_file_lines".to_string(),
                raw_arguments_json: r#"{"source_path":"config.py","start_line":1,"end_line":3}"#
                    .to_string(),
            }],
            ..LlmResponse::default()
        },
        LlmResponse {
            tool_calls: vec![LlmToolCallRequest {
                call_id: "cr2".to_string(),
                tool_name: SUBMIT_CRITIC_VERDICT_TOOL_NAME.to_string(),
                raw_arguments_json: serde_json::to_string(&submission).unwrap(),
            }],
            ..LlmResponse::default()
        },
    ]);

    let critic = AdversarialReportCritic::new(6, 15.0, None);
    let verdict = critic
        .interrogate(
            &task,
            &report,
            &sandbox,
            Some(&critic_llm),
            "critic-model-b",
            &[],
            None,
            false,
        )
        .await
        .expect("critic interrogate");

    assert_eq!(verdict.verdict, CriticVerdictKind::Reject);
    assert_eq!(verdict.issues.len(), 1);
    assert_eq!(verdict.discarded_unverified_issues, 1);
    assert!(!verdict.same_model_warning);
}

#[test]
fn progressive_context_compaction_pins_plan_and_preserves_latest_step_before_dropping_to_zero() {
    let plan = ResearchPlan {
        objective: "Analyze lock contention in cache_store.py".to_string(),
        sub_questions: vec![ResearchSubQuestion {
            id: "Q1".to_string(),
            question: "Is global lock held across await?".to_string(),
            status: PlanItemStatus::Verified,
            hypothesis: "Yes".to_string(),
            evidence_notes: "cache_store.py L20-L27".to_string(),
        }],
        next_actions: vec!["Submit report".to_string()],
        updated_at_step: 2,
    };
    let task = TaskSummary {
        id: "01CTX000000000000000000000".to_string(),
        status: TaskStatus::Running,
        cancel_requested: false,
        goal_prompt: "Audit cache_store.py".to_string(),
        workspace_root: "/tmp".to_string(),
        lease_owner: Some("w1".to_string()),
        lease_epoch: 1,
        attempt_count: 0,
        resume_count: 0,
        uncertain_llm_calls: 0,
        validation_retry_count: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        model_name: "mock".to_string(),
        prompt_version: "research-v2".to_string(),
        workspace_trusted: true,
        enable_critic: false,
        critic_model_name: None,
        critic_verdict: None,
        research_plan: Some(plan),
        last_error_code: None,
        last_error_message: None,
        created_at: chrono::Utc::now(),
        started_at: None,
        finished_at: None,
    };

    let big_body = "x".repeat(6_000);
    let steps: Vec<CommittedStepView> = (1..=4)
        .map(|seq| CommittedStepView {
            step_seq: seq,
            assistant_content: format!("Step {seq}"),
            tool_calls: vec![LlmToolCallRequest {
                call_id: format!("c{seq}"),
                tool_name: "read_file_lines".to_string(),
                raw_arguments_json: r#"{"source_path":"a.py","start_line":1,"end_line":50}"#
                    .to_string(),
            }],
            tool_results: vec![CommittedToolView {
                tool_call_id: format!("c{seq}"),
                tool_name: "read_file_lines".to_string(),
                result_text: big_body.clone(),
                evidence: None,
            }],
        })
        .collect();

    let built = build_messages(
        &task,
        &steps,
        ContextPolicy {
            max_context_tokens: 2_500,
            soft_fold_ratio: 0.75,
            keep_recent_steps: 3,
            max_tool_result_chars: 16_384,
        },
        "research-v2",
    );

    assert!(built.folded_tool_count >= 2);
    assert!(built.effective_keep_recent_steps >= 1);
    assert!(built.messages[1].content.contains("<active_research_plan>"));
}

#[tokio::test]
async fn http_api_enforces_bearer_auth_sandbox_and_idempotency() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("allowed");
    std::fs::create_dir_all(&ws).unwrap();
    let settings = Settings {
        database_url: format!("sqlite:///{}", tmp.path().join("api.db").display()),
        allowed_workspace_roots: vec![ws.clone()],
        api_token: "secret-test-token".to_string(),
        require_api_auth: true,
        ..Settings::default()
    };
    let built = build_app(AppBuilderOptions::new(settings)).expect("build_app");
    let app = built.router.clone();

    // Missing Bearer token -> 401
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Sandbox escape -> 403
    let resp_403 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tasks")
                .header("Authorization", "Bearer secret-test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({
                        "goal_prompt": "Audit outside allowed workspace root directory",
                        "workspace_root": "/tmp",
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_403.status(), StatusCode::FORBIDDEN);

    // Valid submit with Idempotency-Key -> 201
    let create_body = serde_json::to_string(&json!({
        "goal_prompt": "Audit allowed workspace for defects and bugs",
        "workspace_root": ws.to_string_lossy(),
    }))
    .unwrap();
    let resp_201 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tasks")
                .header("Authorization", "Bearer secret-test-token")
                .header("Idempotency-Key", "k1")
                .header("Content-Type", "application/json")
                .body(Body::from(create_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_201.status(), StatusCode::CREATED);

    // Conflicting Idempotency-Key payload -> 409
    let resp_409 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tasks")
                .header("Authorization", "Bearer secret-test-token")
                .header("Idempotency-Key", "k1")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({
                        "goal_prompt": "Completely different prompt with same idempotency key",
                        "workspace_root": ws.to_string_lossy(),
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_409.status(), StatusCode::CONFLICT);

    built.shutdown().await;
}

#[tokio::test]
async fn zero_key_demo_runs_w5_recovery_and_verifies_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = Settings {
        database_url: format!("sqlite:///{}", tmp.path().join("demo.db").display()),
        ..Settings::default()
    };
    let corpus = repo_root().join("evals/corpora/corpus_02_mixed_docs_pdf");
    let res = run_fault_recovery_demo(&settings, &tmp.path().join("reports"), Some(&corpus))
        .await
        .expect("run demo");

    assert_eq!(res.task.status, TaskStatus::Completed);
    assert_eq!(res.task.lease_epoch, 2);
    assert_eq!(res.task.resume_count, 1);
    assert_eq!(res.task.validation_retry_count, 1);
    assert!(res.offline_verdict.passed());
    assert!(res.markdown_path.is_file());
    assert!(res.bundle_json_path.is_file());
}

#[test]
fn historical_python_exported_trace_bundle_verifies_cleanly_in_rust() {
    let historical = repo_root().join("reports/01MA1Q8DJ0SFQXMJDTKG1YECEH/trace_bundle.json");
    if !historical.is_file() {
        return;
    }
    let raw = std::fs::read_to_string(&historical).expect("read historical bundle");
    let settings = Settings::default();
    let (bundle, verdict) =
        verify_trace_bundle_json(&raw, &settings, None).expect("verify historical bundle");
    assert_eq!(bundle.task.id, "01MA1Q8DJ0SFQXMJDTKG1YECEH");
    assert!(
        verdict.passed(),
        "Historical Python bundle failed Rust verification: {:?}",
        verdict.violations
    );
}
