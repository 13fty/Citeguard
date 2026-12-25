//! Controlled `update_plan` tool specification and parser for autonomous long-horizon planning.

use ratm_domain::errors::DomainError;
use ratm_domain::llm::ToolSpec;
use ratm_domain::models::{ResearchPlan, ResearchSubQuestion};
use serde::Deserialize;
use serde_json::{Value, json};

pub const UPDATE_PLAN_TOOL_NAME: &str = "update_plan";

#[derive(Debug, Deserialize)]
struct UpdatePlanArgs {
    objective: String,
    sub_questions: Vec<ResearchSubQuestion>,
    #[serde(default)]
    next_actions: Vec<String>,
}

/// Strip optional Markdown ```` ```json ... ``` ```` fences emitted by some OpenAI-compatible models.
#[must_use]
pub fn strip_json_fences(raw_text: &str) -> String {
    let stripped = raw_text.trim();
    if stripped.starts_with("```") {
        let mut lines: Vec<&str> = stripped.lines().collect();
        if lines.first().is_some_and(|l| l.starts_with("```")) {
            lines.remove(0);
        }
        if lines.last().is_some_and(|l| l.trim() == "```") {
            lines.pop();
        }
        return lines.join("\n").trim().to_string();
    }
    stripped.to_string()
}

/// Validate `update_plan` JSON arguments (unwrapping optional `{"plan": ...}`).
pub fn parse_update_plan_args(
    raw_arguments_json: &str,
    step_seq: i64,
) -> Result<ResearchPlan, DomainError> {
    let cleaned = strip_json_fences(raw_arguments_json);
    let mut parsed_any: Value = serde_json::from_str(&cleaned).map_err(|exc| {
        DomainError::ToolValidation(format!(
            "Invalid JSON passed to '{UPDATE_PLAN_TOOL_NAME}': {exc}"
        ))
    })?;

    if let Some(obj) = parsed_any.as_object()
        && obj.contains_key("plan")
        && obj.get("plan").is_some_and(Value::is_object)
        && !obj.contains_key("objective")
        && let Some(inner) = obj.get("plan").cloned()
    {
        parsed_any = inner;
    }

    let args: UpdatePlanArgs = serde_json::from_value(parsed_any).map_err(|exc| {
        DomainError::ToolValidation(format!(
            "Invalid arguments for tool '{UPDATE_PLAN_TOOL_NAME}': {exc}"
        ))
    })?;

    let plan = ResearchPlan {
        objective: args.objective,
        sub_questions: args.sub_questions,
        next_actions: args.next_actions,
        updated_at_step: step_seq,
    };
    plan.validate().map_err(|msg| {
        DomainError::ToolValidation(format!(
            "Invalid arguments for tool '{UPDATE_PLAN_TOOL_NAME}': {msg}"
        ))
    })?;
    Ok(plan)
}

/// Return the `update_plan` control tool spec exposed to LLM providers.
#[must_use]
pub fn build_update_plan_tool_spec() -> ToolSpec {
    ToolSpec {
        name: UPDATE_PLAN_TOOL_NAME.to_string(),
        description: "Create or update the persistent ResearchPlan (decomposed sub-questions, hypotheses, status transitions, confirmed file:line evidence notes, and next actions). Persisted across context folding and crash recovery.".to_string(),
        parameters_json_schema: json!({
            "type": "object",
            "properties": {
                "objective": {
                    "type": "string",
                    "minLength": 5,
                    "maxLength": 1000,
                    "description": "Clear statement of the overall research goal and synthesis target."
                },
                "sub_questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 15,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "minLength": 1, "maxLength": 32 },
                            "question": { "type": "string", "minLength": 3, "maxLength": 500 },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "investigating", "verified", "ruled_out"],
                                "default": "pending"
                            },
                            "hypothesis": { "type": "string", "maxLength": 1000, "default": "" },
                            "evidence_notes": { "type": "string", "maxLength": 1500, "default": "" }
                        },
                        "required": ["id", "question"]
                    }
                },
                "next_actions": {
                    "type": "array",
                    "maxItems": 10,
                    "items": { "type": "string" },
                    "default": []
                }
            },
            "required": ["objective", "sub_questions"]
        }),
    }
}
