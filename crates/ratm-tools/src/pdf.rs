//! Pure-Rust PDF virtual-line extractor (`pypdf-v1` compatible) and deterministic PDF 1.4 writer.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use lopdf::content::Content;
use lopdf::{Document, Object};
use lru::LruCache;
use sha2::{Digest, Sha256};

type PdfCacheKey = (String, u128, u64);
type PdfCacheValue = (String, BTreeMap<i64, Vec<String>>);

static PDF_CACHE: LazyLock<Mutex<LruCache<PdfCacheKey, PdfCacheValue>>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(32).expect("non-zero LRU capacity"),
    ))
});

fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 2 {
        let utf16: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_be_bytes(chunk))
            .collect();
        return String::from_utf16_lossy(&utf16);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

fn extract_page_lines_from_content(
    doc: &Document,
    page_id: lopdf::ObjectId,
) -> Option<Vec<String>> {
    let content_bytes = doc.get_page_content(page_id).ok()?;
    let content = Content::decode(&content_bytes).ok()?;

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_text_ops = false;

    for op in &content.operations {
        match op.operator.as_str() {
            "T*" => {
                if !current.is_empty() || !lines.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
            }
            "Td" | "TD" => {
                let ty = op
                    .operands
                    .get(1)
                    .and_then(|o| match o {
                        Object::Integer(v) => Some(*v as f64),
                        Object::Real(v) => Some(f64::from(*v)),
                        _ => None,
                    })
                    .unwrap_or(0.0);
                if ty.abs() > f64::EPSILON && !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
            }
            "Tj" => {
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    has_text_ops = true;
                    current.push_str(&decode_pdf_string_bytes(bytes));
                }
            }
            "'" => {
                if !current.is_empty() || !lines.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    has_text_ops = true;
                    current.push_str(&decode_pdf_string_bytes(bytes));
                }
            }
            "\"" => {
                if !current.is_empty() || !lines.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
                if let Some(Object::String(bytes, _)) = op.operands.get(2) {
                    has_text_ops = true;
                    current.push_str(&decode_pdf_string_bytes(bytes));
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    has_text_ops = true;
                    for item in items {
                        match item {
                            Object::String(bytes, _) => {
                                current.push_str(&decode_pdf_string_bytes(bytes));
                            }
                            Object::Integer(n) if *n < -120 => {
                                current.push(' ');
                            }
                            Object::Real(n) if *n < -120.0 => {
                                current.push(' ');
                            }
                            _ => {}
                        }
                    }
                }
            }
            "ET" if !current.is_empty() => {
                lines.push(std::mem::take(&mut current));
            }
            _ => {}
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }

    if has_text_ops && !lines.is_empty() {
        Some(lines)
    } else {
        None
    }
}

/// Extract canonical 1-based page-segmented virtual lines using `pypdf-v1` semantics.
///
/// Uses an in-process 32-entry LRU cache keyed by `(canonical_path, mtime_ns, size_bytes)`.
pub fn extract_pdf_virtual_lines(
    pdf_path: &Path,
) -> Result<(String, BTreeMap<i64, Vec<String>>), String> {
    let resolved = pdf_path
        .canonicalize()
        .map_err(|e| format!("Failed to resolve PDF '{}': {e}", pdf_path.display()))?;
    let meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("Failed to stat PDF '{}': {e}", resolved.display()))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let size_bytes = meta.len();
    let cache_key = (
        resolved.to_string_lossy().into_owned(),
        mtime_ns,
        size_bytes,
    );

    {
        let mut cache = PDF_CACHE.lock().expect("PDF cache mutex poisoned");
        if let Some(hit) = cache.get(&cache_key) {
            return Ok(hit.clone());
        }
    }

    let raw_bytes = std::fs::read(&resolved)
        .map_err(|e| format!("Failed to read PDF '{}': {e}", resolved.display()))?;
    let file_sha = hex::encode(Sha256::digest(&raw_bytes));

    let doc = Document::load_mem(&raw_bytes)
        .map_err(|e| format!("Failed to parse PDF '{}': {e}", resolved.display()))?;

    let mut pages_map: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for (page_num, page_id) in doc.get_pages() {
        let lines = if let Some(stream_lines) = extract_page_lines_from_content(&doc, page_id)
            && stream_lines.iter().all(|l| !l.contains('\u{FFFD}'))
        {
            stream_lines
        } else if let Ok(extracted) = doc.extract_text(&[page_num]) {
            let trimmed_lines: Vec<String> = extracted
                .split('\n')
                .map(|line| line.trim_end_matches('\r').to_string())
                .collect();
            strip_trailing_empty(trimmed_lines)
        } else {
            vec![String::new()]
        };

        pages_map.insert(
            i64::from(page_num),
            if lines.is_empty() {
                vec![String::new()]
            } else {
                lines
            },
        );
    }

    let result = (file_sha, pages_map);
    {
        let mut cache = PDF_CACHE.lock().expect("PDF cache mutex poisoned");
        cache.put(cache_key, result.clone());
    }
    Ok(result)
}

