//! Domain data schemas for tasks, citations, research reports, decisions, and verifications.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::enums::{TaskProfile, TaskStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    #[default]
    Pending,
    Investigating,
    Verified,
    RuledOut,
}

impl PlanItemStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Investigating => "investigating",
            Self::Verified => "verified",
            Self::RuledOut => "ruled_out",
        }
    }
}

/// Single decomposed research sub-question or hypothesis tracked across steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchSubQuestion {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub status: PlanItemStatus,
    #[serde(default)]
    pub hypothesis: String,
    #[serde(default)]
    pub evidence_notes: String,
}

impl ResearchSubQuestion {
    pub fn validate(&self) -> Result<(), String> {
        let id_len = self.id.chars().count();
        if !(1..=32).contains(&id_len) {
            return Err(format!(
                "sub_question.id length ({id_len}) must be in 1..=32"
            ));
        }
        let q_len = self.question.chars().count();
        if !(3..=500).contains(&q_len) {
            return Err(format!(
                "sub_question.question length ({q_len}) must be in 3..=500"
            ));
        }
        if self.hypothesis.chars().count() > 1_000 {
            return Err("sub_question.hypothesis exceeds 1000 characters".to_string());
        }
        if self.evidence_notes.chars().count() > 1_500 {
            return Err("sub_question.evidence_notes exceeds 1500 characters".to_string());
        }
        Ok(())
    }
}

/// Persisted autonomous research plan surviving observation folding and worker crashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchPlan {
    pub objective: String,
    pub sub_questions: Vec<ResearchSubQuestion>,
    #[serde(default)]
    pub next_actions: Vec<String>,
    #[serde(default)]
    pub updated_at_step: i64,
}

impl ResearchPlan {
    pub fn validate(&self) -> Result<(), String> {
        let obj_len = self.objective.chars().count();
        if !(5..=1_000).contains(&obj_len) {
            return Err(format!("objective length ({obj_len}) must be in 5..=1000"));
        }
        if self.sub_questions.is_empty() || self.sub_questions.len() > 15 {
            return Err(format!(
                "sub_questions length ({}) must be in 1..=15",
                self.sub_questions.len()
            ));
        }
        if self.next_actions.len() > 10 {
            return Err(format!(
                "next_actions length ({}) exceeds maximum 10",
                self.next_actions.len()
            ));
        }
        if self.updated_at_step < 0 {
            return Err("updated_at_step must be >= 0".to_string());
        }
        for sq in &self.sub_questions {
            sq.validate()?;
        }
        Ok(())
    }
}

/// Per-task resource and retry guardrails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBudget {
    #[serde(default = "default_max_steps")]
    pub max_steps: i64,
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: i64,
    #[serde(default = "default_max_total_tokens")]
    pub max_total_tokens: i64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i64,
    #[serde(default = "default_max_validation_retries")]
    pub max_validation_retries: i64,
}

const fn default_max_steps() -> i64 {
    15
}
const fn default_max_context_tokens() -> i64 {
    16_000
}
const fn default_max_total_tokens() -> i64 {
    80_000
}
const fn default_max_attempts() -> i64 {
    3
}
const fn default_max_validation_retries() -> i64 {
    2
}

impl Default for TaskBudget {
    fn default() -> Self {
        Self {
            max_steps: default_max_steps(),
            max_context_tokens: default_max_context_tokens(),
            max_total_tokens: default_max_total_tokens(),
            max_attempts: default_max_attempts(),
            max_validation_retries: default_max_validation_retries(),
        }
    }
}

