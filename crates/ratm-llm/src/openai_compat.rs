//! OpenAI-compatible HTTP LLM provider supporting OpenAI, DeepSeek, OpenRouter, Ollama, and vLLM.

use std::time::Duration;

use async_trait::async_trait;
use ratm_domain::errors::DomainError;
use ratm_domain::llm::{
    ChatMessage, ChatRole, LlmProvider, LlmResponse, LlmToolCallRequest, TokenUsage, ToolSpec,
};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

fn serialize_message(msg: &ChatMessage) -> Value {
    if msg.role == ChatRole::Assistant && !msg.tool_calls.is_empty() {
        let tool_calls: Vec<Value> = msg
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.call_id,
                    "type": "function",
                    "function": {
                        "name": tc.tool_name,
                        "arguments": tc.raw_arguments_json,
                    }
                })
            })
            .collect();
        let content_val = if msg.content.is_empty() {
            Value::Null
        } else {
            Value::String(msg.content.clone())
        };
        return json!({
            "role": "assistant",
            "content": content_val,
            "tool_calls": tool_calls,
        });
    }
    if msg.role == ChatRole::Tool {
        return json!({
            "role": "tool",
            "tool_call_id": msg.tool_call_id.as_deref().unwrap_or(""),
            "content": msg.content,
        });
    }
    json!({
        "role": msg.role.as_str(),
        "content": msg.content,
    })
}

fn serialize_tool(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.parameters_json_schema,
        }
    })
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Debug, Deserialize)]
struct WireChoice {
    message: WireMessage,
}

#[derive(Debug, Deserialize)]
struct WireMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WireToolCall>>,
}

#[derive(Debug, Deserialize)]
struct WireToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: WireFunctionCall,
}

#[derive(Debug, Deserialize)]
struct WireFunctionCall {
    name: String,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    completion_tokens: Option<i64>,
}

/// Thin HTTP adapter over OpenAI `/chat/completions` translating provider errors into domain taxonomy.
pub struct OpenAiCompatProvider {
    client: reqwest::Client,
    endpoint_url: String,
    api_key: String,
}

impl OpenAiCompatProvider {
    #[must_use]
    pub fn new(base_url: &str, api_key: &str, timeout_seconds: f64) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs_f64(timeout_seconds.max(1.0)))
            .build()
            .expect("reqwest client builder");
        let trimmed = base_url.trim_end_matches('/');
        let endpoint_url = if trimmed.ends_with("/chat/completions") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/chat/completions")
        };
        let key = if api_key.trim().is_empty() {
            "sk-placeholder-for-local-endpoint".to_string()
        } else {
            api_key.to_string()
        };
        Self {
            client,
            endpoint_url,
            api_key: key,
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        model_name: &str,
    ) -> Result<LlmResponse, DomainError> {
        let wire_messages: Vec<Value> = messages.iter().map(serialize_message).collect();
        let mut body = json!({
            "model": model_name,
            "messages": wire_messages,
        });
        if !tools.is_empty() {
            let wire_tools: Vec<Value> = tools.iter().map(serialize_tool).collect();
            body["tools"] = Value::Array(wire_tools);
        }

        let resp = self
            .client
            .post(&self.endpoint_url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|exc| DomainError::provider_unavailable(format!("HTTP error: {exc}")))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|exc| DomainError::provider_unavailable(format!("Body read error: {exc}")))?;

        if !status.is_success() {
            return match status {
                StatusCode::TOO_MANY_REQUESTS => Err(DomainError::provider_rate_limited(text)),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(DomainError::fatal(
                    "PROVIDER_AUTH_FAILED",
                    "LLM authentication failed",
                )),
                StatusCode::BAD_REQUEST => {
                    let lowered = text.to_ascii_lowercase();
                    if lowered.contains("context_length")
                        || lowered.contains("maximum context")
                        || lowered.contains("too long")
                    {
                        Err(DomainError::ContextLengthExceeded(text))
                    } else {
                        Err(DomainError::fatal(
                            "PROVIDER_BAD_REQUEST",
                            format!("Provider BadRequestError: {text}"),
                        ))
                    }
                }
                s if s.is_server_error() => Err(DomainError::provider_unavailable(format!(
                    "HTTP {}: {text}",
                    s.as_u16()
                ))),
                other => Err(DomainError::provider_unavailable(format!(
                    "HTTP {}: {text}",
                    other.as_u16()
                ))),
            };
        }

        let parsed: WireResponse = serde_json::from_str(&text).map_err(|exc| {
            DomainError::provider_unavailable(format!("Malformed provider JSON response: {exc}"))
        })?;

        let Some(first) = parsed.choices.into_iter().next() else {
            return Err(DomainError::provider_unavailable(
                "LLM provider returned empty choices list",
            ));
        };

        let mut parsed_calls = Vec::new();
        for tc in first.message.tool_calls.unwrap_or_default() {
            if tc.kind == "function" {
                parsed_calls.push(LlmToolCallRequest {
                    call_id: tc.id,
                    tool_name: tc.function.name,
                    raw_arguments_json: tc.function.arguments.unwrap_or_else(|| "{}".to_string()),
                });
            }
        }

        let mut content_text = first.message.content.unwrap_or_default();
        if content_text.is_empty()
            && let Some(reasoning) = first.message.reasoning_content
            && !reasoning.trim().is_empty()
        {
            content_text = reasoning.trim().to_string();
        }

        let usage = parsed
            .usage
            .map_or_else(TokenUsage::default, |u| TokenUsage {
                prompt_tokens: u.prompt_tokens.unwrap_or(0).max(0),
                completion_tokens: u.completion_tokens.unwrap_or(0).max(0),
            });

        Ok(LlmResponse {
            content: content_text,
            tool_calls: parsed_calls,
            usage,
            model_name: parsed.model.unwrap_or_else(|| model_name.to_string()),
        })
    }
}
