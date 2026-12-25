//! Single-agent two-phase checkpoint execution engine across W1-W7 crash boundaries.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use ratm_domain::config::Settings;
use ratm_domain::enums::{StepPhase, ToolExecutionStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::faults::{CrashPoint, FaultInjector};
use ratm_domain::llm::{LlmProvider, LlmResponse, LlmToolCallRequest};
use ratm_domain::models::{CriticVerdict, EvidenceMeta, ResearchReport, TaskSummary};
use ratm_storage::{
    ClaimedLease, FinalizeSubmitParams, PdfSnapshotInput, PersistedStepRecord, PersistedToolRecord,
    PlannedToolCallInput, TaskRepository,
};
use ratm_tools::base::{ReadOnlyCorpusTool, execute_tool_isolated};
use ratm_tools::plan_tool::{UPDATE_PLAN_TOOL_NAME, parse_update_plan_args, strip_json_fences};
use ratm_tools::registry::ToolRegistry;
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_tools::submit_tool::SUBMIT_REPORT_TOOL_NAME;
use ratm_verification::critic::AdversarialReportCritic;
use ratm_verification::verifier::{CitationIntegrityVerifier, unwrap_report_json};
use serde_json::{Value, json};

use crate::context::{CommittedStepView, CommittedToolView, ContextPolicy, build_messages};

fn steps_to_committed_views(steps: &[PersistedStepRecord]) -> Vec<CommittedStepView> {
    let mut views = Vec::new();
    for step in steps {
        if step.phase != StepPhase::StepCompleted {
            continue;
        }
        let Some(ref llm_val) = step.llm_response_json else {
            continue;
        };
        let Ok(parsed_resp) = serde_json::from_value::<LlmResponse>(llm_val.clone()) else {
            continue;
        };
        let mut tool_views = Vec::with_capacity(step.tools.len());
        for tr in &step.tools {
            let text_out = if tr.status == ToolExecutionStatus::Succeeded {
                tr.result_json
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok())
                    .unwrap_or_else(|| "{}".to_string())
            } else {
                tr.error_message
                    .clone()
                    .unwrap_or_else(|| "Tool execution failed.".to_string())
            };
            tool_views.push(CommittedToolView {
                tool_call_id: tr.tool_call_id.clone(),
                tool_name: tr.tool_name.clone(),
                result_text: text_out,
                evidence: tr.evidence_meta.clone(),
            });
        }
        views.push(CommittedStepView {
            step_seq: step.step_seq,
            assistant_content: parsed_resp.content,
            tool_calls: parsed_resp.tool_calls,
            tool_results: tool_views,
        });
    }
    views
}

fn collect_read_evidence(steps: &[PersistedStepRecord]) -> Vec<EvidenceMeta> {
    let mut items = Vec::new();
    for step in steps {
        for tr in &step.tools {
            if tr.status == ToolExecutionStatus::Succeeded
                && let Some(ref ev) = tr.evidence_meta
            {
                items.push(ev.clone());
            }
        }
    }
    items
}

/// Real-time tool activity notification emitted by `AgentExecutionEngine` for live observability.
#[derive(Debug, Clone)]
pub struct RuntimeToolActivity {
    pub task_id: String,
    pub workspace_root: String,
    pub tool_name: String,
    pub phase: &'static str,
    pub source_path: Option<String>,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub query: Option<String>,
    pub summary: String,
}

/// Callback invoked whenever a research task starts or finishes a workspace inspection tool.
pub type ToolActivityCallback = Arc<dyn Fn(RuntimeToolActivity) + Send + Sync>;

/// Configuration knobs for `AgentExecutionEngine`.
pub struct EngineConfig {
    pub tools: Option<Vec<Arc<dyn ReadOnlyCorpusTool>>>,
    pub critic_llm_provider: Option<Arc<dyn LlmProvider>>,
    pub fault_injector: FaultInjector,
    pub verifier_enabled: bool,
    pub base_retry_backoff_seconds: f64,
    pub tool_activity_hook: Option<ToolActivityCallback>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tools: None,
            critic_llm_provider: None,
            fault_injector: FaultInjector::new(),
            verifier_enabled: true,
            base_retry_backoff_seconds: 2.0,
            tool_activity_hook: None,
        }
    }
}

