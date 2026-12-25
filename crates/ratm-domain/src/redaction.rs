//! Secret redaction helpers applied to structured logs, audit payloads, and decisions.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

pub const REDACTED_PLACEHOLDER: &str = "***REDACTED***";

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"\bsk-[A-Za-z0-9_-]{12,}\b").expect("valid sk regex"),
        Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{8,}\b").expect("valid bearer regex"),
        Regex::new(r#"(?i)(api[_-]?key|token|secret|password)\s*[:=]\s*['"]?[^\s,'"]{6,}"#)
            .expect("valid inline secret regex"),
    ]
});

const SENSITIVE_KEY_SUBSTRINGS: &[&str] = &[
    "api_key",
    "apikey",
    "token",
    "secret",
    "password",
    "authorization",
];

/// Mask bearer tokens, API keys, and inline credentials from a string.
#[must_use]
pub fn redact_text(value: &str) -> String {
    let mut redacted = value.to_string();
    for pat in SECRET_PATTERNS.iter() {
        redacted = pat
            .replace_all(&redacted, REDACTED_PLACEHOLDER)
            .into_owned();
    }
    redacted
}

fn is_sensitive_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    if lowered.ends_with("_tokens")
        || matches!(
            lowered.as_str(),
            "prompt_tokens" | "completion_tokens" | "max_total_tokens" | "max_context_tokens"
        )
    {
        return false;
    }
    SENSITIVE_KEY_SUBSTRINGS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Recursively redact secrets inside nested JSON objects, arrays, and strings.
#[must_use]
pub fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_text(s)),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_json_value).collect()),
        Value::Object(map) => Value::Object(redact_json_map(map)),
        other => other.clone(),
    }
}

/// Deep-copy a JSON object map with sensitive keys and secret patterns masked.
#[must_use]
pub fn redact_json_map(map: &Map<String, Value>) -> Map<String, Value> {
    let mut clean = Map::with_capacity(map.len());
    for (k, v) in map {
        if is_sensitive_key(k) {
            clean.insert(k.clone(), Value::String(REDACTED_PLACEHOLDER.to_string()));
        } else {
            clean.insert(k.clone(), redact_json_value(v));
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_secrets_while_preserving_token_counters() {
        let raw = json!({
            "api_key": "supersecret123",
            "prompt_tokens": 500,
            "note": "Authorization: Bearer abcdef123456 and sk-1234567890abcdef"
        });
        let cleaned = redact_json_value(&raw);
        assert_eq!(cleaned["api_key"], REDACTED_PLACEHOLDER);
        assert_eq!(cleaned["prompt_tokens"], 500);
        let note = cleaned["note"].as_str().unwrap();
        assert!(!note.contains("abcdef123456"));
        assert!(!note.contains("sk-1234567890abcdef"));
    }
}
