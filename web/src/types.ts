export type TaskStatus = "PENDING" | "RUNNING" | "COMPLETED" | "FAILED" | "CANCELLED";
export type TaskProfile = "standard" | "deep";
export type PlanItemStatus = "pending" | "investigating" | "verified" | "ruled_out";
export type SseConnectionState = "idle" | "connecting" | "live" | "reconnecting" | "closed";

export interface ResearchSubQuestion {
  id: string;
  question: string;
  status: PlanItemStatus;
  hypothesis: string;
  evidence_notes: string;
}

export interface ResearchPlan {
  objective: string;
  sub_questions: ResearchSubQuestion[];
  next_actions: string[];
  updated_at_step: number;
}

export interface TaskBudget {
  max_steps: number;
  max_context_tokens: number;
  max_total_tokens: number;
  max_attempts: number;
  max_validation_retries: number;
}

export interface ServerConfigResponse {
  version: string;
  llm_provider: string;
  default_model: string;
  critic_provider: string;
  critic_model: string;
  prompt_version: string;
  embedded_worker_enabled: boolean;
  desktop_mode?: boolean;
  allowed_workspace_roots: string[];
  profiles: Record<string, TaskBudget>;
}

export interface DecisionEntry {
  id: number;
  step_seq: number;
  lease_epoch: number;
  phase: string;
  decision: string;
  rationale: string;
  evidence_pointer: string;
  outcome: string;
  created_at: string | null;
}

export interface CriticIssue {
  severity: "high" | "medium" | "low";
  category:
    | "entailment_mismatch"
    | "contradicting_evidence"
    | "missed_defect"
    | "unsupported_scope";
  finding_index: number | null;
  source_path: string;
  page: number | null;
  start_line: number;
  end_line: number;
  counter_evidence_quote: string;
  explanation: string;
}

export interface CriticVerdict {
  verdict: "PASS" | "PASS_WITH_NOTES" | "REJECT";
  critic_model: string;
  author_model: string;
  same_model_warning: boolean;
  summary: string;
  issues: CriticIssue[];
  discarded_unverified_issues: number;
  attention_items: string[];
  checked_evidence: EvidenceMeta[];
  prompt_tokens?: number;
  completion_tokens?: number;
  steps_used?: number;
}

export interface TaskSummary {
  id: string;
  status: TaskStatus;
  cancel_requested: boolean;
  goal_prompt: string;
  workspace_root: string;
  lease_owner: string | null;
  lease_epoch: number;
  attempt_count: number;
  resume_count: number;
  uncertain_llm_calls: number;
  validation_retry_count: number;
  prompt_tokens: number;
  completion_tokens: number;
  model_name: string;
  prompt_version: string;
  workspace_trusted: boolean;
  enable_critic: boolean;
  critic_model_name: string | null;
  critic_verdict: CriticVerdict | null;
  research_plan: ResearchPlan | null;
  last_error_code: string | null;
  last_error_message: string | null;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
}

export interface CitationAnchor {
  source_path: string;
  page: number | null;
  start_line: number;
  end_line: number;
  quote_excerpt: string;
}

export interface FindingItem {
  title: string;
  claim: string;
  severity: "high" | "medium" | "low" | "info";
  citations: CitationAnchor[];
}

export interface ResearchReport {
  summary: string;
  detailed_analysis: string;
  findings: FindingItem[];
  limitations: string[];
}

export interface EvidenceMeta {
  source_path: string;
  page: number | null;
  start_line: number;
  end_line: number;
  file_sha256: string;
  extractor_version: "text-v1" | "pypdf-v1";
}

export interface CoalescedInterval {
  start_line: number;
  end_line: number;
}

export interface EvidenceLedgerEntry {
  source_path: string;
  page: number | null;
  coalesced_spans: CoalescedInterval[];
  file_sha256: string;
  extractor_version: "text-v1" | "pypdf-v1";
  read_count: number;
}

export interface ToolTraceEntry {
  id: string;
  tool_index: number;
  tool_call_id: string;
  tool_name: string;
  status: "PENDING" | "RUNNING" | "SUCCEEDED" | "FAILED";
  attempt_count: number;
  arguments: Record<string, unknown>;
  result_preview: string;
  evidence_meta: EvidenceMeta | null;
  error_message: string | null;
  duration_ms: number | null;
}

export interface StepTraceEntry {
  id: string;
  step_seq: number;
  phase: string;
  model_name: string | null;
  assistant_thought: string;
  prompt_tokens: number;
  completion_tokens: number;
  latency_ms: number | null;
  tools: ToolTraceEntry[];
}

export interface ValidationViolationCode {
  layer: "schema" | "provenance" | "anchor";
  code: string;
  finding_index: number | null;
  citation_index: number | null;
  message: string;
}

export interface ValidationVerdict {
  schema_passed: boolean;
  provenance_passed: boolean;
  anchor_passed: boolean;
  violations: ValidationViolationCode[];
}

export interface ValidationTraceEntry {
  id: string;
  step_id: string;
  retry_seq: number;
  schema_passed: boolean;
  provenance_passed: boolean;
  anchor_passed: boolean;
  violations: ValidationViolationCode[];
  created_at: string;
}

export interface AuditTraceEntry {
  id: number;
  lease_epoch: number;
  event_type: string;
  actor: string;
  payload: Record<string, unknown>;
  created_at: string;
}

