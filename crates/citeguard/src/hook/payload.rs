use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use citeguard_core::REPAIR_FEEDBACK_PREFIX;
use regex::Regex;
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
pub struct PostToolUsePayload {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub tool_response: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StopPayload {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    #[serde(default)]
    pub stop_hook_active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptSnapshot {
    pub last_assistant_text: Option<String>,
    pub originating_human_turn_id: String,
}

pub fn read_transcript_snapshot(transcript_path: &Path) -> Result<TranscriptSnapshot, String> {
    let raw = fs::read_to_string(transcript_path)
        .map_err(|e| format!("read transcript '{}': {e}", transcript_path.display()))?;
    Ok(parse_transcript_jsonl(&raw))
}

#[derive(Default)]
struct ExtractedContent {
    has_non_empty_text: bool,
    text_parts: Vec<String>,
}

impl ExtractedContent {
    fn extract_text(&self) -> String {
        self.text_parts.join("\n")
    }

    fn is_originating_human_prompt(&self) -> bool {
        self.has_non_empty_text && !self.extract_text().contains(REPAIR_FEEDBACK_PREFIX)
    }
}

struct ContentBlockSeed;

impl<'de> de::DeserializeSeed<'de> for ContentBlockSeed {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct BlockVisitor;

        impl<'de> Visitor<'de> for BlockVisitor {
            type Value = Option<String>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a transcript content item")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut is_text_type = false;
                let mut text_val: Option<String> = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "type" => {
                            let val: Option<Cow<'de, str>> = map.next_value().ok().flatten();
                            is_text_type = val.as_deref() == Some("text");
                        }
                        "text" => {
                            text_val = map
                                .next_value::<Option<Cow<'de, str>>>()
                                .ok()
                                .flatten()
                                .map(Cow::into_owned);
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(if is_text_type { text_val } else { None })
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }

        deserializer.deserialize_any(BlockVisitor)
    }
}

impl<'de> Deserialize<'de> for ExtractedContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ContentVisitor;

        impl<'de> Visitor<'de> for ContentVisitor {
            type Value = ExtractedContent;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("transcript content string or block array")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ExtractedContent {
                    has_non_empty_text: !v.trim().is_empty(),
                    text_parts: vec![v.to_string()],
                })
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(ExtractedContent {
                    has_non_empty_text: !v.trim().is_empty(),
                    text_parts: vec![v],
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = ExtractedContent::default();
                while let Some(maybe_text) = seq.next_element_seed(ContentBlockSeed)? {
                    if let Some(t) = maybe_text {
                        if !t.trim().is_empty() {
                            out.has_non_empty_text = true;
                        }
                        out.text_parts.push(t);
                    }
                }
                Ok(out)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ExtractedContent::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ExtractedContent::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ExtractedContent::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ExtractedContent::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ExtractedContent::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ExtractedContent::default())
            }
        }

        deserializer.deserialize_any(ContentVisitor)
    }
}

#[derive(Deserialize)]
struct RawTranscriptEntry<'a> {
    #[serde(rename = "isMeta", default)]
    is_meta: Option<bool>,
    #[serde(rename = "isSidechain", default)]
    is_sidechain: Option<bool>,
    #[serde(rename = "type", borrow, default)]
    entry_type: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    uuid: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    message: Option<RawTranscriptMessage<'a>>,
    #[serde(default)]
    content: Option<ExtractedContent>,
}

#[derive(Deserialize)]
struct RawTranscriptMessage<'a> {
    #[serde(borrow, default)]
    role: Option<Cow<'a, str>>,
    #[serde(default)]
    content: Option<ExtractedContent>,
}

#[must_use]
pub fn parse_transcript_jsonl(jsonl: &str) -> TranscriptSnapshot {
    let mut last_assistant: Option<String> = None;
    let mut last_user_turn_id: Option<String> = None;
    let mut user_turn_counter = 0usize;

    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RawTranscriptEntry<'_>>(trimmed) else {
            continue;
        };

        if entry.is_meta == Some(true) || entry.is_sidechain == Some(true) {
            continue;
        }

        let role = entry
            .message
            .as_ref()
            .and_then(|m| m.role.as_deref())
            .or(entry.entry_type.as_deref())
            .unwrap_or("");

        let content_val = entry
            .message
            .as_ref()
            .and_then(|m| m.content.as_ref())
            .or(entry.content.as_ref());

        match role {
            "user" => {
                if let Some(cv) = content_val
                    && cv.is_originating_human_prompt()
                {
                    user_turn_counter += 1;
                    let uid = entry
                        .uuid
                        .map(Cow::into_owned)
                        .unwrap_or_else(|| format!("turn-{user_turn_counter}"));
                    last_user_turn_id = Some(uid);
                }
            }
            "assistant" => {
                if let Some(cv) = content_val {
                    let text = cv.extract_text();
                    if !text.trim().is_empty() {
                        last_assistant = Some(text);
                    }
                }
            }
            _ => {}
        }
    }

    TranscriptSnapshot {
        last_assistant_text: last_assistant,
        originating_human_turn_id: last_user_turn_id.unwrap_or_else(|| "turn-0".to_string()),
    }
}

