//! Track B pinned golden corpora benchmark & multi-run ablation harness.

use std::path::PathBuf;
use std::sync::Arc;

use ratm_domain::clock::FakeClock;
use ratm_domain::config::Settings;
use ratm_domain::enums::TaskStatus;
use ratm_domain::errors::DomainError;
use ratm_domain::faults::{CrashPoint, FaultInjector};
use ratm_domain::llm::{LlmProvider, LlmResponse, LlmToolCallRequest, TokenUsage};
use ratm_domain::models::{
    CitationAnchor, CriticVerdictKind, FindingItem, FindingSeverity, ResearchReport, TaskCreate,
};
use ratm_llm::cassette::{CassetteLlmProvider, CassetteMode};
use ratm_llm::factory::{create_critic_llm_provider, create_llm_provider};
use ratm_llm::mock::MockLlmProvider;
use ratm_runtime::engine::{AgentExecutionEngine, EngineConfig};
use ratm_storage::{SqlitePool, TaskRepository};
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_verification::critic::{CriticSubmissionPayload, SUBMIT_CRITIC_VERDICT_TOOL_NAME};
use ratm_verification::verifier::CitationIntegrityVerifier;
use serde::{Deserialize, Serialize};

use crate::demo::ensure_corpus_02_assets;

/// Single planted issue or contradiction inside a pinned benchmark corpus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoldFindingSpec {
    pub finding_id: String,
    pub expected_path: String,
    pub min_line: i64,
    pub max_line: i64,
    pub required_keywords: Vec<String>,
}

/// Single benchmark task definition loaded from `evals/corpora/gold_tasks.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoldBenchmarkTask {
    pub task_id: String,
    pub corpus_id: String,
    pub goal_prompt: String,
    pub gold_findings: Vec<GoldFindingSpec>,
}

/// Quantitative metrics for one configuration slice in an ablation scorecard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AblationMetricsRow {
    pub config_label: String,
    pub evidence_grade: String,
    pub runs: usize,
    pub verifier_enabled: bool,
    pub checkpoint_resume_enabled: bool,
    pub critic_enabled: bool,
    pub task_completion_rate: f64,
    pub gold_finding_recall: f64,
    pub citation_first_pass_rate: f64,
    pub citation_final_pass_rate: f64,
    pub invalid_citation_escape_rate: f64,
    pub critic_rejection_rate: f64,
    pub resume_success_rate: f64,
    pub median_steps: f64,
    pub steps_spread: String,
    pub median_total_tokens: f64,
    pub tokens_spread: String,
}

/// Compute deterministic recall fraction `[0.0, 1.0]` over planted `GoldFindingSpec`s.
#[must_use]
pub fn score_report_against_gold(
    report: &ResearchReport,
    gold_findings: &[GoldFindingSpec],
) -> f64 {
    if gold_findings.is_empty() {
        return 1.0;
    }
    let mut matched = 0usize;
    for gold in gold_findings {
        let found = report.findings.iter().any(|item| {
            let combined = format!("{} {}", item.title, item.claim).to_ascii_lowercase();
            let keywords_ok = gold
                .required_keywords
                .iter()
                .all(|kw| combined.contains(&kw.to_ascii_lowercase()));
            let span_ok = item.citations.iter().any(|c| {
                c.source_path == gold.expected_path
                    && !(c.end_line < gold.min_line || c.start_line > gold.max_line)
            });
            keywords_ok && span_ok
        });
        if found {
            matched += 1;
        }
    }
    matched as f64 / gold_findings.len() as f64
}

fn median_i64(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] + sorted[mid]) as f64 / 2.0
    }
}

/// Executes `gold_tasks.jsonl` across mock/live/record/replay modes and ablation toggles.
pub struct TrackBBenchmarkRunner {
    corpora_root: PathBuf,
    custom_llm: Option<Arc<dyn LlmProvider>>,
    custom_critic_llm: Option<Arc<dyn LlmProvider>>,
    mode: String,
    cassette_dir: PathBuf,
    settings: Settings,
}

