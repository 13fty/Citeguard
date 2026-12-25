//! Markdown parser for inline `[[path#Lstart(-Lend)? | "quote"]]` citations
//! and plain `path:line` / `path#Lline` references.

use std::sync::OnceLock;

use regex::Regex;

use crate::model::{Citation, MalformedCitation, ParsedDocument, PlainRef};

/// Parse inline citations, malformed citation candidates, and plain file-line
/// references from Markdown text while ignoring fenced code blocks (` ``` ` / `~~~`).
#[must_use]
pub fn parse_markdown(markdown: &str) -> ParsedDocument {
    let mut doc = ParsedDocument::default();
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim_start();
        if let Some((fence_ch, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_ch, fence_len) {
                in_fence = None;
            }
            continue;
        }
        if let Some(fence) = detect_opening_fence(trimmed) {
            in_fence = Some(fence);
            continue;
        }

        let excluded_ranges = scan_line_citations(raw_line, &mut doc);
        scan_line_plain_refs(raw_line, &excluded_ranges, &mut doc.plain_refs);
    }

    doc
}

fn detect_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    // CommonMark: backtick info strings cannot contain backticks (prevents inline ```foo``` false positives).
    if first == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, fence_ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

/// Scan a single line for `[[...]]` citation blocks, returning byte ranges that were
/// consumed by citation candidates so plain-ref scanning skips them.
fn scan_line_citations(line: &str, doc: &mut ParsedDocument) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut excluded = Vec::new();
    let mut i = 0;

    while i + 1 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let start = i;
            if let Some(end_close) = find_citation_close(line, i + 2) {
                let inner = &line[i + 2..end_close];
                let raw = &line[start..end_close + 2];
                if looks_like_citation_candidate(inner) {
                    excluded.push((start, end_close + 2));
                    match parse_citation_inner(inner, raw) {
                        Ok(citation) => doc.citations.push(citation),
                        Err(reason) => doc.malformed.push(MalformedCitation {
                            raw: raw.to_string(),
                            reason,
                        }),
                    }
                }
                i = end_close + 2;
                continue;
            } else {
                // Unclosed `[[...` that looks like a citation attempt (contains `#L` or `|`)
                let rest = &line[i + 2..];
                if looks_like_citation_candidate(rest) {
                    excluded.push((start, line.len()));
                    doc.malformed.push(MalformedCitation {
                        raw: line[start..].to_string(),
                        reason: "Unterminated citation bracket `[[...]]` or unclosed quote on line"
                            .to_string(),
                    });
                    break;
                }
            }
        }
        i += 1;
    }

    excluded
}

/// Find the byte index of the closing `]]` starting from `from`, respecting double-quoted
/// strings with `\"` escapes so `]]` inside a quote does not close the citation prematurely.
fn find_citation_close(line: &str, from: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = from;
    let mut in_quote = false;
    let mut seen_pipe = false;

    while i < bytes.len() {
        if in_quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }

        if bytes[i] == b'|' {
            seen_pipe = true;
            i += 1;
            continue;
        }
        if seen_pipe && bytes[i] == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        if bytes[i] == b']' && i + 1 < bytes.len() && bytes[i + 1] == b']' {
            return Some(i);
        }
        i += 1;
    }

    None
}

fn looks_like_citation_candidate(inner: &str) -> bool {
    inner.contains("#L") || inner.contains("#l") || inner.contains('|') || has_hash_digits(inner)
}