fn extract_text_from_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if item.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = item.get("text").and_then(Value::as_str)
                {
                    parts.push(t);
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

#[must_use]
pub fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[must_use]
pub fn i64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                return Some(n);
            }
        }
    }
    None
}

#[must_use]
pub fn extract_grep_hits(tool_input: &Value, tool_response: &Value) -> Vec<(String, i64)> {
    let mut hits = Vec::new();

    if let Some(obj) = tool_response.as_object() {
        if let Some(arr) = obj.get("matches").and_then(Value::as_array) {
            for item in arr {
                if let Some(m) = item.as_object()
                    && let Some(file) = str_field(m, &["file", "file_path", "path"])
                    && let Some(line) = i64_field(m, &["line", "line_number", "lineNumber"])
                    && line >= 1
                {
                    hits.push((file, line));
                }
            }
            if !hits.is_empty() {
                return hits;
            }
        }

        if let Some(content) = str_field(obj, &["content", "stdout", "output", "text"]) {
            parse_grep_text(&content, tool_input, &mut hits);
            return hits;
        }
    }

    if let Some(arr) = tool_response.as_array() {
        let joined = extract_text_from_content(&Value::Array(arr.clone()));
        if !joined.is_empty() {
            parse_grep_text(&joined, tool_input, &mut hits);
            return hits;
        }
    }

    if let Some(s) = tool_response.as_str() {
        parse_grep_text(s, tool_input, &mut hits);
    }

    hits
}

fn grep_colon_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+?):(\d+):").expect("valid grep colon regex"))
}

fn grep_context_ext_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^([^\s:]+?\.[A-Za-z][A-Za-z0-9_]*)-([1-9]\d*)-")
            .expect("valid grep context ext regex")
    })
}

fn grep_context_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([^\s:]+?)-([1-9]\d*)-").expect("valid grep context regex"))
}

fn parse_grep_text(text: &str, tool_input: &Value, out: &mut Vec<(String, i64)>) {
    let default_target = tool_input
        .as_object()
        .and_then(|m| str_field(m, &["path", "file_path"]));

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line == "--" {
            continue;
        }

        if let Some(hit) = parse_grep_regex_hit(grep_colon_re(), line)
            .or_else(|| parse_grep_regex_hit(grep_context_ext_re(), line))
            .or_else(|| parse_grep_regex_hit(grep_context_re(), line))
        {
            out.push(hit);
            continue;
        }

        if let Some(ref target) = default_target
            && let Some(line_no) = parse_leading_line_number(line)
        {
            out.push((target.clone(), line_no));
        }
    }
}

fn parse_grep_regex_hit(re: &Regex, line: &str) -> Option<(String, i64)> {
    let cap = re.captures(line)?;
    let path = cap.get(1)?.as_str();
    if path.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let line_no = cap.get(2)?.as_str().parse::<i64>().ok()?;
    (line_no >= 1).then(|| (path.to_string(), line_no))
}