impl TrackBBenchmarkRunner {
    #[must_use]
    pub fn new(
        corpora_root: PathBuf,
        mode: String,
        cassette_dir: Option<PathBuf>,
        settings: Option<Settings>,
    ) -> Self {
        Self {
            corpora_root: corpora_root.canonicalize().unwrap_or(corpora_root),
            custom_llm: None,
            custom_critic_llm: None,
            mode,
            cassette_dir: cassette_dir.unwrap_or_else(|| PathBuf::from("evals/cassettes")),
            settings: settings.unwrap_or_default(),
        }
    }

    pub fn load_gold_tasks(&self) -> Result<Vec<GoldBenchmarkTask>, DomainError> {
        let manifest = self.corpora_root.join("gold_tasks.jsonl");
        if !manifest.is_file() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&manifest)
            .map_err(|e| DomainError::fatal("BENCH_IO_ERROR", e.to_string()))?;
        let mut tasks = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let parsed: GoldBenchmarkTask = serde_json::from_str(trimmed)
                    .map_err(|e| DomainError::fatal("BENCH_PARSE_ERROR", e.to_string()))?;
                tasks.push(parsed);
            }
        }
        Ok(tasks)
    }

    fn evidence_grade(&self) -> &'static str {
        match self.mode.as_str() {
            "replay" => "cassette-replay",
            "live" | "record" => "live-measured",
            _ => "mock-scripted",
        }
    }

    fn resolve_provider_for_task(&self, corpus_id: &str) -> Arc<dyn LlmProvider> {
        if let Some(ref custom) = self.custom_llm {
            return custom.clone();
        }
        match self.mode.as_str() {
            "mock" => Arc::new(Self::build_default_ablation_script(corpus_id)),
            "replay" => Arc::new(CassetteLlmProvider::new(
                self.cassette_dir.join(corpus_id),
                CassetteMode::Replay,
                None,
            )),
            "record" => Arc::new(CassetteLlmProvider::new(
                self.cassette_dir.join(corpus_id),
                CassetteMode::Record,
                Some(create_llm_provider(&self.settings)),
            )),
            _ => create_llm_provider(&self.settings),
        }
    }

    fn resolve_critic_provider(&self, corpus_id: &str) -> Option<Arc<dyn LlmProvider>> {
        if let Some(ref custom) = self.custom_critic_llm {
            return Some(custom.clone());
        }
        match self.mode.as_str() {
            "mock" => {
                let pass_payload = CriticSubmissionPayload {
                    verdict: CriticVerdictKind::Pass,
                    summary: format!(
                        "Independent mock critic verified grounded findings in {corpus_id}."
                    ),
                    issues: Vec::new(),
                };
                Some(Arc::new(MockLlmProvider::from_responses(vec![
                    LlmResponse {
                        tool_calls: vec![LlmToolCallRequest {
                            call_id: format!("crit_{corpus_id}"),
                            tool_name: SUBMIT_CRITIC_VERDICT_TOOL_NAME.to_string(),
                            raw_arguments_json: serde_json::to_string(&pass_payload)
                                .unwrap_or_default(),
                        }],
                        ..LlmResponse::default()
                    },
                ])))
            }
            "replay" => {
                let critic_dir = self.cassette_dir.join(corpus_id).join("critic");
                if critic_dir.is_dir() {
                    Some(Arc::new(CassetteLlmProvider::new(
                        critic_dir,
                        CassetteMode::Replay,
                        None,
                    )))
                } else {
                    None
                }
            }
            "record" => create_critic_llm_provider(&self.settings).map(|up| {
                Arc::new(CassetteLlmProvider::new(
                    self.cassette_dir.join(corpus_id).join("critic"),
                    CassetteMode::Record,
                    Some(up),
                )) as Arc<dyn LlmProvider>
            }),
            _ => create_critic_llm_provider(&self.settings),
        }
    }

    fn build_default_ablation_script(corpus_id: &str) -> MockLlmProvider {
        if corpus_id == "corpus_02_mixed_docs_pdf" {
            let bad = ResearchReport {
                summary: "Initial draft citing gateway_config.py before reading disk files."
                    .to_string(),
                detailed_analysis: String::new(),
                findings: vec![FindingItem {
                    title: "Unverified timeout drift".to_string(),
                    claim: "Timeout appears misconfigured in gateway_config.py.".to_string(),
                    severity: FindingSeverity::High,
                    citations: vec![CitationAnchor {
                        source_path: "gateway_config.py".to_string(),
                        page: None,
                        start_line: 5,
                        end_line: 7,
                        quote_excerpt: "fabricated_unread_timeout_setting = 99999".to_string(),
                    }],
                }],
                limitations: vec![],
            };
            let good = ResearchReport {
                summary: "Verified cross-document audit of corpus_02_mixed_docs_pdf across PDF, ADR, and Python gateway config.".to_string(),
                detailed_analysis: String::new(),
                findings: vec![
                    FindingItem {
                        title: "Disabled HMAC verification violates PDF security specification".to_string(),
                        claim: "SECURITY_GATEWAY_SPEC.pdf mandates VERIFY_INTERNAL_HMAC = True for internal HMAC authentication.".to_string(),
                        severity: FindingSeverity::High,
                        citations: vec![CitationAnchor {
                            source_path: "SECURITY_GATEWAY_SPEC.pdf".to_string(),
                            page: Some(1),
                            start_line: 3,
                            end_line: 5,
                            quote_excerpt: "Runtime config MUST enforce VERIFY_INTERNAL_HMAC = True in all builds.".to_string(),
                        }],
                    },
                    FindingItem {
                        title: "30,000 ms upstream timeout violates 1500 ms SLA".to_string(),
                        claim: "gateway_config.py sets UPSTREAM_TIMEOUT_MS = 30_000 instead of the 1500 ms PDF budget.".to_string(),
                        severity: FindingSeverity::High,
                        citations: vec![CitationAnchor {
                            source_path: "gateway_config.py".to_string(),
                            page: None,
                            start_line: 5,
                            end_line: 7,
                            quote_excerpt: "UPSTREAM_TIMEOUT_MS = 30_000".to_string(),
                        }],
                    },
                    FindingItem {
                        title: "Retry policy exceeds ADR-004 max retry limit".to_string(),
                        claim: "ADR-004 caps retries at MAX_RETRY_ATTEMPTS = 3 with jitter.".to_string(),
                        severity: FindingSeverity::High,
                        citations: vec![CitationAnchor {
                            source_path: "ADR_004_RETRY_POLICY.md".to_string(),
                            page: None,
                            start_line: 8,
                            end_line: 12,
                            quote_excerpt: "MUST enforce `MAX_RETRY_ATTEMPTS = 3` with exponential backoff and full jitter.".to_string(),
                        }],
                    },
                ],
                limitations: vec![],
            };
            return MockLlmProvider::from_responses(vec![
                LlmResponse {
                    tool_calls: vec![LlmToolCallRequest {
                        call_id: "c2_b1".to_string(),
                        tool_name: "submit_report".to_string(),
                        raw_arguments_json: serde_json::to_string(&bad).unwrap_or_default(),
                    }],
                    usage: TokenUsage { prompt_tokens: 160, completion_tokens: 70 },
                    ..LlmResponse::default()
                },
                LlmResponse {
                    tool_calls: vec![
                        LlmToolCallRequest {
                            call_id: "c2_b2".to_string(),
                            tool_name: "read_pdf_pages".to_string(),
                            raw_arguments_json: r#"{"source_path":"SECURITY_GATEWAY_SPEC.pdf","page":1,"start_line":1,"end_line":6}"#.to_string(),
                        },
                        LlmToolCallRequest {
                            call_id: "c2_b3".to_string(),
                            tool_name: "read_file_lines".to_string(),
                            raw_arguments_json: r#"{"source_path":"gateway_config.py","start_line":1,"end_line":20}"#.to_string(),
                        },
                        LlmToolCallRequest {
                            call_id: "c2_b4".to_string(),
                            tool_name: "read_file_lines".to_string(),
                            raw_arguments_json: r#"{"source_path":"ADR_004_RETRY_POLICY.md","start_line":1,"end_line":15}"#.to_string(),
                        },
                    ],
                    usage: TokenUsage { prompt_tokens: 260, completion_tokens: 85 },
                    ..LlmResponse::default()
                },
                LlmResponse {
                    tool_calls: vec![LlmToolCallRequest {
                        call_id: "c2_b5".to_string(),
                        tool_name: "submit_report".to_string(),
                        raw_arguments_json: serde_json::to_string(&good).unwrap_or_default(),
                    }],
                    usage: TokenUsage { prompt_tokens: 420, completion_tokens: 140 },
                    ..LlmResponse::default()
                },
            ]);
        }

        if corpus_id == "corpus_03_pinned_oss" {
            let bad = ResearchReport {
                summary: "Initial unverified draft citing cache_store.py without reading lines."
                    .to_string(),
                detailed_analysis: String::new(),
                findings: vec![FindingItem {
                    title: "Potential cache lock issue".to_string(),
                    claim: "Cache lock might block concurrent callers.".to_string(),
                    severity: FindingSeverity::Medium,
                    citations: vec![CitationAnchor {
                        source_path: "cache_store.py".to_string(),
                        page: None,
                        start_line: 15,
                        end_line: 20,
                        quote_excerpt: "fabricated_unread_cache_lock_holder = True".to_string(),
                    }],
                }],
                limitations: vec![],
            };
            let good = ResearchReport {
                summary: "Verified concurrency audit of corpus_03_pinned_oss identifying global lock held across loader await and unbounded zero-backoff retry queue.".to_string(),
                detailed_analysis: String::new(),
                findings: vec![
                    FindingItem {
                        title: "Global asyncio lock held across slow upstream loader await".to_string(),
                        claim: "AsyncTTLCache holds self._lock while awaiting loader(key), serializing independent cache misses.".to_string(),
                        severity: FindingSeverity::High,
                        citations: vec![CitationAnchor {
                            source_path: "cache_store.py".to_string(),
                            page: None,
                            start_line: 20,
                            end_line: 27,
                            quote_excerpt: "fresh_value = await loader(key)".to_string(),
                        }],
                    },
                    FindingItem {
                        title: "Unbounded retry queue and zero-backoff hot spin loop".to_string(),
                        claim: "RetryDispatcher uses an unbounded Queue(maxsize=0) and retries with zero backoff via asyncio.sleep(0).".to_string(),
                        severity: FindingSeverity::High,
                        citations: vec![CitationAnchor {
                            source_path: "retry_worker.py".to_string(),
                            page: None,
                            start_line: 13,
                            end_line: 26,
                            quote_excerpt: "await asyncio.sleep(0)".to_string(),
                        }],
                    },
                ],
                limitations: vec![],
            };
            return MockLlmProvider::from_responses(vec![
                LlmResponse {
                    tool_calls: vec![LlmToolCallRequest {
                        call_id: "c3_b1".to_string(),
                        tool_name: "submit_report".to_string(),
                        raw_arguments_json: serde_json::to_string(&bad).unwrap_or_default(),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 155,
                        completion_tokens: 70,
                    },
                    ..LlmResponse::default()
                },
                LlmResponse {
                    tool_calls: vec![
                        LlmToolCallRequest {
                            call_id: "c3_b2".to_string(),
                            tool_name: "read_file_lines".to_string(),
                            raw_arguments_json:
                                r#"{"source_path":"cache_store.py","start_line":1,"end_line":30}"#
                                    .to_string(),
                        },
                        LlmToolCallRequest {
                            call_id: "c3_b3".to_string(),
                            tool_name: "read_file_lines".to_string(),
                            raw_arguments_json:
                                r#"{"source_path":"retry_worker.py","start_line":1,"end_line":30}"#
                                    .to_string(),
                        },
                    ],
                    usage: TokenUsage {
                        prompt_tokens: 240,
                        completion_tokens: 75,
                    },
                    ..LlmResponse::default()
                },
                LlmResponse {
                    tool_calls: vec![LlmToolCallRequest {
                        call_id: "c3_b4".to_string(),
                        tool_name: "submit_report".to_string(),
                        raw_arguments_json: serde_json::to_string(&good).unwrap_or_default(),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 360,
                        completion_tokens: 120,
                    },
                    ..LlmResponse::default()
                },
            ]);
        }

        let bad_draft = ResearchReport {
            summary: "Initial draft citing db_client.py before reading the actual lines."
                .to_string(),
            detailed_analysis: String::new(),
            findings: vec![FindingItem {
                title: "SQL injection in execute_user_lookup".to_string(),
                claim: "Raw SQL string formatting allows SQL injection in db_client.py."
                    .to_string(),
                severity: FindingSeverity::High,
                citations: vec![CitationAnchor {
                    source_path: "db_client.py".to_string(),
                    page: None,
                    start_line: 10,
                    end_line: 14,
                    quote_excerpt: "fabricated_quote_never_read_from_disk = True".to_string(),
                }],
            }],
            limitations: vec![],
        };
        let repaired = ResearchReport {
            summary: "Verified audit of corpus_01_mini_service identifying SQL injection and token leak.".to_string(),
            detailed_analysis: String::new(),
            findings: vec![
                FindingItem {
                    title: "SQL injection via f-string query construction".to_string(),
                    claim: "execute_user_lookup interpolates username directly into SQL text.".to_string(),
                    severity: FindingSeverity::High,
                    citations: vec![CitationAnchor {
                        source_path: "db_client.py".to_string(),
                        page: None,
                        start_line: 7,
                        end_line: 11,
                        quote_excerpt: r#"query = f"SELECT id, role FROM accounts WHERE username = '{username}'""#.to_string(),
                    }],
                },
                FindingItem {
                    title: "Hardcoded fallback bearer token and missing HTTP timeout".to_string(),
                    claim: "forward_payload embeds a hardcoded secret token and disables timeout.".to_string(),
                    severity: FindingSeverity::High,
                    citations: vec![CitationAnchor {
                        source_path: "http_gateway.py".to_string(),
                        page: None,
                        start_line: 5,
                        end_line: 10,
                        quote_excerpt: r#"FALLBACK_BEARER_TOKEN = "hardcoded-prod-fallback-7788""#.to_string(),
                    }],
                },
            ],
            limitations: vec![],
        };
        MockLlmProvider::from_responses(vec![
            LlmResponse {
                tool_calls: vec![LlmToolCallRequest {
                    call_id: "b1".to_string(),
                    tool_name: "submit_report".to_string(),
                    raw_arguments_json: serde_json::to_string(&bad_draft).unwrap_or_default(),
                }],
                usage: TokenUsage {
                    prompt_tokens: 150,
                    completion_tokens: 70,
                },
                ..LlmResponse::default()
            },
            LlmResponse {
                tool_calls: vec![
                    LlmToolCallRequest {
                        call_id: "b2".to_string(),
                        tool_name: "read_file_lines".to_string(),
                        raw_arguments_json:
                            r#"{"source_path":"db_client.py","start_line":1,"end_line":20}"#
                                .to_string(),
                    },
                    LlmToolCallRequest {
                        call_id: "b3".to_string(),
                        tool_name: "read_file_lines".to_string(),
                        raw_arguments_json:
                            r#"{"source_path":"http_gateway.py","start_line":1,"end_line":20}"#
                                .to_string(),
                    },
                ],
                usage: TokenUsage {
                    prompt_tokens: 220,
                    completion_tokens: 65,
                },
                ..LlmResponse::default()
            },
            LlmResponse {
                tool_calls: vec![LlmToolCallRequest {
                    call_id: "b4".to_string(),
                    tool_name: "submit_report".to_string(),
                    raw_arguments_json: serde_json::to_string(&repaired).unwrap_or_default(),
                }],
                usage: TokenUsage {
                    prompt_tokens: 340,
                    completion_tokens: 110,
                },
                ..LlmResponse::default()
            },
        ])
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_slice(
        &self,
        label: &str,
        tasks: &[GoldBenchmarkTask],
        verifier_enabled: bool,
        inject_crash_and_resume: bool,
        enable_critic: bool,
        runs: usize,
    ) -> Result<AblationMetricsRow, DomainError> {
        let mut completions = 0usize;
        let mut recalls: Vec<f64> = Vec::new();
        let mut first_pass_ok = 0usize;
        let mut final_citation_valid = 0usize;
        let mut escaped_invalid = 0usize;
        let mut critic_rejections = 0usize;
        let mut resumes_succeeded = 0usize;
        let mut step_counts: Vec<i64> = Vec::new();
        let mut token_counts: Vec<i64> = Vec::new();
        let verifier = CitationIntegrityVerifier;
        let total_trials = (tasks.len() * runs).max(1) as f64;

        let tmp =
            tempfile::tempdir().map_err(|e| DomainError::fatal("BENCH_IO_ERROR", e.to_string()))?;
        let db_url = format!("sqlite:///{}", tmp.path().join("bench.db").display());
        let pool = SqlitePool::from_database_url(&db_url)?;
        pool.ensure_ready()?;

        let clock = Arc::new(FakeClock::new(None));
        let repo = TaskRepository::new(pool, Some(clock.clone()), None);
        let mut settings = self.settings.clone();
        settings.allowed_workspace_roots = vec![self.corpora_root.clone()];

        for run_idx in 0..runs {
            for gt in tasks {
                let corpus_dir = self.corpora_root.join(&gt.corpus_id);
                if gt.corpus_id == "corpus_02_mixed_docs_pdf" {
                    ensure_corpus_02_assets(&corpus_dir)?;
                }
                let provider = self.resolve_provider_for_task(&gt.corpus_id);
                let critic_provider = if enable_critic {
                    self.resolve_critic_provider(&gt.corpus_id)
                } else {
                    None
                };
                let faults = FaultInjector::new();
                if inject_crash_and_resume {
                    faults.arm_crash_once(CrashPoint::W5AfterTool1Cp2BeforeTool2, false);
                }

                let exec_engine = AgentExecutionEngine::new(
                    settings.clone(),
                    repo.clone(),
                    provider,
                    EngineConfig {
                        critic_llm_provider: critic_provider,
                        fault_injector: faults,
                        verifier_enabled,
                        ..EngineConfig::default()
                    },
                );

                let mut req = TaskCreate::new(
                    gt.goal_prompt.clone(),
                    corpus_dir.to_string_lossy().to_string(),
                );
                req.model_name = settings.openai_model.clone();
                req.enable_critic = enable_critic;
                req.critic_model_name = if enable_critic {
                    Some(if settings.critic_model.is_empty() {
                        "eval-critic-v1".to_string()
                    } else {
                        settings.critic_model.clone()
                    })
                } else {
                    None
                };

                let created = repo.create_task(req, "bench").await?;
                let lease = repo
                    .acquire_lease_for_task(&created.id, &format!("bench-r{run_idx}-w1"), 30)
                    .await?
                    .expect("bench lease");

                let summary = match exec_engine.execute_claimed_lease(&lease).await {
                    Ok(s) => s,
                    Err(DomainError::SimulatedCrash(_)) => {
                        clock.advance_secs(31.0);
                        repo.reap_expired_leases("bench-reaper").await?;
                        let lease_resumed = repo
                            .acquire_lease_for_task(
                                &created.id,
                                &format!("bench-r{run_idx}-w2"),
                                30,
                            )
                            .await?
                            .expect("bench resumed lease");
                        exec_engine.execute_claimed_lease(&lease_resumed).await?
                    }
                    Err(other) => return Err(other),
                };

                let steps = repo.load_steps(&created.id).await?;
                step_counts.push(steps.len() as i64);
                token_counts.push(summary.prompt_tokens + summary.completion_tokens);
                if summary
                    .critic_verdict
                    .as_ref()
                    .is_some_and(|cv| cv.verdict == CriticVerdictKind::Reject)
                {
                    critic_rejections += 1;
                }

                if summary.status == TaskStatus::Completed {
                    completions += 1;
                    if summary.resume_count > 0 {
                        resumes_succeeded += 1;
                    }
                    let raw_report = repo.get_final_report(&created.id).await?.expect("report");
                    let parsed: ResearchReport = serde_json::from_value(raw_report.clone())
                        .map_err(|e| DomainError::Storage(e.to_string()))?;
                    recalls.push(score_report_against_gold(&parsed, &gt.gold_findings));

                    let read_ev: Vec<_> = steps
                        .iter()
                        .flat_map(|s| s.tools.iter())
                        .filter_map(|tr| tr.evidence_meta.clone())
                        .collect();
                    let pdf_snapshots = repo.load_pdf_snapshots(&created.id).await?;
                    let sandbox = WorkspaceSandbox::new(&corpus_dir, &settings, true)?;
                    let audit_verdict = verifier.verify(
                        &serde_json::to_string(&raw_report).unwrap_or_default(),
                        &read_ev,
                        &sandbox,
                        Some(&pdf_snapshots),
                    );
                    if audit_verdict.passed() {
                        final_citation_valid += 1;
                        if summary.validation_retry_count == 0 {
                            first_pass_ok += 1;
                        }
                    } else {
                        escaped_invalid += 1;
                    }
                } else {
                    recalls.push(0.0);
                }
            }
        }

        let step_min = step_counts.iter().copied().min().unwrap_or(0);
        let step_max = step_counts.iter().copied().max().unwrap_or(0);
        let tok_min = token_counts.iter().copied().min().unwrap_or(0);
        let tok_max = token_counts.iter().copied().max().unwrap_or(0);

        Ok(AblationMetricsRow {
            config_label: label.to_string(),
            evidence_grade: self.evidence_grade().to_string(),
            runs,
            verifier_enabled,
            checkpoint_resume_enabled: inject_crash_and_resume,
            critic_enabled: enable_critic,
            task_completion_rate: completions as f64 / total_trials,
            gold_finding_recall: recalls.iter().sum::<f64>() / total_trials,
            citation_first_pass_rate: first_pass_ok as f64 / total_trials,
            citation_final_pass_rate: final_citation_valid as f64 / total_trials,
            invalid_citation_escape_rate: escaped_invalid as f64 / total_trials,
            critic_rejection_rate: critic_rejections as f64 / total_trials,
            resume_success_rate: if inject_crash_and_resume {
                resumes_succeeded as f64 / total_trials
            } else {
                1.0
            },
            median_steps: median_i64(&step_counts),
            steps_spread: format!("{step_min}-{step_max}"),
            median_total_tokens: median_i64(&token_counts),
            tokens_spread: format!("{tok_min}-{tok_max}"),
        })
    }

    pub async fn run_ablation_suite(
        &self,
        include_ablations: bool,
        include_critic_ablation: bool,
        runs: usize,
    ) -> Result<Vec<AblationMetricsRow>, DomainError> {
        let tasks = self.load_gold_tasks()?;
        let mut rows = Vec::new();
        if include_ablations {
            rows.push(
                self.run_slice("Baseline (Verifier OFF)", &tasks, false, false, false, runs)
                    .await?,
            );
        }
        rows.push(
            self.run_slice(
                "Full RATM (3-Layer Verifier ON + W5 Crash Resume)",
                &tasks,
                true,
                true,
                false,
                runs,
            )
            .await?,
        );
        if include_critic_ablation {
            rows.push(
                self.run_slice(
                    "Full RATM + Layer-4 Adversarial Critic",
                    &tasks,
                    true,
                    true,
                    true,
                    runs,
                )
                .await?,
            );
        }
        Ok(rows)
    }

    #[must_use]
    pub fn format_markdown_scorecard(rows: &[AblationMetricsRow]) -> String {
        let mut lines = vec![
            "| Configuration | Evidence | Runs | Completion | Gold Recall | Citation Pass | Invalid Escape | Resume OK | Median Steps (Range) | Median Tokens (Range) |".to_string(),
            "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |".to_string(),
        ];
        for r in rows {
            lines.push(format!(
                "| {} | `{}` | {} | {:.0}% | {:.0}% | {:.0}% | {:.0}% | {:.0}% | {:.1} ({}) | {:.0} ({}) |",
                r.config_label,
                r.evidence_grade,
                r.runs,
                r.task_completion_rate * 100.0,
                r.gold_finding_recall * 100.0,
                r.citation_final_pass_rate * 100.0,
                r.invalid_citation_escape_rate * 100.0,
                r.resume_success_rate * 100.0,
                r.median_steps,
                r.steps_spread,
                r.median_total_tokens,
                r.tokens_spread
            ));
        }
        lines.join("\n")
    }
}
