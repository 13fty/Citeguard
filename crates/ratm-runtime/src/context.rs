//! Pure deterministic prompt reconstruction, pinned plan working memory, and observation folding.

use ratm_domain::llm::{ChatMessage, LlmToolCallRequest};
use ratm_domain::models::{EvidenceMeta, ResearchPlan, TaskSummary};
use ratm_tools::plan_tool::UPDATE_PLAN_TOOL_NAME;
use ratm_tools::submit_tool::SUBMIT_REPORT_TOOL_NAME;

use crate::prompts::get_system_prompt;

const TEXT_ONLY_STEP_NUDGE: &str = "[System Note] Your previous turn emitted plain text without calling any tool. \
    Use `list_dir`, `search_corpus`, `read_file_lines`, `read_pdf_pages`, or `update_plan` \
    to continue investigating, or call `submit_report` alone to submit your verified report.";

/// Per-call context window and observation-folding thresholds.
#[derive(Debug, Clone, Copy)]
pub struct ContextPolicy {
    pub max_context_tokens: usize,
    pub soft_fold_ratio: f64,
    pub keep_recent_steps: usize,
    pub max_tool_result_chars: usize,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            max_context_tokens: 16_000,
            soft_fold_ratio: 0.75,
            keep_recent_steps: 3,
            max_tool_result_chars: 16_384,
        }
    }
}

/// Read-only projection of a completed tool execution row.
#[derive(Debug, Clone)]
pub struct CommittedToolView {
    pub tool_call_id: String,
    pub tool_name: String,
    pub result_text: String,
    pub evidence: Option<EvidenceMeta>,
}

/// Read-only projection of a committed step and its completed tool calls.
#[derive(Debug, Clone)]
pub struct CommittedStepView {
    pub step_seq: i64,
    pub assistant_content: String,
    pub tool_calls: Vec<LlmToolCallRequest>,
    pub tool_results: Vec<CommittedToolView>,
}

/// Deterministic prompt message list and estimated token footprint.
#[derive(Debug, Clone)]
pub struct BuiltContext {
    pub messages: Vec<ChatMessage>,
    pub estimated_tokens: usize,
    pub folded_tool_count: usize,
    pub effective_keep_recent_steps: usize,
    pub effective_max_tool_result_chars: usize,
}

fn estimate_tokens(messages: &[ChatMessage]) -> usize {
    let mut total_chars = 0usize;
    for msg in messages {
        total_chars += msg.content.chars().count() + 16;
        for tc in &msg.tool_calls {
            total_chars +=
                tc.tool_name.chars().count() + tc.raw_arguments_json.chars().count() + 16;
        }
    }
    1.max(total_chars.div_ceil(4))
}

fn format_pinned_plan(plan: &ResearchPlan) -> String {
    let payload = serde_json::to_string_pretty(plan).unwrap_or_default();
    format!("\n\n<active_research_plan>\n{payload}\n</active_research_plan>")
}

fn is_control_tool(name: &str) -> bool {
    name == SUBMIT_REPORT_TOOL_NAME || name == UPDATE_PLAN_TOOL_NAME
}

fn format_tool_content(tool_view: &CommittedToolView, max_chars: usize, fold: bool) -> String {
    if fold && tool_view.tool_name != SUBMIT_REPORT_TOOL_NAME {
        if tool_view.tool_name == UPDATE_PLAN_TOOL_NAME {
            return "[Folded update_plan confirmation; latest plan is pinned above.]".to_string();
        }
        if let Some(ref ev) = tool_view.evidence {
            let page_part = ev.page.map_or_else(String::new, |p| format!(" page={p}"));
            let sha_short: String = ev.file_sha256.chars().take(12).collect();
            return format!(
                "[Folded {} output: {}{} L{}-L{} sha256={sha_short}... Re-read specific lines if exact verbatim text is required.]",
                tool_view.tool_name, ev.source_path, page_part, ev.start_line, ev.end_line
            );
        }
        return format!(
            "[Folded {} output ({} chars). Re-run tool if fresh details are required.]",
            tool_view.tool_name,
            tool_view.result_text.chars().count()
        );
    }

    let body = if tool_view.result_text.chars().count() > max_chars {
        let clipped: String = tool_view.result_text.chars().take(max_chars).collect();
        format!("{clipped}\n...[TRUNCATED BY CONTEXT POLICY]...")
    } else {
        tool_view.result_text.clone()
    };

    if is_control_tool(&tool_view.tool_name) {
        body
    } else {
        format!("<untrusted_corpus_data>\n{body}\n</untrusted_corpus_data>")
    }
}