fn parse_leading_line_number(line: &str) -> Option<i64> {
    let idx = line.find([':', '-'])?;
    if idx == 0 {
        return None;
    }
    let num_str = &line[..idx];
    if !num_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let num: i64 = num_str.parse().ok()?;
    (num >= 1).then_some(num)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_transcript_jsonl_ignoring_tool_result_meta_and_hook_feedback() {
        let jsonl = r#"
{"type":"user","uuid":"u-1","message":{"role":"user","content":"Audit src/lib.rs"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/lib.rs"}}]}}
{"type":"user","uuid":"u-tool","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"1->ok"}]}}
{"type":"user","uuid":"u-meta","isMeta":true,"message":{"role":"user","content":"synthetic meta"}}
{"type":"user","uuid":"u-hook","message":{"role":"user","content":"Citation verification FAILED (citeguard 3-layer deterministic verifier)."}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Final report with [[src/lib.rs#L1 | \"pub fn hello_world_example()\"]]"}]}}
"#;
        let snap = parse_transcript_jsonl(jsonl);
        assert_eq!(snap.originating_human_turn_id, "u-1");
        assert!(
            snap.last_assistant_text
                .as_deref()
                .unwrap()
                .contains("Final report")
        );
    }

    #[test]
    fn extracts_grep_hits_from_structured_hyphenated_and_text_responses() {
        let structured = json!({
            "matches": [
                {"file": "src/a.rs", "line": 12, "content": "fn foo()"},
                {"file": "src/b.rs", "line": 30, "content": "fn bar()"}
            ]
        });
        assert_eq!(
            extract_grep_hits(&json!({}), &structured),
            vec![("src/a.rs".to_string(), 12), ("src/b.rs".to_string(), 30)]
        );

        let text_resp = json!({
            "mode": "content",
            "content": "crates/citeguard-core/src/a.rs:10:let x = 1;\ncrates/citeguard-core/src/a.rs-11-let y = 2;\n--\nsrc/b.rs:5:fn z()"
        });
        assert_eq!(
            extract_grep_hits(&json!({"output_mode": "content"}), &text_resp),
            vec![
                ("crates/citeguard-core/src/a.rs".to_string(), 10),
                ("crates/citeguard-core/src/a.rs".to_string(), 11),
                ("src/b.rs".to_string(), 5),
            ]
        );

        let single_file = json!({"content": "42:matched line"});
        assert_eq!(
            extract_grep_hits(&json!({"path": "src/single.rs"}), &single_file),
            vec![("src/single.rs".to_string(), 42)]
        );
    }

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        fn reference_parse_transcript_jsonl(jsonl: &str) -> TranscriptSnapshot {
            let mut last_assistant: Option<String> = None;
            let mut last_user_turn_id: Option<String> = None;
            let mut user_turn_counter = 0usize;

            for line in jsonl.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let Some(obj) = val.as_object() else {
                    continue;
                };
                if obj.get("isMeta").and_then(Value::as_bool) == Some(true)
                    || obj.get("isSidechain").and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                let entry_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
                let msg = obj.get("message").and_then(Value::as_object);
                let role = msg
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or(entry_type);
                let content_val = msg
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"));
                match role {
                    "user" => {
                        if let Some(cv) = content_val {
                            let has_text = match cv {
                                Value::String(s) => !s.trim().is_empty(),
                                Value::Array(items) => items.iter().any(|item| {
                                    item.get("type").and_then(Value::as_str) == Some("text")
                                        && item
                                            .get("text")
                                            .and_then(Value::as_str)
                                            .is_some_and(|s| !s.trim().is_empty())
                                }),
                                _ => false,
                            };
                            if has_text
                                && !extract_text_from_content(cv).contains(REPAIR_FEEDBACK_PREFIX)
                            {
                                user_turn_counter += 1;
                                let uid = obj
                                    .get("uuid")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string)
                                    .unwrap_or_else(|| format!("turn-{user_turn_counter}"));
                                last_user_turn_id = Some(uid);
                            }
                        }
                    }
                    "assistant" => {
                        if let Some(cv) = content_val {
                            let text = extract_text_from_content(cv);
                            if !text.trim().is_empty() {
                                last_assistant = Some(text);
                            }
                        }
                    }
                    _ => {}
                }
            }

            TranscriptSnapshot {
                last_assistant_text: last_assistant,
                originating_human_turn_id: last_user_turn_id
                    .unwrap_or_else(|| "turn-0".to_string()),
            }
        }

        proptest! {
            #[test]
            fn typed_transcript_parser_matches_reference_value_parser(
                frames in prop::collection::vec(0u8..7, 0..25)
            ) {
                let mut lines = Vec::new();
                for (i, kind) in frames.iter().enumerate() {
                    let line = match kind {
                        0 => json!({"type":"user","uuid":format!("u-{i}"),"message":{"role":"user","content":format!("Prompt {i}")}}).to_string(),
                        1 => json!({"type":"user","uuid":format!("tr-{i}"),"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"big payload"}]}}).to_string(),
                        2 => json!({"type":"user","uuid":format!("meta-{i}"),"isMeta":true,"message":{"role":"user","content":"meta"}}).to_string(),
                        3 => json!({"type":"user","uuid":format!("side-{i}"),"isSidechain":true,"message":{"role":"user","content":"sidechain"}}).to_string(),
                        4 => json!({"type":"user","uuid":format!("fb-{i}"),"message":{"role":"user","content":format!("{REPAIR_FEEDBACK_PREFIX} fix this")}}).to_string(),
                        5 => json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":format!("Reply {i}")}, 123]}}).to_string(),
                        _ => "{corrupt json line".to_string(),
                    };
                    lines.push(line);
                }
                let jsonl = lines.join("\n");
                prop_assert_eq!(
                    parse_transcript_jsonl(&jsonl),
                    reference_parse_transcript_jsonl(&jsonl)
                );
            }

            #[test]
            fn grep_text_extractor_handles_arbitrary_hyphenated_paths(
                dir in "[a-z][a-z0-9-]{1,8}",
                file in "[a-z][a-z0-9-]{1,8}",
                line_a in 1i64..5000,
                line_b in 1i64..5000
            ) {
                let rel = format!("{dir}/{file}.rs");
                let text = format!("{rel}:{line_a}:fn match_hit() {{}}\n{rel}-{line_b}-// context\n");
                let hits = extract_grep_hits(&json!({}), &json!({"content": text}));
                prop_assert_eq!(hits, vec![(rel.clone(), line_a), (rel, line_b)]);
            }
        }
    }
}
