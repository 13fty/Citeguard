//! Deterministic 3-Layer Citation Integrity Verifier.
//!
//! Guarantees Citation Integrity:
//! - Layer 1 (Syntax): valid `[[path#Lstart(-Lend)? | "quote"]]` format & minimum quote length.
//! - Layer 2 (Provenance): cited span falls inside coalesced read intervals from session evidence
//!   (warning-only in Phase 1 or when session evidence is absent).
//! - Layer 3 (Anchor): sandboxed disk resolution, SHA-256 drift detection, line-range bounds,
//!   ellipsis-stitching rejection, and Unicode NFC normalized verbatim substring matching.
//!
//! Does NOT invoke any LLM and does NOT claim semantic entailment between quote and claim.

use std::collections::{HashMap, HashSet};
use std::fs;

use crate::evidence::coalesce_intervals;
use crate::model::{
    EvidenceKind, EvidenceRecord, ParsedDocument, ValidationVerdict, ValidationViolation,
    VerifyPolicy, ViolationCode, ViolationLayer, ViolationSeverity,
};
use crate::parse::parse_markdown;
use crate::sandbox::WorkspaceSandbox;
use crate::text::{normalize_quote, sha256_hex, split_lines};

/// Deterministic 3-layer verifier shared by CLI, hooks, and MCP.
#[derive(Debug, Default, Clone, Copy)]
pub struct CitationVerifier;

impl CitationVerifier {
    /// Parse and verify all citations and plain references inside `markdown`.
    #[must_use]
    pub fn verify_markdown(
        &self,
        markdown: &str,
        evidence: &[EvidenceRecord],
        sandbox: &WorkspaceSandbox,
        policy: VerifyPolicy,
    ) -> ValidationVerdict {
        let parsed = parse_markdown(markdown);
        self.verify_parsed(&parsed, evidence, sandbox, policy)
    }

    /// Run all 3 verification layers over an already-parsed Markdown document.
    #[must_use]
    pub fn verify_parsed(
        &self,
        parsed: &ParsedDocument,
        evidence: &[EvidenceRecord],
        sandbox: &WorkspaceSandbox,
        policy: VerifyPolicy,
    ) -> ValidationVerdict {
        let mut violations = Vec::new();
        let mut syntax_ok = parsed.malformed.is_empty();
        let mut provenance_ok = true;
        let mut anchor_ok = true;

        // Layer 1: Malformed `[[...]]` candidates caught during parsing
        for bad in &parsed.malformed {
            violations.push(ValidationViolation {
                layer: ViolationLayer::Syntax,
                severity: ViolationSeverity::Error,
                code: ViolationCode::SyntaxInvalid,
                citation_index: None,
                source_path: None,
                message: format!("Malformed citation `{}`: {}", bad.raw, bad.reason),
            });
        }

        // Precompute Layer-2 read records, recorded file hashes, and session mutations
        let mut raw_reads_by_path: HashMap<String, Vec<(String, i64, i64)>> = HashMap::new();
        let mut read_hashes_by_path: HashMap<String, HashSet<String>> = HashMap::new();
        let mut mutated_paths: HashSet<String> = HashSet::new();

        for ev in evidence {
            match ev.kind {
                EvidenceKind::Read => {
                    raw_reads_by_path
                        .entry(ev.source_path.clone())
                        .or_default()
                        .push((ev.file_sha256.clone(), ev.start_line, ev.end_line));
                    if !ev.file_sha256.is_empty() {
                        read_hashes_by_path
                            .entry(ev.source_path.clone())
                            .or_default()
                            .insert(ev.file_sha256.clone());
                    }
                }
                EvidenceKind::Mutate => {
                    mutated_paths.insert(ev.source_path.clone());
                }
            }
        }

        let has_evidence = !raw_reads_by_path.is_empty();

        if !has_evidence && !parsed.citations.is_empty() {
            violations.push(ValidationViolation {
                layer: ViolationLayer::Provenance,
                severity: ViolationSeverity::Warning,
                code: ViolationCode::NoEvidenceSession,
                citation_index: None,
                source_path: None,
                message:
                    "No session read evidence found; Layer-2 provenance checks degraded to warning."
                        .to_string(),
            });
        }

        let provenance_severity = if policy.enforce_provenance && has_evidence {
            ViolationSeverity::Error
        } else {
            ViolationSeverity::Warning
        };

        let mut passed_citations = 0usize;

        // Cache disk reads per canonical relative path during this verification pass
        let mut disk_cache: HashMap<String, (String, Vec<String>)> = HashMap::new();

        for (c_idx, citation) in parsed.citations.iter().enumerate() {
            let mut citation_has_error = false;

            // Layer 1: Structural & minimum quote length checks
            if citation.source_path.trim().is_empty()
                || citation.start_line < 1
                || citation.end_line < citation.start_line
            {
                syntax_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Syntax,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::SyntaxInvalid,
                    citation_index: Some(c_idx),
                    source_path: Some(citation.source_path.clone()),
                    message: format!(
                        "Invalid citation line span L{}-L{} for '{}'.",
                        citation.start_line, citation.end_line, citation.source_path
                    ),
                });
                continue;
            }