/// Executes or resumes a claimed task across W1-W7 boundaries with `lease_epoch` fencing.
pub struct AgentExecutionEngine {
    settings: Settings,
    repository: TaskRepository,
    llm: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
    verifier: CitationIntegrityVerifier,
    critic_llm: Option<Arc<dyn LlmProvider>>,
    critic: AdversarialReportCritic,
    faults: FaultInjector,
    verifier_enabled: bool,
    base_backoff: f64,
    tool_activity_hook: Option<ToolActivityCallback>,
}

impl AgentExecutionEngine {
    #[must_use]
    pub fn new(
        settings: Settings,
        repository: TaskRepository,
        llm_provider: Arc<dyn LlmProvider>,
        config: EngineConfig,
    ) -> Self {
        let critic = AdversarialReportCritic::new(
            settings.critic_max_steps,
            settings.tool_timeout_seconds,
            None,
        );
        Self {
            settings,
            repository,
            llm: llm_provider,
            registry: ToolRegistry::with_tools(config.tools),
            verifier: CitationIntegrityVerifier,
            critic_llm: config.critic_llm_provider,
            critic,
            faults: config.fault_injector,
            verifier_enabled: config.verifier_enabled,
            base_backoff: config.base_retry_backoff_seconds,
            tool_activity_hook: config.tool_activity_hook,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_tool_activity(
        &self,
        task: &TaskSummary,
        tool_name: &str,
        phase: &'static str,
        source_path: Option<String>,
        start_line: Option<i64>,
        end_line: Option<i64>,
        query: Option<String>,
        summary: String,
    ) {
        if let Some(ref hook) = self.tool_activity_hook {
            hook(RuntimeToolActivity {
                task_id: task.id.clone(),
                workspace_root: task.workspace_root.clone(),
                tool_name: tool_name.to_string(),
                phase,
                source_path,
                start_line,
                end_line,
                query,
                summary,
            });
        }
    }

    async fn is_cancel_requested(&self, task_id: &str) -> Result<bool, DomainError> {
        Ok(self
            .repository
            .get_task(task_id)
            .await?
            .is_some_and(|t| t.cancel_requested))
    }

    /// Drive a single claimed lease to completion, retry, cooperative cancel, or failure.
    pub async fn execute_claimed_lease(
        &self,
        lease: &ClaimedLease,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = lease.task.id.as_str();
        let worker_id = lease.worker_id.as_str();
        let epoch = lease.lease_epoch;
        let budget = lease.budget;

        let sandbox = match WorkspaceSandbox::new(
            Path::new(&lease.task.workspace_root),
            &self.settings,
            !lease.task.workspace_trusted,
        ) {
            Ok(sb) => sb,
            Err(exc) => {
                return self
                    .repository
                    .fail_task(task_id, worker_id, epoch, exc.code(), &exc.to_string())
                    .await;
            }
        };

        let mut keep_recent_steps: usize = 3;
        loop {
            if self.is_cancel_requested(task_id).await? {
                return self
                    .repository
                    .confirm_cancelled(task_id, worker_id, epoch)
                    .await;
            }

            let current_task = self
                .repository
                .get_task(task_id)
                .await?
                .ok_or_else(|| DomainError::TaskNotFound(task_id.to_string()))?;

            let total_used_tokens = current_task.prompt_tokens + current_task.completion_tokens;
            if total_used_tokens > budget.max_total_tokens {
                return self
                    .repository
                    .fail_task(
                        task_id,
                        worker_id,
                        epoch,
                        "BUDGET_EXCEEDED",
                        &format!(
                            "Total tokens ({total_used_tokens}) exceeded max_total_tokens ({})",
                            budget.max_total_tokens
                        ),
                    )
                    .await;
            }

            let steps = self.repository.load_steps(task_id).await?;
            let mut read_evidence = collect_read_evidence(&steps);
            let in_progress = steps
                .iter()
                .find(|s| s.phase != StepPhase::StepCompleted)
                .cloned();

            let (step_id, step_seq, planned_resp, tool_records) = if let Some(ref ip) = in_progress
                && matches!(ip.phase, StepPhase::StepPlanned | StepPhase::ExecutingTools)
            {
                let llm_val = ip
                    .llm_response_json
                    .clone()
                    .ok_or_else(|| DomainError::Storage("Missing llm_response_json".to_string()))?;
                let parsed: LlmResponse = serde_json::from_value(llm_val)
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
                (ip.id.clone(), ip.step_seq, parsed, ip.tools.clone())
            } else {
                let next_seq = if let Some(ref ip) = in_progress
                    && ip.phase == StepPhase::PlanningLlm
                {
                    // Window W2: LLM request was in-flight before CP1 committed
                    self.repository
                        .record_uncertain_llm_recovery(task_id, worker_id, epoch)
                        .await?;
                    ip.step_seq
                } else {
                    steps.last().map_or(1, |s| s.step_seq + 1)
                };

                if next_seq > budget.max_steps {
                    return self
                        .repository
                        .fail_task(
                            task_id,
                            worker_id,
                            epoch,
                            "BUDGET_EXCEEDED",
                            &format!("Exceeded max_steps ({})", budget.max_steps),
                        )
                        .await;
                }

                self.faults.hit(CrashPoint::W1BeforeLlmMark).await?;
                let step_id = self
                    .repository
                    .mark_step_planning(task_id, worker_id, epoch, next_seq)
                    .await?;

                let committed_views = steps_to_committed_views(&steps);
                let (resp, latency_ms, next_keep) = match self
                    .call_llm_with_compaction(
                        &current_task,
                        worker_id,
                        epoch,
                        next_seq,
                        &committed_views,
                        budget.max_context_tokens as usize,
                        keep_recent_steps,
                    )
                    .await
                {
                    Ok(ok) => ok,
                    Err(
                        err @ (DomainError::StaleLeaseFencing(_) | DomainError::SimulatedCrash(_)),
                    ) => {
                        return Err(err);
                    }
                    Err(DomainError::TransientRetryable { code, message }) => {
                        return self
                            .handle_transient_error(
                                &current_task,
                                worker_id,
                                epoch,
                                budget.max_attempts,
                                &code,
                                &message,
                            )
                            .await;
                    }
                    Err(err) => {
                        return self
                            .repository
                            .fail_task(task_id, worker_id, epoch, err.code(), &err.to_string())
                            .await;
                    }
                };
                keep_recent_steps = next_keep;

                self.faults.hit(CrashPoint::W2InFlightLlmBeforeCp1).await?;

                let serialized_calls: Vec<PlannedToolCallInput> = resp
                    .tool_calls
                    .iter()
                    .map(Self::prepare_tool_call_entry)
                    .collect();
                let resp_val =
                    serde_json::to_value(&resp).map_err(|e| DomainError::Storage(e.to_string()))?;
                let tools = self
                    .repository
                    .save_step_planned(
                        task_id,
                        worker_id,
                        epoch,
                        &step_id,
                        &resp.model_name,
                        resp_val,
                        serialized_calls,
                        resp.usage.prompt_tokens,
                        resp.usage.completion_tokens,
                        latency_ms,
                    )
                    .await?;
                (step_id, next_seq, resp, tools)
            };

            self.faults
                .hit(CrashPoint::W3AfterCp1BeforeToolStart)
                .await?;

            if tool_records.is_empty() {
                self.repository
                    .mark_step_completed(task_id, worker_id, epoch, &step_id)
                    .await?;
                continue;
            }

            let mixed_submit = tool_records.len() > 1
                && tool_records
                    .iter()
                    .any(|tr| tr.tool_name == SUBMIT_REPORT_TOOL_NAME);

            if let Some(terminal) = self
                .execute_step_tools(
                    &current_task,
                    worker_id,
                    epoch,
                    &step_id,
                    step_seq,
                    budget.max_validation_retries,
                    &sandbox,
                    &planned_resp.tool_calls,
                    &tool_records,
                    &mut read_evidence,
                    mixed_submit,
                )
                .await?
            {
                return Ok(terminal);
            }

            self.repository
                .mark_step_completed(task_id, worker_id, epoch, &step_id)
                .await?;
        }
    }

    fn prepare_tool_call_entry(tc: &LlmToolCallRequest) -> PlannedToolCallInput {
        let cleaned = strip_json_fences(&tc.raw_arguments_json);
        let args_val = match serde_json::from_str::<Value>(&cleaned) {
            Ok(v @ Value::Object(_)) => v,
            Ok(other) => json!({ "_raw": other }),
            Err(_) => json!({ "_malformed_raw_json": tc.raw_arguments_json }),
        };
        PlannedToolCallInput {
            call_id: tc.call_id.clone(),
            tool_name: tc.tool_name.clone(),
            arguments_json: args_val,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_llm_with_compaction(
        &self,
        task: &TaskSummary,
        worker_id: &str,
        expected_epoch: i64,
        step_seq: i64,
        committed_views: &[CommittedStepView],
        max_context_tokens: usize,
        keep_recent_steps: usize,
    ) -> Result<(LlmResponse, i64, usize), DomainError> {
        let mut current_keep = keep_recent_steps;
        let specs = self.registry.all_llm_specs();

        loop {
            let built = build_messages(
                task,
                committed_views,
                ContextPolicy {
                    max_context_tokens,
                    keep_recent_steps: current_keep,
                    ..ContextPolicy::default()
                },
                &task.prompt_version,
            );
            let effective_keep = current_keep.min(built.effective_keep_recent_steps);
            if effective_keep < current_keep {
                self.repository
                    .record_decision(
                        &task.id,
                        worker_id,
                        expected_epoch,
                        step_seq,
                        "compaction",
                        &format!(
                            "Tightened context keep_recent_steps {current_keep} -> {effective_keep}"
                        ),
                        &format!(
                            "Estimated prompt tokens ({}) exceeded window ({max_context_tokens}); folded {} tool outputs.",
                            built.estimated_tokens, built.folded_tool_count
                        ),
                        &format!("max_tool_chars={}", built.effective_max_tool_result_chars),
                        "compacted",
                    )
                    .await?;
                current_keep = effective_keep;
            }

            let t0 = Instant::now();
            match self
                .llm
                .complete(&built.messages, &specs, &task.model_name)
                .await
            {
                Ok(resp) => {
                    let latency_ms = t0.elapsed().as_millis() as i64;
                    return Ok((resp, latency_ms, current_keep));
                }
                Err(DomainError::ContextLengthExceeded(msg)) => {
                    if current_keep > 0 && !committed_views.is_empty() {
                        let next_keep = current_keep.saturating_sub(2);
                        let rat: String = msg.chars().take(300).collect();
                        self.repository
                            .record_decision(
                                &task.id,
                                worker_id,
                                expected_epoch,
                                step_seq,
                                "compaction",
                                &format!(
                                    "Provider ContextLengthExceededError; tightened keep_recent_steps {current_keep} -> {next_keep}"
                                ),
                                &rat,
                                &format!("step={step_seq}"),
                                "retrying_turn",
                            )
                            .await?;
                        current_keep = next_keep;
                        continue;
                    }
                    return Err(DomainError::fatal(
                        "CONTEXT_LENGTH_UNRECOVERABLE",
                        format!(
                            "Prompt still exceeds model context window after folding all steps: {msg}"
                        ),
                    ));
                }
                Err(other) => return Err(other),
            }
        }
    }

    async fn handle_transient_error(
        &self,
        task: &TaskSummary,
        worker_id: &str,
        expected_epoch: i64,
        max_attempts: i64,
        code: &str,
        message: &str,
    ) -> Result<TaskSummary, DomainError> {
        if task.attempt_count + 1 < max_attempts {
            let backoff = self.base_backoff * 2f64.powi(task.attempt_count as i32);
            return self
                .repository
                .schedule_retry(&task.id, worker_id, expected_epoch, backoff, code, message)
                .await;
        }
        self.repository
            .fail_task(
                &task.id,
                worker_id,
                expected_epoch,
                code,
                &format!("Exhausted {max_attempts} attempts: {message}"),
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_step_tools(
        &self,
        task: &TaskSummary,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
        step_seq: i64,
        max_validation_retries: i64,
        sandbox: &WorkspaceSandbox,
        planned_calls: &[LlmToolCallRequest],
        tool_records: &[PersistedToolRecord],
        read_evidence: &mut Vec<EvidenceMeta>,
        mixed_submit: bool,
    ) -> Result<Option<TaskSummary>, DomainError> {
        let task_id = task.id.as_str();
        let raw_by_id: HashMap<&str, &str> = planned_calls
            .iter()
            .map(|tc| (tc.call_id.as_str(), tc.raw_arguments_json.as_str()))
            .collect();

        for (idx, tr) in tool_records.iter().enumerate() {
            if tr.status == ToolExecutionStatus::Succeeded {
                // Window W5 recovery: already committed in Checkpoint 2 -> skip execution!
                continue;
            }

            if self.is_cancel_requested(task_id).await? {
                let cancelled = self
                    .repository
                    .confirm_cancelled(task_id, worker_id, expected_epoch)
                    .await?;
                return Ok(Some(cancelled));
            }

            let raw_args = raw_by_id
                .get(tr.tool_call_id.as_str())
                .map(|s| (*s).to_string())
                .unwrap_or_else(|| {
                    serde_json::to_string(&tr.arguments_json).unwrap_or_else(|_| "{}".to_string())
                });

            if tr.tool_name == SUBMIT_REPORT_TOOL_NAME {
                if mixed_submit {
                    self.repository
                        .record_tool_result(
                            task_id,
                            worker_id,
                            expected_epoch,
                            &tr.id,
                            false,
                            None,
                            None,
                            Some(
                                "submit_report cannot be called in the same turn as read/search tools; inspect the new tool outputs first, then call submit_report alone.",
                            ),
                            0,
                            None,
                        )
                        .await?;
                    continue;
                }

                return self
                    .handle_submit_report(
                        task,
                        worker_id,
                        expected_epoch,
                        step_id,
                        &tr.id,
                        &raw_args,
                        read_evidence,
                        sandbox,
                        max_validation_retries,
                    )
                    .await;
            }

            if tr.tool_name == UPDATE_PLAN_TOOL_NAME {
                let t0_plan = Instant::now();
                if idx == 0 {
                    self.faults.hit(CrashPoint::W4DuringTool1BeforeCp2).await?;
                }
                match parse_update_plan_args(&raw_args, step_seq) {
                    Ok(parsed_plan) => {
                        let duration_ms = t0_plan.elapsed().as_millis() as i64;
                        self.faults
                            .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                            .await?;
                        self.repository
                            .save_research_plan(
                                task_id,
                                worker_id,
                                expected_epoch,
                                step_id,
                                &tr.id,
                                &parsed_plan,
                                duration_ms,
                            )
                            .await?;
                    }
                    Err(exc) => {
                        let duration_ms = t0_plan.elapsed().as_millis() as i64;
                        self.faults
                            .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                            .await?;
                        let msg = format!("[{}] {exc}", exc.code());
                        self.repository
                            .record_tool_result(
                                task_id,
                                worker_id,
                                expected_epoch,
                                &tr.id,
                                false,
                                None,
                                None,
                                Some(&msg),
                                duration_ms,
                                None,
                            )
                            .await?;
                    }
                }
                if idx == 0 && tool_records.len() > 1 {
                    self.faults
                        .hit(CrashPoint::W5AfterTool1Cp2BeforeTool2)
                        .await?;
                }
                continue;
            }

            self.repository
                .mark_tool_running(task_id, worker_id, expected_epoch, step_id, &tr.id)
                .await?;

            if idx == 0 {
                self.faults.hit(CrashPoint::W4DuringTool1BeforeCp2).await?;
            }

            let t0 = Instant::now();
            match self.registry.get_read_tool(&tr.tool_name) {
                None => {
                    self.faults
                        .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                        .await?;
                    let msg = format!("Unknown tool '{}'", tr.tool_name);
                    self.repository
                        .record_tool_result(
                            task_id,
                            worker_id,
                            expected_epoch,
                            &tr.id,
                            false,
                            None,
                            None,
                            Some(&msg),
                            0,
                            None,
                        )
                        .await?;
                }
                Some(tool_impl) => {
                    let parsed_args: Option<Value> =
                        serde_json::from_str(&strip_json_fences(&raw_args)).ok();
                    let arg_path = parsed_args.as_ref().and_then(|v| {
                        v.get("source_path")
                            .or_else(|| v.get("relative_dir"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    });
                    let arg_start = parsed_args
                        .as_ref()
                        .and_then(|v| v.get("start_line").and_then(Value::as_i64));
                    let arg_end = parsed_args
                        .as_ref()
                        .and_then(|v| v.get("end_line").and_then(Value::as_i64));
                    let arg_query = parsed_args
                        .as_ref()
                        .and_then(|v| v.get("query").and_then(Value::as_str))
                        .map(ToString::to_string);

                    self.emit_tool_activity(
                        task,
                        &tr.tool_name,
                        "started",
                        arg_path.clone(),
                        arg_start,
                        arg_end,
                        arg_query.clone(),
                        format!(
                            "RATM 正在执行 {} {}",
                            tr.tool_name,
                            arg_path.as_deref().or(arg_query.as_deref()).unwrap_or(".")
                        ),
                    );

                    match execute_tool_isolated(
                        tool_impl,
                        sandbox.clone(),
                        raw_args.clone(),
                        self.settings.tool_timeout_seconds,
                    )
                    .await
                    {
                        Ok(output) => {
                            let duration_ms = t0.elapsed().as_millis() as i64;
                            let (ev_path, ev_start, ev_end) = match &output.evidence {
                                Some(ev) => (
                                    Some(ev.source_path.clone()),
                                    Some(ev.start_line),
                                    Some(ev.end_line),
                                ),
                                None => {
                                    // For `search_corpus`, highlight the first match file/line if present
                                    let first_match = output
                                        .payload
                                        .get("matches")
                                        .and_then(Value::as_array)
                                        .and_then(|arr| arr.first());
                                    if let Some(m) = first_match {
                                        let sp = m
                                            .get("source_path")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string);
                                        let ln = m.get("line").and_then(Value::as_i64);
                                        (sp, ln, ln)
                                    } else {
                                        (arg_path.clone(), arg_start, arg_end)
                                    }
                                }
                            };
                            self.emit_tool_activity(
                                task,
                                &tr.tool_name,
                                "finished",
                                ev_path.clone(),
                                ev_start,
                                ev_end,
                                arg_query.clone(),
                                format!(
                                    "RATM 完成 {} · {}",
                                    tr.tool_name,
                                    ev_path.as_deref().unwrap_or(".")
                                ),
                            );
                            let pdf_snap = match (output.pdf_snapshot_lines, &output.evidence) {
                                (Some(pages), Some(ev)) => Some(PdfSnapshotInput {
                                    source_path: ev.source_path.clone(),
                                    file_sha256: ev.file_sha256.clone(),
                                    extractor_version: ev.extractor_version.as_str().to_string(),
                                    page_lines: pages,
                                }),
                                _ => None,
                            };
                            self.faults
                                .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                                .await?;
                            self.repository
                                .record_tool_result(
                                    task_id,
                                    worker_id,
                                    expected_epoch,
                                    &tr.id,
                                    true,
                                    Some(output.payload),
                                    output.evidence.as_ref(),
                                    None,
                                    duration_ms,
                                    pdf_snap,
                                )
                                .await?;
                            if let Some(ev) = output.evidence {
                                read_evidence.push(ev);
                            }
                        }
                        Err(
                            err @ (DomainError::StaleLeaseFencing(_)
                            | DomainError::SimulatedCrash(_)),
                        ) => return Err(err),
                        Err(exc) => {
                            let duration_ms = t0.elapsed().as_millis() as i64;
                            self.faults
                                .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                                .await?;
                            let msg = format!("[{}] {exc}", exc.code());
                            self.repository
                                .record_tool_result(
                                    task_id,
                                    worker_id,
                                    expected_epoch,
                                    &tr.id,
                                    false,
                                    None,
                                    None,
                                    Some(&msg),
                                    duration_ms,
                                    None,
                                )
                                .await?;
                        }
                    }
                }
            }

            if idx == 0 && tool_records.len() > 1 {
                self.faults
                    .hit(CrashPoint::W5AfterTool1Cp2BeforeTool2)
                    .await?;
            }
        }

        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_submit_report(
        &self,
        task: &TaskSummary,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
        tool_execution_id: &str,
        raw_report_json: &str,
        read_evidence: &[EvidenceMeta],
        sandbox: &WorkspaceSandbox,
        max_validation_retries: i64,
    ) -> Result<Option<TaskSummary>, DomainError> {
        let task_id = task.id.as_str();
        self.faults
            .hit(CrashPoint::W6DuringSubmitVerifyBeforeCommit)
            .await?;

        if !self.verifier_enabled {
            let unwrapped = unwrap_report_json(raw_report_json);
            let (unverified_report, parse_err) =
                match serde_json::from_str::<ResearchReport>(&unwrapped) {
                    Ok(rep) => match rep.validate() {
                        Ok(()) => (Some(rep), None),
                        Err(msg) => (None, Some(format!("Invalid ResearchReport schema: {msg}"))),
                    },
                    Err(exc) => (None, Some(format!("Invalid ResearchReport schema: {exc}"))),
                };

            self.faults
                .hit(CrashPoint::W7ZombiePauseBeforeWrite)
                .await?;
            return self
                .repository
                .finalize_submit_report(FinalizeSubmitParams {
                    task_id: task_id.to_string(),
                    worker_id: worker_id.to_string(),
                    expected_epoch,
                    step_id: step_id.to_string(),
                    tool_execution_id: tool_execution_id.to_string(),
                    verdict: None,
                    parsed_report: unverified_report,
                    max_validation_retries,
                    error_feedback: parse_err,
                    verifier_enabled: false,
                    critic_verdict: None,
                })
                .await;
        }

        let pdf_snapshots = self.repository.load_pdf_snapshots(task_id).await?;
        let (verdict, parsed_report) = self.verifier.verify_and_parse(
            raw_report_json,
            read_evidence,
            sandbox,
            Some(&pdf_snapshots),
        );
        let mut feedback = if verdict.passed() {
            None
        } else {
            Some(CitationIntegrityVerifier::format_repair_feedback(&verdict))
        };

        let mut critic_verdict: Option<CriticVerdict> = None;
        if verdict.passed()
            && let Some(ref rep) = parsed_report
            && task.enable_critic
        {
            let decisions = self.repository.list_decisions(task_id, 500).await?;
            let critic_model = task
                .critic_model_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let m = self.settings.critic_model.as_str();
                    if m.is_empty() { None } else { Some(m) }
                })
                .unwrap_or("deterministic-auditor-v1");
            let cv = self
                .critic
                .interrogate(
                    task,
                    rep,
                    sandbox,
                    self.critic_llm.as_deref(),
                    critic_model,
                    &decisions,
                    Some(&pdf_snapshots),
                    self.critic_llm.is_none(),
                )
                .await?;
            if !cv.passed() {
                feedback = Some(AdversarialReportCritic::format_critic_feedback(&cv));
            }
            critic_verdict = Some(cv);
        }

        self.faults
            .hit(CrashPoint::W7ZombiePauseBeforeWrite)
            .await?;
        self.repository
            .finalize_submit_report(FinalizeSubmitParams {
                task_id: task_id.to_string(),
                worker_id: worker_id.to_string(),
                expected_epoch,
                step_id: step_id.to_string(),
                tool_execution_id: tool_execution_id.to_string(),
                verdict: Some(verdict),
                parsed_report,
                max_validation_retries,
                error_feedback: feedback,
                verifier_enabled: true,
                critic_verdict,
            })
            .await
    }
}
