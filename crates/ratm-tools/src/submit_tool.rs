//! Canonical terminal tool specification for `submit_report`.

use ratm_domain::llm::ToolSpec;
use serde_json::json;

pub const SUBMIT_REPORT_TOOL_NAME: &str = "submit_report";

/// Return the terminal `submit_report` tool spec used across all LLM providers.
#[must_use]
pub fn build_submit_report_tool_spec() -> ToolSpec {
    ToolSpec {
        name: SUBMIT_REPORT_TOOL_NAME.to_string(),
        description: "Submit the final grounded ResearchReport once all cited spans have been inspected via read_file_lines or read_pdf_pages. Do not invoke alongside other tools.".to_string(),
        parameters_json_schema: json!({
            "type": "object",
            "properties": {
                "summary": { "type": "string", "minLength": 20 },
                "detailed_analysis": { "type": "string", "default": "" },
                "findings": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "minLength": 3, "maxLength": 200 },
                            "claim": { "type": "string", "minLength": 10 },
                            "severity": {
                                "type": "string",
                                "enum": ["high", "medium", "low", "info"],
                                "default": "medium"
                            },
                            "citations": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "source_path": { "type": "string", "minLength": 1 },
                                        "page": { "type": ["integer", "null"], "minimum": 1 },
                                        "start_line": { "type": "integer", "minimum": 1 },
                                        "end_line": { "type": "integer", "minimum": 1 },
                                        "quote_excerpt": { "type": "string", "minLength": 1 }
                                    },
                                    "required": ["source_path", "start_line", "end_line", "quote_excerpt"]
                                }
                            }
                        },
                        "required": ["title", "claim", "citations"]
                    }
                },
                "limitations": {
                    "type": "array",
                    "items": { "type": "string" },
                    "default": []
                }
            },
            "required": ["summary", "findings"]
        }),
    }
}
