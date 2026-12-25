//! Three-Layer Citation Integrity Verifier.
//!
//! Guarantees Citation Integrity (Schema + Read-Interval Inclusion + SHA-256 & Verbatim Match).
//! Does NOT claim semantic entailment between quote and claim.

use std::collections::{BTreeMap, HashMap, HashSet};

use ratm_domain::models::{
    EvidenceMeta, ResearchReport, ValidationVerdict, ValidationViolationCode, ViolationCode,
    ViolationLayer,
};
use ratm_tools::corpus_tools::split_text_lines;
use ratm_tools::pdf::extract_pdf_virtual_lines;
use ratm_tools::plan_tool::strip_json_fences;
use ratm_tools::sandbox::WorkspaceSandbox;
use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

pub type PdfSnapshotMap = HashMap<(String, String), BTreeMap<i64, Vec<String>>>;

const MIN_NORMALIZED_QUOTE_CHARS: usize = 15;

/// Canonicalize quote/source text for Layer-3 matching:
/// Unicode NFC -> smart-quote ASCII normalization -> whitespace collapse -> trim.
#[must_use]
pub fn normalize_quote(text: &str) -> String {
    let translated: String = text
        .nfc()
        .map(|ch| match ch {
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            other => other,
        })
        .collect();
    translated.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Merge overlapping or adjacent 1-based inclusive intervals (`[10,40] + [35,70] -> [10,70]`).
#[must_use]
pub fn coalesce_intervals(spans: &[(i64, i64)]) -> Vec<(i64, i64)> {
    if spans.is_empty() {
        return Vec::new();
    }
    let mut ordered = spans.to_vec();
    ordered.sort_unstable();
    let mut merged = vec![ordered[0]];
    for &(start, end) in &ordered[1..] {
        let last = merged.last_mut().expect("non-empty merged vec");
        if start <= last.1 + 1 {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Strip optional Markdown fences and unwrap `{"report": {...}}` tool call wrappers.
#[must_use]
pub fn unwrap_report_json(raw_report_json: &str) -> String {
    let cleaned = strip_json_fences(raw_report_json);
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&cleaned)
        && !obj.contains_key("findings")
        && let Some(inner @ Value::Object(_)) = obj.get("report")
        && let Ok(serialized) = serde_json::to_string(inner)
    {
        return serialized;
    }
    cleaned
}

/// Deterministic 3-layer verifier invoked on `submit_report` tool arguments.
#[derive(Debug, Default, Clone, Copy)]
pub struct CitationIntegrityVerifier;

impl CitationIntegrityVerifier {
    /// Run all 3 Citation Integrity layers and return `(verdict, Some(report) if passed)`.
    #[must_use]
    pub fn verify_and_parse(
        &self,
        raw_report_json: &str,
        read_evidence: &[EvidenceMeta],
        sandbox: &WorkspaceSandbox,
        pdf_snapshots: Option<&PdfSnapshotMap>,
    ) -> (ValidationVerdict, Option<ResearchReport>) {
        // Layer 1: Structural Schema validation
        let normalized_json = unwrap_report_json(raw_report_json);
        let report: ResearchReport = match serde_json::from_str::<ResearchReport>(&normalized_json)
        {
            Ok(parsed) => match parsed.validate() {
                Ok(()) => parsed,
                Err(msg) => {
                    return (
                        ValidationVerdict {
                            schema_passed: false,
                            provenance_passed: false,
                            anchor_passed: false,
                            violations: vec![ValidationViolationCode {
                                layer: ViolationLayer::Schema,
                                code: ViolationCode::SchemaInvalid,
                                finding_index: None,
                                citation_index: None,
                                message: format!(
                                    "ResearchReport JSON failed schema validation: {msg}"
                                ),
                            }],
                        },
                        None,
                    );
                }
            },
            Err(exc) => {
                return (
                    ValidationVerdict {
                        schema_passed: false,
                        provenance_passed: false,
                        anchor_passed: false,
                        violations: vec![ValidationViolationCode {
                            layer: ViolationLayer::Schema,
                            code: ViolationCode::SchemaInvalid,
                            finding_index: None,
                            citation_index: None,
                            message: format!("ResearchReport JSON failed schema validation: {exc}"),
                        }],
                    },
                    None,
                );
            }
        };

        // Precompute Layer-2 coalesced read intervals & recorded file hashes
        type SpanMap = HashMap<(String, Option<i64>), Vec<(i64, i64)>>;
        let mut raw_intervals: SpanMap = HashMap::new();
        let mut read_hashes_by_path: HashMap<String, HashSet<String>> = HashMap::new();
        for ev in read_evidence {
            raw_intervals
                .entry((ev.source_path.clone(), ev.page))
                .or_default()
                .push((ev.start_line, ev.end_line));
            read_hashes_by_path
                .entry(ev.source_path.clone())
                .or_default()
                .insert(ev.file_sha256.clone());
        }

        let coalesced_by_key: SpanMap = raw_intervals
            .into_iter()
            .map(|(k, v)| (k, coalesce_intervals(&v)))
            .collect();

        let mut violations = Vec::new();
        let mut provenance_ok = true;
        let mut anchor_ok = true;

        for (f_idx, finding) in report.findings.iter().enumerate() {
            for (c_idx, citation) in finding.citations.iter().enumerate() {
                let key = (citation.source_path.clone(), citation.page);
                let Some(intervals) = coalesced_by_key.get(&key) else {
                    provenance_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Provenance,
                        code: ViolationCode::UnreadFileOrPage,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "Cited '{}' (page={:?}) was never inspected via read_file_lines/read_pdf_pages in this task.",
                            citation.source_path, citation.page
                        ),
                    });
                    continue;
                };

                if !intervals
                    .iter()
                    .any(|&(s, e)| s <= citation.start_line && citation.end_line <= e)
                {
                    provenance_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Provenance,
                        code: ViolationCode::UnreadLineSpan,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "Cited span L{}-L{} of '{}' is outside read intervals {:?}.",
                            citation.start_line, citation.end_line, citation.source_path, intervals
                        ),
                    });
                }

                // Layer 3: Disk resolution, SHA-256 drift & normalized verbatim quote match
                let resolved = match sandbox.resolve_relative_path(&citation.source_path) {
                    Ok(path) => path,
                    Err(exc) => {
                        anchor_ok = false;
                        violations.push(ValidationViolationCode {
                            layer: ViolationLayer::Anchor,
                            code: ViolationCode::SourceFileMissing,
                            finding_index: Some(f_idx),
                            citation_index: Some(c_idx),
                            message: exc.to_string(),
                        });
                        continue;
                    }
                };

                if !resolved.is_file() {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::SourceFileMissing,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "Source file '{}' no longer exists.",
                            citation.source_path
                        ),
                    });
                    continue;
                }

                let Ok(raw_bytes) = std::fs::read(&resolved) else {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::SourceFileMissing,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!("Unable to read source file '{}'.", citation.source_path),
                    });
                    continue;
                };

                let current_sha = hex::encode(Sha256::digest(&raw_bytes));
                if let Some(recorded_shas) = read_hashes_by_path.get(&citation.source_path)
                    && !recorded_shas.is_empty()
                    && !recorded_shas.contains(&current_sha)
                {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::SourceFileMutatedSinceRead,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "File '{}' mutated on disk since read (SHA-256 mismatch); re-read the file to refresh line anchors.",
                            citation.source_path
                        ),
                    });
                    continue;
                }

                let lines: Vec<String> = if let Some(page_no) = citation.page {
                    let cached_opt = pdf_snapshots
                        .and_then(|map| {
                            map.get(&(citation.source_path.clone(), current_sha.clone()))
                        })
                        .cloned();
                    let pages = match cached_opt {
                        Some(p) => p,
                        None => match extract_pdf_virtual_lines(&resolved) {
                            Ok((_, extracted)) => extracted,
                            Err(msg) => {
                                anchor_ok = false;
                                violations.push(ValidationViolationCode {
                                    layer: ViolationLayer::Anchor,
                                    code: ViolationCode::LineRangeOutOfBounds,
                                    finding_index: Some(f_idx),
                                    citation_index: Some(c_idx),
                                    message: msg,
                                });
                                continue;
                            }
                        },
                    };
                    let Some(page_lines) = pages.get(&page_no) else {
                        anchor_ok = false;
                        violations.push(ValidationViolationCode {
                            layer: ViolationLayer::Anchor,
                            code: ViolationCode::LineRangeOutOfBounds,
                            finding_index: Some(f_idx),
                            citation_index: Some(c_idx),
                            message: format!(
                                "PDF page {page_no} out of bounds for '{}'.",
                                citation.source_path
                            ),
                        });
                        continue;
                    };
                    page_lines.clone()
                } else {
                    let decoded = String::from_utf8_lossy(&raw_bytes);
                    split_text_lines(&decoded)
                };

                if (citation.end_line as usize) > lines.len() {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::LineRangeOutOfBounds,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "Cited end_line={} exceeds total lines ({}) in '{}'.",
                            citation.end_line,
                            lines.len(),
                            citation.source_path
                        ),
                    });
                    continue;
                }

                let start_idx = (citation.start_line - 1) as usize;
                let end_idx = citation.end_line as usize;
                let span_text = lines[start_idx..end_idx].join("\n");
                let norm_span = normalize_quote(&span_text);
                let norm_quote = normalize_quote(&citation.quote_excerpt);

                if norm_quote.chars().count() < MIN_NORMALIZED_QUOTE_CHARS {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::QuoteTooShort,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "Normalized quote_excerpt length ({}) must be >= {MIN_NORMALIZED_QUOTE_CHARS} characters.",
                            norm_quote.chars().count()
                        ),
                    });
                    continue;
                }

                if (norm_quote.contains("...") && !norm_span.contains("..."))
                    || (norm_quote.contains('\u{2026}') && !norm_span.contains('\u{2026}'))
                {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::EllipsisStitchingForbidden,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: "Non-contiguous ellipsis ('...' or '…') stitching is forbidden; split non-adjacent excerpts into separate CitationAnchors.".to_string(),
                    });
                    continue;
                }

                if !norm_span.contains(&norm_quote) {
                    anchor_ok = false;
                    violations.push(ValidationViolationCode {
                        layer: ViolationLayer::Anchor,
                        code: ViolationCode::QuoteNotFoundInSpan,
                        finding_index: Some(f_idx),
                        citation_index: Some(c_idx),
                        message: format!(
                            "quote_excerpt does not match verbatim text in '{}' L{}-L{}.",
                            citation.source_path, citation.start_line, citation.end_line
                        ),
                    });
                }
            }
        }

        let verdict = ValidationVerdict {
            schema_passed: true,
            provenance_passed: provenance_ok,
            anchor_passed: anchor_ok,
            violations,
        };
        let accepted = if verdict.passed() { Some(report) } else { None };
        (verdict, accepted)
    }

    /// Convenience wrapper returning the `ValidationVerdict` directly.
    #[must_use]
    pub fn verify(
        &self,
        raw_report_json: &str,
        read_evidence: &[EvidenceMeta],
        sandbox: &WorkspaceSandbox,
        pdf_snapshots: Option<&PdfSnapshotMap>,
    ) -> ValidationVerdict {
        self.verify_and_parse(raw_report_json, read_evidence, sandbox, pdf_snapshots)
            .0
    }

    /// Format structured violations into an actionable tool-error prompt for self-correction.
    #[must_use]
    pub fn format_repair_feedback(verdict: &ValidationVerdict) -> String {
        let mut lines = vec![
            "submit_report REJECTED by 3-layer Citation Integrity Verifier.".to_string(),
            "Fix every violation below (use read_file_lines / read_pdf_pages if needed) and invoke submit_report again:".to_string(),
        ];
        for (idx, item) in verdict.violations.iter().enumerate() {
            let loc = match (item.finding_index, item.citation_index) {
                (Some(f), Some(c)) => format!("finding[{f}].citation[{c}]"),
                (Some(f), None) => format!("finding[{f}]"),
                _ => "report".to_string(),
            };
            lines.push(format!(
                "{}. [{}::{}] ({loc}) {}",
                idx + 1,
                item.layer.as_upper(),
                item.code.as_str(),
                item.message
            ));
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratm_domain::config::Settings;
    use ratm_domain::models::{CitationAnchor, ExtractorVersion, FindingItem, FindingSeverity};

    #[test]
    fn coalesces_overlapping_and_adjacent_intervals() {
        assert_eq!(coalesce_intervals(&[(10, 40), (35, 70)]), vec![(10, 70)]);
        assert_eq!(
            coalesce_intervals(&[(1, 5), (6, 10), (15, 20)]),
            vec![(1, 10), (15, 20)]
        );
    }

    #[test]
    fn rejects_mutation_ellipsis_and_short_quotes() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("app.py");
        let content = "line_one = 'alpha value here'\nline_two = 'beta value here'\n";
        std::fs::write(&file, content).unwrap();
        let sha = hex::encode(Sha256::digest(content.as_bytes()));
        let settings = Settings {
            allowed_workspace_roots: vec![tmp.path().to_path_buf()],
            ..Settings::default()
        };
        let sandbox = WorkspaceSandbox::new(tmp.path(), &settings, true).unwrap();
        let evidence = vec![EvidenceMeta {
            source_path: "app.py".to_string(),
            page: None,
            start_line: 1,
            end_line: 2,
            file_sha256: sha,
            extractor_version: ExtractorVersion::TextV1,
        }];

        // Ellipsis stitching rejected
        let stitched = ResearchReport {
            summary: "Report testing ellipsis rejection on valid read span.".to_string(),
            detailed_analysis: String::new(),
            findings: vec![FindingItem {
                title: "Stitched quote".to_string(),
                claim: "This quote stitches two lines with ellipsis.".to_string(),
                severity: FindingSeverity::High,
                citations: vec![CitationAnchor {
                    source_path: "app.py".to_string(),
                    page: None,
                    start_line: 1,
                    end_line: 2,
                    quote_excerpt: "line_one = 'alpha ... beta value here'".to_string(),
                }],
            }],
            limitations: vec![],
        };
        let v = CitationIntegrityVerifier.verify(
            &serde_json::to_string(&stitched).unwrap(),
            &evidence,
            &sandbox,
            None,
        );
        assert!(!v.passed());
        assert_eq!(
            v.violations[0].code,
            ViolationCode::EllipsisStitchingForbidden
        );

        // Mutated disk file rejected
        std::fs::write(
            &file,
            "line_one = 'MUTATED'\nline_two = 'beta value here'\n",
        )
        .unwrap();
        let valid_before = ResearchReport {
            summary: "Report testing SHA-256 drift detection after disk edit.".to_string(),
            detailed_analysis: String::new(),
            findings: vec![FindingItem {
                title: "Mutated file".to_string(),
                claim: "The file changed after it was read.".to_string(),
                severity: FindingSeverity::High,
                citations: vec![CitationAnchor {
                    source_path: "app.py".to_string(),
                    page: None,
                    start_line: 1,
                    end_line: 2,
                    quote_excerpt: "line_two = 'beta value here'".to_string(),
                }],
            }],
            limitations: vec![],
        };
        let v2 = CitationIntegrityVerifier.verify(
            &serde_json::to_string(&valid_before).unwrap(),
            &evidence,
            &sandbox,
            None,
        );
        assert!(!v2.passed());
        assert_eq!(
            v2.violations[0].code,
            ViolationCode::SourceFileMutatedSinceRead
        );
    }
}