            let norm_quote = normalize_quote(&citation.quote_excerpt);
            let quote_chars = norm_quote.chars().count();
            if quote_chars < policy.min_quote_chars {
                syntax_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Syntax,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::QuoteTooShort,
                    citation_index: Some(c_idx),
                    source_path: Some(citation.source_path.clone()),
                    message: format!(
                        "Normalized quote_excerpt length ({quote_chars}) must be >= {} characters.",
                        policy.min_quote_chars
                    ),
                });
                continue;
            }

            // Layer 3a: Sandboxed disk path resolution
            let resolved = match sandbox.resolve_relative_path(&citation.source_path) {
                Ok(path) => path,
                Err(exc) => {
                    anchor_ok = false;
                    violations.push(ValidationViolation {
                        layer: ViolationLayer::Anchor,
                        severity: ViolationSeverity::Error,
                        code: ViolationCode::SourceFileMissing,
                        citation_index: Some(c_idx),
                        source_path: Some(citation.source_path.clone()),
                        message: exc.to_string(),
                    });
                    continue;
                }
            };

            if !resolved.is_file() {
                anchor_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Anchor,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::SourceFileMissing,
                    citation_index: Some(c_idx),
                    source_path: Some(citation.source_path.clone()),
                    message: format!("Source file '{}' does not exist.", citation.source_path),
                });
                continue;
            }

            let canon_rel = sandbox
                .to_relative_posix(&resolved)
                .unwrap_or_else(|_| citation.source_path.clone());

            // Layer 3b: Disk read & SHA-256 calculation (cached per canonical path)
            let (current_sha, lines) = if let Some(cached) = disk_cache.get(&canon_rel) {
                cached
            } else {
                let Ok(raw_bytes) = fs::read(&resolved) else {
                    anchor_ok = false;
                    violations.push(ValidationViolation {
                        layer: ViolationLayer::Anchor,
                        severity: ViolationSeverity::Error,
                        code: ViolationCode::SourceFileMissing,
                        citation_index: Some(c_idx),
                        source_path: Some(canon_rel.clone()),
                        message: format!("Unable to read source file '{canon_rel}'."),
                    });
                    continue;
                };
                let sha = sha256_hex(&raw_bytes);
                let decoded = String::from_utf8_lossy(&raw_bytes);
                let split = split_lines(&decoded);
                disk_cache.entry(canon_rel.clone()).or_insert((sha, split))
            };

            let file_mutated_since_read = read_hashes_by_path
                .get(&canon_rel)
                .is_some_and(|shas| !shas.is_empty() && !shas.contains(current_sha));

            // Layer 2: Coalesced read-interval inclusion (when current SHA is present, only
            // intervals observed at the current SHA count so pre-edit spans cannot masquerade as fresh)
            if has_evidence {
                match raw_reads_by_path.get(&canon_rel) {
                    None => {
                        if provenance_severity == ViolationSeverity::Error {
                            provenance_ok = false;
                            citation_has_error = true;
                        }
                        violations.push(ValidationViolation {
                            layer: ViolationLayer::Provenance,
                            severity: provenance_severity,
                            code: ViolationCode::UnreadFile,
                            citation_index: Some(c_idx),
                            source_path: Some(canon_rel.clone()),
                            message: format!(
                                "Cited '{canon_rel}' was never observed via Read/Grep in this session."
                            ),
                        });
                    }
                    Some(records) => {
                        let matching_spans: Vec<(i64, i64)> = if file_mutated_since_read {
                            records.iter().map(|&(_, s, e)| (s, e)).collect()
                        } else {
                            records
                                .iter()
                                .filter(|(sha, _, _)| sha.is_empty() || sha == current_sha)
                                .map(|&(_, s, e)| (s, e))
                                .collect()
                        };
                        let intervals = coalesce_intervals(&matching_spans);
                        if !intervals
                            .iter()
                            .any(|&(s, e)| s <= citation.start_line && citation.end_line <= e)
                        {
                            if provenance_severity == ViolationSeverity::Error {
                                provenance_ok = false;
                                citation_has_error = true;
                            }
                            violations.push(ValidationViolation {
                                layer: ViolationLayer::Provenance,
                                severity: provenance_severity,
                                code: ViolationCode::UnreadLineSpan,
                                citation_index: Some(c_idx),
                                source_path: Some(canon_rel.clone()),
                                message: format!(
                                    "Cited span L{}-L{} of '{canon_rel}' is outside observed read intervals {:?}.",
                                    citation.start_line, citation.end_line, intervals
                                ),
                            });
                        }
                    }
                }
            }

            if file_mutated_since_read {
                anchor_ok = false;
                let self_edit_note = if mutated_paths.contains(&canon_rel) {
                    " (edited in this session after read)"
                } else {
                    ""
                };
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Anchor,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::SourceFileMutatedSinceRead,
                    citation_index: Some(c_idx),
                    source_path: Some(canon_rel.clone()),
                    message: format!(
                        "File '{canon_rel}' mutated on disk since read{self_edit_note} (SHA-256 mismatch); re-read the file to refresh line anchors."
                    ),
                });
                continue;
            }

            if (citation.end_line as usize) > lines.len() {
                anchor_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Anchor,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::LineRangeOutOfBounds,
                    citation_index: Some(c_idx),
                    source_path: Some(canon_rel.clone()),
                    message: format!(
                        "Cited end_line={} exceeds total lines ({}) in '{canon_rel}'.",
                        citation.end_line,
                        lines.len()
                    ),
                });
                continue;
            }

            let start_idx = (citation.start_line - 1) as usize;
            let end_idx = citation.end_line as usize;
            let span_text = lines[start_idx..end_idx].join("\n");
            let norm_span = normalize_quote(&span_text);

            if (norm_quote.contains("...") && !norm_span.contains("..."))
                || (norm_quote.contains('\u{2026}') && !norm_span.contains('\u{2026}'))
            {
                anchor_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Anchor,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::EllipsisStitchingForbidden,
                    citation_index: Some(c_idx),
                    source_path: Some(canon_rel.clone()),
                    message: "Non-contiguous ellipsis ('...' or '…') stitching is forbidden; split non-adjacent excerpts into separate citations.".to_string(),
                });
                continue;
            }

            if !norm_span.contains(&norm_quote) {
                anchor_ok = false;
                violations.push(ValidationViolation {
                    layer: ViolationLayer::Anchor,
                    severity: ViolationSeverity::Error,
                    code: ViolationCode::QuoteNotFoundInSpan,
                    citation_index: Some(c_idx),
                    source_path: Some(canon_rel.clone()),
                    message: format!(
                        "quote_excerpt does not match verbatim text in '{canon_rel}' L{}-L{}.",
                        citation.start_line, citation.end_line
                    ),
                });
                continue;
            }

            if !citation_has_error {
                passed_citations += 1;
            }
        }

        // Plain references (`path:42`, `path#L42-L50`): existence & line bounds check (Warning only)
        let mut plain_refs_checked = 0usize;
        if policy.check_plain_refs {
            for pref in &parsed.plain_refs {
                plain_refs_checked += 1;
                let resolved = match sandbox.resolve_relative_path(&pref.source_path) {
                    Ok(p) if p.is_file() => p,
                    _ => {
                        violations.push(ValidationViolation {
                            layer: ViolationLayer::Anchor,
                            severity: ViolationSeverity::Warning,
                            code: ViolationCode::PlainRefFileMissing,
                            citation_index: None,
                            source_path: Some(pref.source_path.clone()),
                            message: format!(
                                "Plain reference '{}' points to a missing or out-of-workspace file.",
                                pref.raw
                            ),
                        });
                        continue;
                    }
                };
                let canon_rel = sandbox
                    .to_relative_posix(&resolved)
                    .unwrap_or_else(|_| pref.source_path.clone());
                let line_count = if let Some((_, cached_lines)) = disk_cache.get(&canon_rel) {
                    cached_lines.len()
                } else if let Ok(raw_bytes) = fs::read(&resolved) {
                    let sha = sha256_hex(&raw_bytes);
                    let split = split_lines(&String::from_utf8_lossy(&raw_bytes));
                    let len = split.len();
                    disk_cache.insert(canon_rel.clone(), (sha, split));
                    len
                } else {
                    continue;
                };

                if pref.start_line < 1
                    || pref.end_line < pref.start_line
                    || (pref.end_line as usize) > line_count
                {
                    violations.push(ValidationViolation {
                        layer: ViolationLayer::Anchor,
                        severity: ViolationSeverity::Warning,
                        code: ViolationCode::PlainRefOutOfBounds,
                        citation_index: None,
                        source_path: Some(canon_rel),
                        message: format!(
                            "Plain reference '{}' line range L{}-L{} is out of bounds (file has {line_count} lines).",
                            pref.raw, pref.start_line, pref.end_line
                        ),
                    });
                }
            }
        }

        ValidationVerdict {
            total_citations: parsed.citations.len(),
            passed_citations,
            malformed_citations: parsed.malformed.len(),
            plain_refs_checked,
            syntax_passed: syntax_ok,
            provenance_passed: provenance_ok,
            anchor_passed: anchor_ok,
            has_evidence,
            violations,
        }
    }

    /// Format blocking errors (and notable warnings) into actionable feedback for an agent.
    #[must_use]
    pub fn format_repair_feedback(verdict: &ValidationVerdict) -> String {
        let mut lines = vec![
            "Citation verification FAILED (citeguard 3-layer deterministic verifier).".to_string(),
            "Re-read the referenced files and fix every ERROR below before responding again:"
                .to_string(),
        ];
        let mut n = 0usize;
        for item in verdict
            .violations
            .iter()
            .filter(|v| v.severity == ViolationSeverity::Error)
        {
            n += 1;
            let loc = match item.citation_index {
                Some(idx) => format!("citation[{idx}]"),
                None => "document".to_string(),
            };
            lines.push(format!(
                "{n}. [{}::{}] ({loc}) {}",
                item.layer.as_upper(),
                item.code.as_str(),
                item.message
            ));
        }
        let warn_count = verdict.warning_count();
        if warn_count > 0 {
            lines.push(format!(
                "Note: {warn_count} non-blocking warning(s) also detected."
            ));
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_evidence(path: &str, start: i64, end: i64, sha: &str) -> EvidenceRecord {
        EvidenceRecord {
            ts: "2026-12-25T00:00:00Z".to_string(),
            tool: "Read".to_string(),
            kind: EvidenceKind::Read,
            source_path: path.to_string(),
            start_line: start,
            end_line: end,
            file_sha256: sha.to_string(),
        }
    }

    #[test]
    fn passes_valid_markdown_citation_with_crlf_and_bom() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("app.py");
        let content = "\u{feff}line_one = \"alpha value here\"\r\nline_two = 'beta value here'\r\n";
        fs::write(&file, content).unwrap();
        let sha = sha256_hex(content.as_bytes());
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();
        let evidence = vec![mk_evidence("app.py", 1, 2, &sha)];

        let md = r#"Found config at [[./app.py#L1-L2 | "line_one = \"alpha value here\" line_two = 'beta value here'"]]."#;
        let verdict =
            CitationVerifier.verify_markdown(md, &evidence, &sandbox, VerifyPolicy::default());
        assert!(verdict.passed(), "{:?}", verdict.violations);
        assert!(verdict.all_clean(), "{:?}", verdict.violations);
        assert_eq!(verdict.total_citations, 1);
        assert_eq!(verdict.passed_citations, 1);
    }

    #[test]
    fn rejects_mutation_ellipsis_short_quote_and_oob() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("app.py");
        let content = "line_one = 'alpha value here'\nline_two = 'beta value here'\n";
        fs::write(&file, content).unwrap();
        let sha = sha256_hex(content.as_bytes());
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();
        let evidence = vec![mk_evidence("app.py", 1, 2, &sha)];

        // Ellipsis stitching rejected
        let stitched = r#"[[app.py#L1-L2 | "line_one = 'alpha ... beta value here'"]]"#;
        let v = CitationVerifier.verify_markdown(
            stitched,
            &evidence,
            &sandbox,
            VerifyPolicy::default(),
        );
        assert!(!v.passed());
        assert_eq!(
            v.violations[0].code,
            ViolationCode::EllipsisStitchingForbidden
        );

        // Short quote rejected at Layer 1
        let short = r#"[[app.py#L1 | "alpha value"]]"#;
        let v_short =
            CitationVerifier.verify_markdown(short, &evidence, &sandbox, VerifyPolicy::default());
        assert!(!v_short.passed());
        assert_eq!(v_short.violations[0].code, ViolationCode::QuoteTooShort);

        // Out-of-bounds line range rejected
        let oob = r#"[[app.py#L1-L99 | "line_one = 'alpha value here'"]]"#;
        let v_oob =
            CitationVerifier.verify_markdown(oob, &evidence, &sandbox, VerifyPolicy::default());
        assert!(!v_oob.passed());
        assert!(
            v_oob
                .violations
                .iter()
                .any(|x| x.code == ViolationCode::LineRangeOutOfBounds)
        );

        // Mutated disk file rejected (with self-mutation note)
        fs::write(
            &file,
            "line_one = 'MUTATED'\nline_two = 'beta value here'\n",
        )
        .unwrap();
        let mut evidence_with_edit = evidence.clone();
        evidence_with_edit.push(EvidenceRecord {
            ts: "2026-12-25T00:01:00Z".to_string(),
            tool: "Edit".to_string(),
            kind: EvidenceKind::Mutate,
            source_path: "app.py".to_string(),
            start_line: 1,
            end_line: 1,
            file_sha256: sha256_hex(b"new"),
        });
        let valid_before = r#"[[app.py#L1-L2 | "line_two = 'beta value here'"]]"#;
        let v_mut = CitationVerifier.verify_markdown(
            valid_before,
            &evidence_with_edit,
            &sandbox,
            VerifyPolicy::default(),
        );
        assert!(!v_mut.passed());
        assert_eq!(
            v_mut.violations[0].code,
            ViolationCode::SourceFileMutatedSinceRead
        );
        assert!(
            v_mut.violations[0]
                .message
                .contains("edited in this session")
        );
    }

    #[test]
    fn provenance_warns_by_default_blocks_when_enforced_and_degrades_without_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.rs");
        let b = tmp.path().join("b.rs");
        fs::write(&a, "pub fn alpha_function_example() {}\n").unwrap();
        fs::write(&b, "pub fn beta_function_example() {}\n").unwrap();
        let sha_a = sha256_hex(b"pub fn alpha_function_example() {}\n");
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();

        // Only `a.rs` was read, report cites `b.rs`
        let evidence = vec![mk_evidence("a.rs", 1, 1, &sha_a)];
        let md = r#"See [[b.rs#L1 | "pub fn beta_function_example() {}"]] and plain b.rs:99."#;

        // Default Phase 1 policy: provenance warns (does not block), plain ref warns
        let v_warn =
            CitationVerifier.verify_markdown(md, &evidence, &sandbox, VerifyPolicy::default());
        assert!(v_warn.passed());
        assert!(v_warn.violations.iter().any(|v| {
            v.code == ViolationCode::UnreadFile && v.severity == ViolationSeverity::Warning
        }));
        assert!(v_warn.violations.iter().any(|v| {
            v.code == ViolationCode::PlainRefOutOfBounds && v.severity == ViolationSeverity::Warning
        }));

        // Enforced provenance with evidence present: blocks
        let strict = VerifyPolicy {
            enforce_provenance: true,
            ..VerifyPolicy::default()
        };
        let v_strict = CitationVerifier.verify_markdown(md, &evidence, &sandbox, strict);
        assert!(!v_strict.passed());
        assert!(v_strict.violations.iter().any(|v| {
            v.code == ViolationCode::UnreadFile && v.severity == ViolationSeverity::Error
        }));

        // Enforced provenance WITHOUT any evidence: degrades to warning
        let v_no_ev = CitationVerifier.verify_markdown(md, &[], &sandbox, strict);
        assert!(v_no_ev.passed());
        assert!(v_no_ev.violations.iter().any(|v| {
            v.code == ViolationCode::NoEvidenceSession && v.severity == ViolationSeverity::Warning
        }));
    }

    #[test]
    fn coalesces_adjacent_reads_allows_literal_ellipsis_and_ignores_stale_sha_spans() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("code.rs");
        let v1 = "fn first_line_example() {}\nfn literal_ellipsis(x: ...) {}\nfn third_line_example() {}\n";
        fs::write(&file, v1).unwrap();
        let sha1 = sha256_hex(v1.as_bytes());
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();

        // Adjacent reads [1,1] + [2,2] coalesce to [1,2], and literal `...` in source is allowed
        let strict = VerifyPolicy {
            enforce_provenance: true,
            ..VerifyPolicy::default()
        };
        let evidence = vec![
            mk_evidence("code.rs", 1, 1, &sha1),
            mk_evidence("code.rs", 2, 2, &sha1),
        ];
        let md_literal =
            r#"[[code.rs#L1-L2 | "fn first_line_example() {} fn literal_ellipsis(x: ...) {}"]]"#;
        let v_ok = CitationVerifier.verify_markdown(md_literal, &evidence, &sandbox, strict);
        assert!(v_ok.passed(), "{:?}", v_ok.violations);

        // Mutate file and re-read ONLY line 1 under sha2: citing line 3 (never read under sha2)
        // or line 2 (only read under stale sha1) must fail strict provenance.
        let v2 = "fn updated_first_line() {}\nfn literal_ellipsis(x: ...) {}\nfn third_line_example() {}\n";
        fs::write(&file, v2).unwrap();
        let sha2 = sha256_hex(v2.as_bytes());
        let mut evidence2 = evidence;
        evidence2.push(mk_evidence("code.rs", 1, 1, &sha2));

        let md_stale = r#"[[code.rs#L2 | "fn literal_ellipsis(x: ...) {}"]]"#;
        let v_stale = CitationVerifier.verify_markdown(md_stale, &evidence2, &sandbox, strict);
        assert!(!v_stale.passed());
        assert!(
            v_stale
                .violations
                .iter()
                .any(|v| v.code == ViolationCode::UnreadLineSpan)
        );

        let md_fresh = r#"[[code.rs#L1 | "fn updated_first_line() {}"]]"#;
        let v_fresh = CitationVerifier.verify_markdown(md_fresh, &evidence2, &sandbox, strict);
        assert!(v_fresh.passed(), "{:?}", v_fresh.violations);
    }

    #[test]
    fn rejects_sandbox_escape_and_formats_repair_feedback() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();
        let md = r#"Escape [[../etc/passwd#L1 | "root:x:0:0:root:/root:/bin/sh"]]"#;
        let v = CitationVerifier.verify_markdown(md, &[], &sandbox, VerifyPolicy::default());
        assert!(!v.passed());
        assert!(
            v.violations
                .iter()
                .any(|x| x.code == ViolationCode::SourceFileMissing)
        );
        let feedback = CitationVerifier::format_repair_feedback(&v);
        assert!(feedback.contains("SOURCE_FILE_MISSING"));
        assert!(feedback.contains("ANCHOR"));
    }
}