impl TaskBudget {
    /// Build a pre-tuned budget profile for real-world corpus research tasks.
    #[must_use]
    pub const fn for_profile(profile: TaskProfile) -> Self {
        match profile {
            TaskProfile::Deep => Self {
                max_steps: 70,
                max_context_tokens: 64_000,
                max_total_tokens: 500_000,
                max_attempts: 4,
                max_validation_retries: 3,
            },
            TaskProfile::Standard => Self {
                max_steps: 35,
                max_context_tokens: 32_000,
                max_total_tokens: 200_000,
                max_attempts: 3,
                max_validation_retries: 2,
            },
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=200).contains(&self.max_steps) {
            return Err(format!("max_steps ({}) must be in 1..=200", self.max_steps));
        }
        if !(1_024..=400_000).contains(&self.max_context_tokens) {
            return Err(format!(
                "max_context_tokens ({}) must be in 1024..=400000",
                self.max_context_tokens
            ));
        }
        if !(1_024..=5_000_000).contains(&self.max_total_tokens) {
            return Err(format!(
                "max_total_tokens ({}) must be in 1024..=5000000",
                self.max_total_tokens
            ));
        }
        if !(1..=10).contains(&self.max_attempts) {
            return Err(format!(
                "max_attempts ({}) must be in 1..=10",
                self.max_attempts
            ));
        }
        if !(0..=5).contains(&self.max_validation_retries) {
            return Err(format!(
                "max_validation_retries ({}) must be in 0..=5",
                self.max_validation_retries
            ));
        }
        Ok(())
    }
}

fn default_model_name() -> String {
    "gpt-4o-mini".to_string()
}

fn default_prompt_version() -> String {
    "research-v2".to_string()
}

/// Input payload for submitting a new corpus research task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCreate {
    pub goal_prompt: String,
    pub workspace_root: String,
    #[serde(default)]
    pub client_idempotency_key: Option<String>,
    #[serde(default = "default_model_name")]
    pub model_name: String,
    #[serde(default = "default_prompt_version")]
    pub prompt_version: String,
    #[serde(default)]
    pub budget: TaskBudget,
    #[serde(default)]
    pub workspace_trusted: bool,
    #[serde(default)]
    pub enable_critic: bool,
    #[serde(default)]
    pub critic_model_name: Option<String>,
}

impl TaskCreate {
    #[must_use]
    pub fn new(goal_prompt: impl Into<String>, workspace_root: impl Into<String>) -> Self {
        Self {
            goal_prompt: goal_prompt.into(),
            workspace_root: workspace_root.into(),
            client_idempotency_key: None,
            model_name: default_model_name(),
            prompt_version: default_prompt_version(),
            budget: TaskBudget::default(),
            workspace_trusted: false,
            enable_critic: false,
            critic_model_name: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let gp_len = self.goal_prompt.chars().count();
        if !(10..=8_000).contains(&gp_len) {
            return Err(format!(
                "goal_prompt length ({gp_len}) must be between 10 and 8000 characters"
            ));
        }
        if self.workspace_root.is_empty() {
            return Err("workspace_root must not be empty".to_string());
        }
        if let Some(ref key) = self.client_idempotency_key
            && key.chars().count() > 128
        {
            return Err("client_idempotency_key exceeds 128 characters".to_string());
        }
        if self.model_name.is_empty() {
            return Err("model_name must not be empty".to_string());
        }
        if self.prompt_version.is_empty() {
            return Err("prompt_version must not be empty".to_string());
        }
        self.budget.validate()?;
        Ok(())
    }
}

/// Verifiable source span anchor backing a research claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationAnchor {
    pub source_path: String,
    #[serde(default)]
    pub page: Option<i64>,
    pub start_line: i64,
    pub end_line: i64,
    pub quote_excerpt: String,
}

impl CitationAnchor {
    pub fn validate(&self) -> Result<(), String> {
        if self.source_path.is_empty() {
            return Err("citation.source_path must not be empty".to_string());
        }
        if let Some(p) = self.page
            && p < 1
        {
            return Err(format!("citation.page ({p}) must be >= 1"));
        }
        if self.start_line < 1 || self.end_line < 1 {
            return Err("citation start_line and end_line must be >= 1".to_string());
        }
        if self.end_line < self.start_line {
            return Err(format!(
                "end_line ({}) must be >= start_line ({})",
                self.end_line, self.start_line
            ));
        }
        if self.quote_excerpt.is_empty() {
            return Err("citation.quote_excerpt must not be empty".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    High,
    #[default]
    Medium,
    Low,
    Info,
}

impl FindingSeverity {
    #[must_use]
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::High => "HIGH",
            Self::Medium => "MEDIUM",
            Self::Low => "LOW",
            Self::Info => "INFO",
        }
    }
}

/// Single grounded finding inside a `ResearchReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingItem {
    pub title: String,
    pub claim: String,
    #[serde(default)]
    pub severity: FindingSeverity,
    pub citations: Vec<CitationAnchor>,
}