fn has_hash_digits(s: &str) -> bool {
    let Some(pos) = s.find('#') else {
        return false;
    };
    s[pos + 1..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
}

fn parse_citation_inner(inner: &str, raw: &str) -> Result<Citation, String> {
    // Split at the first `|` outside quotes (paths & line numbers cannot contain `|`)
    let Some(pipe_idx) = inner.find('|') else {
        return Err(
            "Missing `|` separator; expected `[[path#L<start>(-L<end>)? | \"verbatim quote\"]]`"
                .to_string(),
        );
    };

    let target = inner[..pipe_idx].trim();
    let quote_part = inner[pipe_idx + 1..].trim();

    let (source_path, start_line, end_line) = parse_target_span(target)?;
    let quote_excerpt = parse_quoted_excerpt(quote_part)?;

    Ok(Citation {
        source_path,
        start_line,
        end_line,
        quote_excerpt,
        raw: Some(raw.to_string()),
    })
}

fn parse_target_span(target: &str) -> Result<(String, i64, i64), String> {
    let Some(hash_idx) = target.rfind('#') else {
        return Err(format!(
            "Citation target '{target}' missing `#L<line>` anchor"
        ));
    };

    let path = target[..hash_idx].trim();
    if path.is_empty() {
        return Err("Citation path before `#L` must not be empty".to_string());
    }
    if path.contains([']', '#', '|']) {
        return Err(format!(
            "Citation path '{path}' contains forbidden character (`]`, `#`, or `|`)"
        ));
    }

    let anchor = target[hash_idx + 1..].trim();
    let Some(rest) = anchor.strip_prefix('L') else {
        return Err(format!(
            "Citation line anchor '#{anchor}' must start with `#L` (e.g. `#L40` or `#L40-L52`)"
        ));
    };

    let (start_str, end_str) = if let Some((s, e)) = rest.split_once('-') {
        let Some(e_num) = e.strip_prefix('L') else {
            return Err(format!(
                "Citation line range '#L{rest}' must use `#L<start>-L<end>` format"
            ));
        };
        (s, e_num)
    } else {
        (rest, rest)
    };

    let start_line: i64 = start_str
        .parse()
        .map_err(|_| format!("Invalid start line '{start_str}' in citation target '{target}'"))?;
    let end_line: i64 = end_str
        .parse()
        .map_err(|_| format!("Invalid end line '{end_str}' in citation target '{target}'"))?;

    if start_line < 1 || end_line < 1 {
        return Err(format!(
            "Citation line numbers must be >= 1 (got L{start_line}-L{end_line})"
        ));
    }
    if end_line < start_line {
        return Err(format!(
            "Citation end_line ({end_line}) must be >= start_line ({start_line})"
        ));
    }

    Ok((path.to_string(), start_line, end_line))
}

fn parse_quoted_excerpt(raw_quote: &str) -> Result<String, String> {
    if !raw_quote.starts_with('"') || !raw_quote.ends_with('"') || raw_quote.len() < 2 {
        return Err(
            "Citation excerpt after `|` must be wrapped in double quotes `\"...\"`".to_string(),
        );
    }

    let inner = &raw_quote[1..raw_quote.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&'"') = chars.peek() {
                chars.next();
                out.push('"');
            } else {
                // Keep other escape sequences (e.g. `\n`, `\d`, `\s` in source code quotes) verbatim.
                out.push('\\');
            }
        } else if ch == '"' {
            return Err(
                "Unescaped `\"` inside citation quote; escape internal double quotes as `\\\"`"
                    .to_string(),
            );
        } else {
            out.push(ch);
        }
    }

    if out.trim().is_empty() {
        return Err("Citation quote_excerpt must not be empty".to_string());
    }

    Ok(out)
}

fn plain_ref_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches `path/to/file.ext:42`, `path/to/file.ext:42-50`, `path/to/file.ext#L42`,
        // `path/to/file.ext#L42-L50`, and `path/to/file.ext#L42-50`.
        // Path must begin with `./` or a non-slash segment so URLs like `https://host/a.rs:42`
        // cannot match starting at `//`.
        Regex::new(
            r"(?P<path>(?:\./)?[A-Za-z0-9_.\-][A-Za-z0-9_.\-/]*?\.[A-Za-z][A-Za-z0-9]{0,7})(?::(?P<c_start>\d+)(?:-(?P<c_end>\d+))?|#L(?P<h_start>\d+)(?:-L?(?P<h_end>\d+))?)\b",
        )
        .expect("valid plain ref regex")
    })
}

fn scan_line_plain_refs(line: &str, excluded: &[(usize, usize)], out: &mut Vec<PlainRef>) {
    let re = plain_ref_regex();
    for cap in re.captures_iter(line) {
        let Some(m) = cap.get(0) else {
            continue;
        };
        if excluded
            .iter()
            .any(|&(s, e)| m.start() >= s && m.end() <= e)
        {
            continue;
        }

        // Skip URLs like `https://example.com/a.rs:42` or `file:///...`
        let prefix = &line[..m.start()];
        if prefix.ends_with("://")
            || prefix.ends_with("http://")
            || prefix.ends_with("https://")
            || prefix.ends_with("file://")
            || has_url_scheme_before(prefix)
        {
            continue;
        }
        // Skip paths immediately preceded by `/` (absolute filesystem path) or word chars
        if let Some(prev) = prefix.chars().next_back()
            && (prev == '/' || prev.is_ascii_alphanumeric() || prev == '_')
        {
            continue;
        }

        let path = cap.name("path").map(|x| x.as_str()).unwrap_or_default();
        // Skip domain-like patterns without path separators such as `example.com:8080`
        if !path.contains('/') && is_common_tld(path) {
            continue;
        }

        let (start_s, end_s) = if let Some(s) = cap.name("c_start") {
            (s.as_str(), cap.name("c_end").unwrap_or(s).as_str())
        } else if let Some(s) = cap.name("h_start") {
            (s.as_str(), cap.name("h_end").unwrap_or(s).as_str())
        } else {
            continue;
        };

        let (Ok(start_line), Ok(end_line)) = (start_s.parse::<i64>(), end_s.parse::<i64>()) else {
            continue;
        };

        out.push(PlainRef {
            source_path: path.to_string(),
            start_line,
            end_line,
            raw: m.as_str().to_string(),
        });
    }
}