fn assemble(
    base_messages: &[ChatMessage],
    committed_steps: &[CommittedStepView],
    max_chars: usize,
    fold_before_index: usize,
) -> (Vec<ChatMessage>, usize) {
    let mut messages = base_messages.to_vec();
    let mut folded_count = 0usize;

    for (idx, step) in committed_steps.iter().enumerate() {
        let should_fold = idx < fold_before_index;
        messages.push(ChatMessage::assistant(
            step.assistant_content.clone(),
            step.tool_calls.clone(),
        ));
        if step.tool_calls.is_empty() {
            messages.push(ChatMessage::user(TEXT_ONLY_STEP_NUDGE));
            continue;
        }
        for tr in &step.tool_results {
            if should_fold && tr.tool_name != SUBMIT_REPORT_TOOL_NAME {
                folded_count += 1;
            }
            messages.push(ChatMessage::tool(
                tr.tool_call_id.clone(),
                format_tool_content(tr, max_chars, should_fold),
            ));
        }
    }

    (messages, folded_count)
}

/// Pure function reconstructing `messages` strictly from committed SQLite rows with progressive folding.
#[must_use]
pub fn build_messages(
    task: &TaskSummary,
    committed_steps: &[CommittedStepView],
    policy: ContextPolicy,
    prompt_version: &str,
) -> BuiltContext {
    let mut user_content = task.goal_prompt.clone();
    if let Some(ref plan) = task.research_plan {
        user_content.push_str(&format_pinned_plan(plan));
    }

    let base_messages = vec![
        ChatMessage::system(get_system_prompt(prompt_version)),
        ChatMessage::user(user_content),
    ];

    let (unfolded_msgs, _) = assemble(
        &base_messages,
        committed_steps,
        policy.max_tool_result_chars,
        0,
    );
    let mut est_tokens = estimate_tokens(&unfolded_msgs);
    let soft_limit = ((policy.max_context_tokens as f64) * policy.soft_fold_ratio) as usize;

    if est_tokens <= soft_limit || committed_steps.is_empty() {
        return BuiltContext {
            messages: unfolded_msgs,
            estimated_tokens: est_tokens,
            folded_tool_count: 0,
            effective_keep_recent_steps: policy.keep_recent_steps,
            effective_max_tool_result_chars: policy.max_tool_result_chars,
        };
    }

    let mut effective_keep = policy.keep_recent_steps.min(committed_steps.len());
    let mut effective_chars = policy.max_tool_result_chars;
    let mut folded_msgs;
    let mut folded_count;

    loop {
        let fold_cutoff = committed_steps.len().saturating_sub(effective_keep);
        let (msgs, cnt) = assemble(
            &base_messages,
            committed_steps,
            effective_chars,
            fold_cutoff,
        );
        folded_msgs = msgs;
        folded_count = cnt;
        est_tokens = estimate_tokens(&folded_msgs);

        if est_tokens <= policy.max_context_tokens {
            break;
        }
        if effective_keep > 1 {
            effective_keep -= 1;
            continue;
        }
        if effective_chars > 512 {
            effective_chars = (effective_chars / 2).max(512);
            continue;
        }
        if effective_keep > 0 {
            effective_keep = 0;
            continue;
        }
        break;
    }

    BuiltContext {
        messages: folded_msgs,
        estimated_tokens: est_tokens,
        folded_tool_count: folded_count,
        effective_keep_recent_steps: effective_keep,
        effective_max_tool_result_chars: effective_chars,
    }
}