export interface TraceableReportBundle {
  bundle_version: string;
  exported_at: string;
  task: TaskSummary;
  budget: TaskBudget;
  research_plan: ResearchPlan | null;
  report: ResearchReport | null;
  evidence_ledger: EvidenceLedgerEntry[];
  steps: StepTraceEntry[];
  validations: ValidationTraceEntry[];
  decisions: DecisionEntry[];
  audit_events: AuditTraceEntry[];
  verification: ValidationVerdict | null;
  critic_verdict: CriticVerdict | null;
  attention_items: string[];
  bundle_sha256: string;
}

export interface SourceLineItem {
  line_no: number;
  text: string;
  highlighted: boolean;
}

export interface SourceSnippetResponse {
  source_path: string;
  page: number | null;
  total_lines: number;
  highlight_start: number;
  highlight_end: number;
  window_start: number;
  window_end: number;
  current_sha256: string;
  recorded_sha256: string | null;
  sha256_status: "verified_unchanged" | "mutated_since_read" | "unread";
  lines: SourceLineItem[];
}

export interface StateNodeSpec {
  status: TaskStatus;
  is_terminal: boolean;
  summary: string;
}

export interface StateTransitionSpec {
  source: TaskStatus;
  target: TaskStatus;
  trigger: string;
  fencing_guard: string;
  invariant: string;
}

export interface StatechartResponse {
  nodes: StateNodeSpec[];
  transitions: StateTransitionSpec[];
  mermaid: string;
}

// --- Real-Time Desktop Folder Monitor Types ---

export type WatchEventKind =
  | "create"
  | "modify"
  | "delete"
  | "read"
  | "search"
  | "list"
  | "tool"
  | "revert";

export type WatchSource = "filesystem" | "hook" | "ratm_engine" | "user_revert";

export type AlertSeverity = "high" | "medium";

export interface SensitiveAlert {
  severity: AlertSeverity;
  rule: string;
  reason: string;
}

export type DiffLineKind = "context" | "added" | "removed";

export interface DiffLine {
  kind: DiffLineKind;
  old_line_no: number | null;
  new_line_no: number | null;
  text: string;
}

export interface DiffHunk {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  lines: DiffLine[];
}

export interface DetectedAgent {
  pid: number;
  name: string;
  kind: string;
  confidence: "high" | "medium" | string;
  cwd: string | null;
  args_preview: string;
  last_seen: string;
}

export interface FileHeatEntry {
  rel_path: string;
  name: string;
  is_dir: boolean;
  line_count: number;
  byte_size: number;
  is_binary: boolean;
  is_sensitive: boolean;
  touch_count: number;
  lines_added: number;
  lines_removed: number;
  last_event_kind: WatchEventKind | null;
  last_event_id: number | null;
  last_touched_at: string | null;
  current_sha256: string | null;
  modified_from_baseline: boolean;
  deleted: boolean;
}

export interface WatchEventSummary {
  id: number;
  timestamp: string;
  kind: WatchEventKind;
  source: WatchSource;
  rel_path: string;
  focus_start_line: number;
  focus_end_line: number;
  lines_added: number;
  lines_removed: number;
  agent_name: string;
  agent_pid: number | null;
  tool_name: string | null;
  summary: string;
  query: string | null;
  preview_line: string;
  alert: SensitiveAlert | null;
  before_sha256: string | null;
  after_sha256: string | null;
  can_revert: boolean;
}

export interface WatchEventDetail extends WatchEventSummary {
  hunks: DiffHunk[];
  before_lines: string[] | null;
  after_lines: string[] | null;
  truncated: boolean;
}

export interface WatchSessionStats {
  files_indexed: number;
  truncated_index: boolean;
  total_events: number;
  alert_count: number;
  modified_files_count: number;
}

export interface WatchStateResponse {
  active: boolean;
  root_path: string | null;
  root_name: string | null;
  started_at: string | null;
  stats: WatchSessionStats;
  detected_agents: DetectedAgent[];
  files: FileHeatEntry[];
  recent_events: WatchEventSummary[];
  latest_event_detail: WatchEventDetail | null;
}

export interface WatchFileViewResponse {
  rel_path: string;
  exists: boolean;
  is_binary: boolean;
  is_sensitive: boolean;
  line_count: number;
  current_sha256: string | null;
  baseline_sha256: string | null;
  modified_from_baseline: boolean;
  lines: string[];
  baseline_diff_hunks: DiffHunk[];
  recent_events: WatchEventSummary[];
}

export type RevertTarget = "before_event" | "session_baseline";

export interface RevertRequest {
  rel_path: string;
  target: RevertTarget;
  event_id?: number;
  expected_current_sha256?: string | null;
  force?: boolean;
}

export interface RevertResponse {
  reverted: boolean;
  rel_path: string;
  restored_sha256: string | null;
  deleted_file: boolean;
  event: WatchEventDetail;
}

export interface RevertConflict {
  rel_path: string;
  expected_sha256: string | null;
  current_sha256: string | null;
  message: string;
}

export type WatchStreamMessage =
  | {
      type: "watch_event";
      event: WatchEventDetail;
      file_entry: FileHeatEntry | null;
      stats: WatchSessionStats;
    }
  | {
      type: "agents_update";
      detected_agents: DetectedAgent[];
    }
  | {
      type: "session_reset";
      root_path: string | null;
      root_name: string | null;
    };