fn has_url_scheme_before(prefix: &str) -> bool {
    let token_start = prefix
        .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '<' | '`' | '"' | '\''))
        .map_or(0, |idx| idx + 1);
    let token = &prefix[token_start..];
    token.contains("://")
}

fn is_common_tld(path: &str) -> bool {
    let Some(ext) = path.rsplit('.').next() else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "com" | "org" | "net" | "io" | "dev" | "ai" | "edu" | "gov" | "local"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_citations_including_escapes_and_multiple_per_line() {
        let md = r#"
Finding 1: [[crates/ratm-storage/src/fence.rs#L40-L52 | "UPDATE tasks SET status = ?1"]] and `[[README.md#L7 | "single-agent \"async\" [engine]] with | pipe"]]`.
Regex quote: [[app.py#L12 | "re.compile(r\"\d+\n\")"]]
Wiki link [[Overview]] and array [[1, 2]] should be ignored.
"#;
        let doc = parse_markdown(md);
        assert!(doc.malformed.is_empty(), "{:?}", doc.malformed);
        assert_eq!(doc.citations.len(), 3);
        assert_eq!(
            doc.citations[0].source_path,
            "crates/ratm-storage/src/fence.rs"
        );
        assert_eq!(doc.citations[0].start_line, 40);
        assert_eq!(doc.citations[0].end_line, 52);
        assert_eq!(
            doc.citations[0].quote_excerpt,
            "UPDATE tasks SET status = ?1"
        );

        assert_eq!(doc.citations[1].source_path, "README.md");
        assert_eq!(doc.citations[1].start_line, 7);
        assert_eq!(doc.citations[1].end_line, 7);
        assert_eq!(
            doc.citations[1].quote_excerpt,
            "single-agent \"async\" [engine]] with | pipe"
        );

        assert_eq!(doc.citations[2].quote_excerpt, r#"re.compile(r"\d+\n")"#);
        assert!(doc.plain_refs.is_empty());
    }

    #[test]
    fn skips_fenced_code_blocks_and_captures_malformed_citations() {
        let md = r#"
```markdown
[[fake/example.rs#L1 | "example inside fenced block ignored"]]
also fake.rs:999 inside code block
```
Bad range: [[src/a.rs#L20-L10 | "reversed line numbers here"]]
Missing quotes: [[src/a.rs#L10-L12 | unquoted text here]]
Missing L: [[src/a.rs#10 | "missing L prefix in anchor"]]
Plain refs: see `src/a.rs:42` and src/b.py:10-20 and docs/spec.md#L5-L8 and https://example.com/a.rs:42 and api.example.com:8080.
"#;
        let doc = parse_markdown(md);
        assert!(doc.citations.is_empty());
        assert_eq!(doc.malformed.len(), 3, "{:?}", doc.malformed);
        assert_eq!(doc.plain_refs.len(), 3, "{:?}", doc.plain_refs);
        assert_eq!(doc.plain_refs[0].source_path, "src/a.rs");
        assert_eq!(doc.plain_refs[0].start_line, 42);
        assert_eq!(doc.plain_refs[1].source_path, "src/b.py");
        assert_eq!(doc.plain_refs[1].end_line, 20);
        assert_eq!(doc.plain_refs[2].source_path, "docs/spec.md");
        assert_eq!(doc.plain_refs[2].start_line, 5);
        assert_eq!(doc.plain_refs[2].end_line, 8);
    }

    #[test]
    fn captures_empty_path_zero_line_tilde_fences_and_unclosed_citations() {
        let md = r#"
~~~rust
[[ignored/in_tilde.rs#L1 | "fenced with tildes should be skipped"]]
~~~
Empty path: [[#L1 | "quote with empty path before hash"]]
Zero line: [[src/a.rs#L0 | "zero indexed line is forbidden here"]]
Unclosed: [[src/a.rs#L5 | "unclosed bracket on this line
"#;
        let doc = parse_markdown(md);
        assert!(doc.citations.is_empty());
        assert_eq!(doc.malformed.len(), 3, "{:?}", doc.malformed);
    }

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn parse_markdown_never_panics_and_emits_valid_spans(input in ".*") {
                let doc = parse_markdown(&input);
                for c in &doc.citations {
                    prop_assert!(!c.source_path.trim().is_empty());
                    prop_assert!(c.start_line >= 1);
                    prop_assert!(c.end_line >= c.start_line);
                    prop_assert!(!c.quote_excerpt.trim().is_empty());
                }
            }
        }
    }
}