fn strip_trailing_empty(mut lines: Vec<String>) -> Vec<String> {
    while lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

fn escape_pdf_literal(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

/// Build deterministic multi-page PDF 1.4 bytes whose lines extract cleanly via `pypdf-v1` & `lopdf`.
pub fn build_deterministic_pdf_bytes(pages: &[&[&str]]) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("PDF must contain at least one page".to_string());
    }

    let font_obj_id = 3usize;
    let mut page_obj_ids: Vec<usize> = Vec::new();
    let mut objects: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut next_id = 4usize;

    for page_lines in pages {
        let page_id = next_id;
        let content_id = next_id + 1;
        next_id += 2;
        page_obj_ids.push(page_id);

        let mut stream_cmds = vec![
            "BT".to_string(),
            "/F1 11 Tf".to_string(),
            "48 750 Td".to_string(),
            "16 TL".to_string(),
        ];
        for (idx, raw_line) in page_lines.iter().enumerate() {
            let escaped = escape_pdf_literal(raw_line);
            if idx == 0 {
                stream_cmds.push(format!("({escaped}) Tj"));
            } else {
                stream_cmds.push(format!("T* ({escaped}) Tj"));
            }
        }
        stream_cmds.push("ET".to_string());
        let stream_str = format!("{}\n", stream_cmds.join("\n"));
        let stream_bytes: Vec<u8> = stream_str
            .chars()
            .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
            .collect();

        let mut content_obj =
            format!("<< /Length {} >>\nstream\n", stream_bytes.len()).into_bytes();
        content_obj.extend_from_slice(&stream_bytes);
        content_obj.extend_from_slice(b"endstream");
        objects.insert(content_id, content_obj);

        objects.insert(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_obj_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
    }

    let kids_refs = page_obj_ids
        .iter()
        .map(|pid| format!("{pid} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(
        2,
        format!(
            "<< /Type /Pages /Kids [{kids_refs}] /Count {} >>",
            page_obj_ids.len()
        )
        .into_bytes(),
    );
    objects.insert(
        font_obj_id,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    );

    let total_objs = next_id - 1;
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: BTreeMap<usize, usize> = BTreeMap::new();

    for obj_id in 1..=total_objs {
        offsets.insert(obj_id, out.len());
        out.extend_from_slice(format!("{obj_id} 0 obj\n").as_bytes());
        out.extend_from_slice(&objects[&obj_id]);
        out.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", total_objs + 1).as_bytes());
    for obj_id in 1..=total_objs {
        out.extend_from_slice(format!("{:010} 00000 n \n", offsets[&obj_id]).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            total_objs + 1
        )
        .as_bytes(),
    );
    Ok(out)
}

/// Write deterministic PDF bytes to `target_path`, creating parent directories as needed.
pub fn write_deterministic_pdf(target_path: &Path, pages: &[&[&str]]) -> Result<(), String> {
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir '{}': {e}", parent.display()))?;
    }
    let bytes = build_deterministic_pdf_bytes(pages)?;
    std::fs::write(target_path, bytes)
        .map_err(|e| format!("Failed to write PDF '{}': {e}", target_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_security_gateway_pdf_matches_pypdf_v1_lines_and_sha() {
        let pdf_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../evals/corpora/corpus_02_mixed_docs_pdf/SECURITY_GATEWAY_SPEC.pdf");
        let (sha, pages) = extract_pdf_virtual_lines(&pdf_path).expect("extract golden PDF");
        assert_eq!(
            sha,
            "a577288fc7dea7e3f6b91c08e16ded175208c7ff1ed51a6534afebadc32d7505"
        );
        assert_eq!(
            pages[&1],
            vec![
                "SECURITY GATEWAY SPECIFICATION v2.4 (Page 1 of 2)",
                "Section 1: Service-to-Service Authentication",
                "1.1 Every inbound internal request MUST validate X-Internal-HMAC-SHA256.",
                "1.2 Runtime config MUST enforce VERIFY_INTERNAL_HMAC = True in all builds.",
                "1.3 Static debug bypass headers such as X-Debug-Skip-Auth are strictly forbidden.",
            ]
        );
        assert_eq!(
            pages[&2],
            vec![
                "SECURITY GATEWAY SPECIFICATION v2.4 (Page 2 of 2)",
                "Section 2: Latency Budgets & Circuit Breaking",
                "2.1 To bound tail-latency cascading stalls, UPSTREAM_TIMEOUT_MS MUST equal 1500.",
                "2.2 Any timeout value exceeding 5000 ms violates the tier-0 gateway SLA.",
                "2.3 Combine 1500 ms timeouts with ADR-004 bounded retry limits (max 3 attempts).",
            ]
        );
    }

    #[test]
    fn deterministic_pdf_writer_matches_golden_sha_byte_for_byte() {
        let bytes = build_deterministic_pdf_bytes(&[
            &[
                "SECURITY GATEWAY SPECIFICATION v2.4 (Page 1 of 2)",
                "Section 1: Service-to-Service Authentication",
                "1.1 Every inbound internal request MUST validate X-Internal-HMAC-SHA256.",
                "1.2 Runtime config MUST enforce VERIFY_INTERNAL_HMAC = True in all builds.",
                "1.3 Static debug bypass headers such as X-Debug-Skip-Auth are strictly forbidden.",
            ],
            &[
                "SECURITY GATEWAY SPECIFICATION v2.4 (Page 2 of 2)",
                "Section 2: Latency Budgets & Circuit Breaking",
                "2.1 To bound tail-latency cascading stalls, UPSTREAM_TIMEOUT_MS MUST equal 1500.",
                "2.2 Any timeout value exceeding 5000 ms violates the tier-0 gateway SLA.",
                "2.3 Combine 1500 ms timeouts with ADR-004 bounded retry limits (max 3 attempts).",
            ],
        ])
        .expect("build pdf");
        let sha = hex::encode(Sha256::digest(&bytes));
        assert_eq!(
            sha,
            "a577288fc7dea7e3f6b91c08e16ded175208c7ff1ed51a6534afebadc32d7505"
        );
    }
}