impl FindingItem {
    pub fn validate(&self) -> Result<(), String> {
        let t_len = self.title.chars().count();
        if !(3..=200).contains(&t_len) {
            return Err(format!("finding.title length ({t_len}) must be in 3..=200"));
        }
        if self.claim.chars().count() < 10 {
            return Err("finding.claim must be at least 10 characters".to_string());
        }
        if self.citations.is_empty() {
            return Err("finding.citations must contain at least 1 CitationAnchor".to_string());
        }
        for cit in &self.citations {
            cit.validate()?;
        }
        Ok(())
    }
}

/// Canonical structured payload submitted via the `submit_report` terminal tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchReport {
    pub summary: String,
    #[serde(default)]
    pub detailed_analysis: String,
    pub findings: Vec<FindingItem>,
    #[serde(default)]
    pub limitations: Vec<String>,
}

impl ResearchReport {
    pub fn validate(&self) -> Result<(), String> {
        if self.summary.chars().count() < 20 {
            return Err("report.summary must be at least 20 characters".to_string());
        }
        if self.findings.is_empty() {
            return Err("report.findings must contain at least 1 FindingItem".to_string());
        }
        for item in &self.findings {
            item.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ExtractorVersion {
    #[default]
    #[serde(rename = "text-v1")]
    TextV1,
    #[serde(rename = "pypdf-v1")]
    PypdfV1,
}

impl ExtractorVersion {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TextV1 => "text-v1",
            Self::PypdfV1 => "pypdf-v1",
        }
    }
}

/// Provenance record persisted on every successful read tool execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceMeta {
    pub source_path: String,
    #[serde(default)]
    pub page: Option<i64>,
    pub start_line: i64,
    pub end_line: i64,
    pub file_sha256: String,
    #[serde(default)]
    pub extractor_version: ExtractorVersion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViolationLayer {
    Schema,
    Provenance,
    Anchor,
}

impl ViolationLayer {
    #[must_use]
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::Schema => "SCHEMA",
            Self::Provenance => "PROVENANCE",
            Self::Anchor => "ANCHOR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViolationCode {
    SchemaInvalid,
    UnreadFileOrPage,
    UnreadLineSpan,
    SourceFileMissing,
    SourceFileMutatedSinceRead,
    LineRangeOutOfBounds,
    QuoteTooShort,
    EllipsisStitchingForbidden,
    QuoteNotFoundInSpan,
}

impl ViolationCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SchemaInvalid => "SCHEMA_INVALID",
            Self::UnreadFileOrPage => "UNREAD_FILE_OR_PAGE",
            Self::UnreadLineSpan => "UNREAD_LINE_SPAN",
            Self::SourceFileMissing => "SOURCE_FILE_MISSING",
            Self::SourceFileMutatedSinceRead => "SOURCE_FILE_MUTATED_SINCE_READ",
            Self::LineRangeOutOfBounds => "LINE_RANGE_OUT_OF_BOUNDS",
            Self::QuoteTooShort => "QUOTE_TOO_SHORT",
            Self::EllipsisStitchingForbidden => "ELLIPSIS_STITCHING_FORBIDDEN",
            Self::QuoteNotFoundInSpan => "QUOTE_NOT_FOUND_IN_SPAN",
        }
    }
}

/// Structured violation item returned by `CitationIntegrityVerifier`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationViolationCode {
    pub layer: ViolationLayer,
    pub code: ViolationCode,
    #[serde(default)]
    pub finding_index: Option<usize>,
    #[serde(default)]
    pub citation_index: Option<usize>,
    pub message: String,
}

/// Aggregated outcome of the 3-layer Citation Integrity check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationVerdict {
    pub schema_passed: bool,
    pub provenance_passed: bool,
    pub anchor_passed: bool,
    #[serde(default)]
    pub violations: Vec<ValidationViolationCode>,
}

impl ValidationVerdict {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.schema_passed
            && self.provenance_passed
            && self.anchor_passed
            && self.violations.is_empty()
    }
}

fn default_outcome() -> String {
    "recorded".to_string()
}

/// Append-only structured decision log entry (exported as `decisions.tsv`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionEntry {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub step_seq: i64,
    #[serde(default)]
    pub lease_epoch: i64,
    pub phase: String,
    pub decision: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub evidence_pointer: String,
    #[serde(default = "default_outcome")]
    pub outcome: String,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CriticSeverity {
    #[default]
    High,
    Medium,
    Low,
}

impl CriticSeverity {
    #[must_use]
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::High => "HIGH",
            Self::Medium => "MEDIUM",
            Self::Low => "LOW",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CriticCategory {
    #[default]
    EntailmentMismatch,
    ContradictingEvidence,
    MissedDefect,
    UnsupportedScope,
}

impl CriticCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EntailmentMismatch => "entailment_mismatch",
            Self::ContradictingEvidence => "contradicting_evidence",
            Self::MissedDefect => "missed_defect",
            Self::UnsupportedScope => "unsupported_scope",
        }
    }
}

/// Single empirically grounded counter-evidence finding from the adversarial critic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticIssue {
    #[serde(default)]
    pub severity: CriticSeverity,
    #[serde(default)]
    pub category: CriticCategory,
    #[serde(default)]
    pub finding_index: Option<usize>,
    pub source_path: String,
    #[serde(default)]
    pub page: Option<i64>,
    pub start_line: i64,
    pub end_line: i64,
    pub counter_evidence_quote: String,
    pub explanation: String,
}

impl CriticIssue {
    pub fn validate(&self) -> Result<(), String> {
        if self.source_path.is_empty() {
            return Err("critic_issue.source_path must not be empty".to_string());
        }
        if let Some(p) = self.page
            && p < 1
        {
            return Err(format!("critic_issue.page ({p}) must be >= 1"));
        }
        if self.start_line < 1 || self.end_line < 1 {
            return Err("critic_issue start_line and end_line must be >= 1".to_string());
        }
        if self.end_line < self.start_line {
            return Err(format!(
                "end_line ({}) must be >= start_line ({})",
                self.end_line, self.start_line
            ));
        }
        if self.counter_evidence_quote.is_empty() {
            return Err("critic_issue.counter_evidence_quote must not be empty".to_string());
        }
        if self.explanation.chars().count() < 10 {
            return Err("critic_issue.explanation must be >= 10 characters".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CriticVerdictKind {
    Pass,
    PassWithNotes,
    Reject,
}

impl CriticVerdictKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::PassWithNotes => "PASS_WITH_NOTES",
            Self::Reject => "REJECT",
        }
    }
}

/// Outcome of independent Layer-4 adversarial interrogation and trajectory audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticVerdict {
    pub verdict: CriticVerdictKind,
    pub critic_model: String,
    pub author_model: String,
    #[serde(default)]
    pub same_model_warning: bool,
    pub summary: String,
    #[serde(default)]
    pub issues: Vec<CriticIssue>,
    #[serde(default)]
    pub discarded_unverified_issues: usize,
    #[serde(default)]
    pub attention_items: Vec<String>,
    #[serde(default)]
    pub checked_evidence: Vec<EvidenceMeta>,
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
    #[serde(default)]
    pub steps_used: usize,
}

impl CriticVerdict {
    #[must_use]
    pub const fn passed(&self) -> bool {
        matches!(
            self.verdict,
            CriticVerdictKind::Pass | CriticVerdictKind::PassWithNotes
        )
    }

    #[must_use]
    pub const fn total_tokens(&self) -> i64 {
        self.prompt_tokens + self.completion_tokens
    }
}

/// Read projection returned by CLI and REST API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    pub status: TaskStatus,
    pub cancel_requested: bool,
    pub goal_prompt: String,
    pub workspace_root: String,
    pub lease_owner: Option<String>,
    pub lease_epoch: i64,
    pub attempt_count: i64,
    pub resume_count: i64,
    pub uncertain_llm_calls: i64,
    pub validation_retry_count: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    #[serde(default = "default_model_name")]
    pub model_name: String,
    #[serde(default = "default_prompt_version")]
    pub prompt_version: String,
    #[serde(default)]
    pub workspace_trusted: bool,
    #[serde(default)]
    pub enable_critic: bool,
    #[serde(default)]
    pub critic_model_name: Option<String>,
    #[serde(default)]
    pub critic_verdict: Option<CriticVerdict>,
    #[serde(default)]
    pub research_plan: Option<ResearchPlan>,
    pub last_error_code: Option<String>,
    #[serde(default)]
    pub last_error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}
