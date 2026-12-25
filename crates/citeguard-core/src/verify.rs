//! Deterministic 3-Layer Citation Integrity Verifier.
//!
//! Guarantees Citation Integrity:
//! - Layer 1 (Syntax): valid `[[path#Lstart(-Lend)? | "quote"]]` format & minimum quote length.
//! - Layer 2 (Provenance): cited span falls inside coalesced read intervals from session evidence
//!   (warning-only by default or when session evidence is absent).
//! - Layer 3 (Anchor): sandboxed disk resolution, SHA-256 drift detection, line-range bounds,
//!   ellipsis-stitching rejection, and Unicode NFC normalized verbatim substring matching.
//!
//! Does NOT invoke any LLM and does NOT claim semantic entailment between quote and claim.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::evidence::coalesce_intervals;
use crate::model::{
    Citation, EvidenceKind, EvidenceRecord, ParsedDocument, PlainRef, ProvenanceMode,
    ValidationVerdict, ValidationViolation, VerifyPolicy, ViolationCode, ViolationSeverity,
};
use crate::parse::parse_markdown;
use crate::sandbox::WorkspaceSandbox;
use crate::text::{normalize_quote, sha256_hex, split_lines};

pub const REPAIR_FEEDBACK_PREFIX: &str = "Citation verification FAILED (citeguard";

#[derive(Debug, Default, Clone, Copy)]
pub struct CitationVerifier;

struct ReadSpan {
    sha256: String,
    start_line: i64,
    end_line: i64,
}

struct EvidenceIndex {
    reads_by_path: HashMap<String, Vec<ReadSpan>>,
    read_hashes_by_path: HashMap<String, HashSet<String>>,
    mutated_paths: HashSet<String>,
}

impl EvidenceIndex {
    fn from_records(evidence: &[EvidenceRecord]) -> Self {
        let mut reads_by_path: HashMap<String, Vec<ReadSpan>> = HashMap::new();
        let mut read_hashes_by_path: HashMap<String, HashSet<String>> = HashMap::new();
        let mut mutated_paths: HashSet<String> = HashSet::new();

        for ev in evidence {
            match ev.kind {
                EvidenceKind::Read => {
                    reads_by_path
                        .entry(ev.source_path.clone())
                        .or_default()
                        .push(ReadSpan {
                            sha256: ev.file_sha256.clone(),
                            start_line: ev.start_line,
                            end_line: ev.end_line,
                        });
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

        Self {
            reads_by_path,
            read_hashes_by_path,
            mutated_paths,
        }
    }

    fn has_read_evidence(&self) -> bool {
        !self.reads_by_path.is_empty()
    }

    fn is_mutated_since_read(&self, canon_rel: &str, current_sha: &str) -> bool {
        self.read_hashes_by_path
            .get(canon_rel)
            .is_some_and(|shas| !shas.is_empty() && !shas.contains(current_sha))
    }

    fn was_self_mutated(&self, canon_rel: &str) -> bool {
        self.mutated_paths.contains(canon_rel)
    }

    fn observed_intervals_for(
        &self,
        canon_rel: &str,
        current_sha: &str,
        mutated_since_read: bool,
    ) -> Option<Vec<(i64, i64)>> {
        let records = self.reads_by_path.get(canon_rel)?;
        let matching_spans: Vec<(i64, i64)> = if mutated_since_read {
            records.iter().map(|r| (r.start_line, r.end_line)).collect()
        } else {
            records
                .iter()
                .filter(|r| r.sha256.is_empty() || r.sha256 == current_sha)
                .map(|r| (r.start_line, r.end_line))
                .collect()
        };
        Some(coalesce_intervals(&matching_spans))
    }
}

struct CachedSourceFile {
    sha256: String,
    lines: Vec<String>,
}

#[derive(Default)]
struct SourceFileCache {
    by_canon_rel: HashMap<String, CachedSourceFile>,
}

impl SourceFileCache {
    fn get_or_load(&mut self, resolved: &Path, canon_rel: &str) -> Option<&CachedSourceFile> {
        if !self.by_canon_rel.contains_key(canon_rel) {
            let raw_bytes = fs::read(resolved).ok()?;
            let sha256 = sha256_hex(&raw_bytes);
            let lines = split_lines(&String::from_utf8_lossy(&raw_bytes));
            self.by_canon_rel
                .insert(canon_rel.to_string(), CachedSourceFile { sha256, lines });
        }
        self.by_canon_rel.get(canon_rel)
    }
}

struct LayerFlags {
    syntax_passed: bool,
    provenance_passed: bool,
    anchor_passed: bool,
}

struct VerifyRun<'a> {
    sandbox: &'a WorkspaceSandbox,
    policy: VerifyPolicy,
    evidence_index: EvidenceIndex,
    provenance_severity: ViolationSeverity,
    source_cache: SourceFileCache,
    flags: LayerFlags,
    violations: Vec<ValidationViolation>,
}

impl<'a> VerifyRun<'a> {
    fn new(
        parsed: &ParsedDocument,
        evidence: &[EvidenceRecord],
        sandbox: &'a WorkspaceSandbox,
        policy: VerifyPolicy,
    ) -> Self {
        let mut violations = Vec::new();
        for bad in &parsed.malformed {
            violations.push(ValidationViolation::new(
                ViolationCode::SyntaxInvalid,
                ViolationSeverity::Error,
                None,
                None,
                format!("Malformed citation `{}`: {}", bad.raw, bad.reason),
            ));
        }

        let evidence_index = EvidenceIndex::from_records(evidence);
        let has_evidence = evidence_index.has_read_evidence();
        if !has_evidence && !parsed.citations.is_empty() {
            violations.push(ValidationViolation::new(
                ViolationCode::NoEvidenceSession,
                ViolationSeverity::Warning,
                None,
                None,
                "No session read evidence found; Layer-2 provenance checks degraded to warning.",
            ));
        }

        let provenance_severity = match (policy.provenance_mode, has_evidence) {
            (ProvenanceMode::EnforceWhenEvidencePresent, true) => ViolationSeverity::Error,
            _ => ViolationSeverity::Warning,
        };

        Self {
            sandbox,
            policy,
            evidence_index,
            provenance_severity,
            source_cache: SourceFileCache::default(),
            flags: LayerFlags {
                syntax_passed: parsed.malformed.is_empty(),
                provenance_passed: true,
                anchor_passed: true,
            },
            violations,
        }
    }

    fn verify_citation(&mut self, c_idx: usize, citation: &Citation) -> bool {
        let Some(norm_quote) = self.validate_citation_syntax(c_idx, citation) else {
            return false;
        };
        let Some(canon_rel) = self.resolve_and_load_source(c_idx, citation) else {
            return false;
        };

        let current_sha = self.source_cache.by_canon_rel[&canon_rel].sha256.clone();
        let mutated_since_read = self
            .evidence_index
            .is_mutated_since_read(&canon_rel, &current_sha);

        let provenance_blocked = self.check_citation_provenance(
            c_idx,
            citation,
            &canon_rel,
            &current_sha,
            mutated_since_read,
        );
        let anchor_ok = self.check_citation_anchor(
            c_idx,
            citation,
            &canon_rel,
            &norm_quote,
            mutated_since_read,
        );

        anchor_ok && !provenance_blocked
    }

    fn validate_citation_syntax(&mut self, c_idx: usize, citation: &Citation) -> Option<String> {
        if citation.source_path.trim().is_empty()
            || citation.start_line < 1
            || citation.end_line < citation.start_line
        {
            self.flags.syntax_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::SyntaxInvalid,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(citation.source_path.clone()),
                format!(
                    "Invalid citation line span L{}-L{} for '{}'.",
                    citation.start_line, citation.end_line, citation.source_path
                ),
            ));
            return None;
        }

        let norm_quote = normalize_quote(&citation.quote_excerpt);
        let quote_chars = norm_quote.chars().count();
        if quote_chars < self.policy.min_normalized_quote_chars {
            self.flags.syntax_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::QuoteTooShort,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(citation.source_path.clone()),
                format!(
                    "Normalized quote_excerpt length ({quote_chars}) must be >= {} characters.",
                    self.policy.min_normalized_quote_chars
                ),
            ));
            return None;
        }

        Some(norm_quote)
    }

    fn resolve_and_load_source(&mut self, c_idx: usize, citation: &Citation) -> Option<String> {
        let resolved = match self.sandbox.resolve_relative_path(&citation.source_path) {
            Ok(path) => path,
            Err(exc) => {
                self.flags.anchor_passed = false;
                self.violations.push(ValidationViolation::new(
                    ViolationCode::SourceFileMissing,
                    ViolationSeverity::Error,
                    Some(c_idx),
                    Some(citation.source_path.clone()),
                    exc.to_string(),
                ));
                return None;
            }
        };

        if !resolved.is_file() {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::SourceFileMissing,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(citation.source_path.clone()),
                format!("Source file '{}' does not exist.", citation.source_path),
            ));
            return None;
        }

        let canon_rel = self
            .sandbox
            .to_relative_posix(&resolved)
            .unwrap_or_else(|_| citation.source_path.clone());

        if self
            .source_cache
            .get_or_load(&resolved, &canon_rel)
            .is_none()
        {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::SourceFileMissing,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.clone()),
                format!("Unable to read source file '{canon_rel}'."),
            ));
            return None;
        }

        Some(canon_rel)
    }

    fn check_citation_provenance(
        &mut self,
        c_idx: usize,
        citation: &Citation,
        canon_rel: &str,
        current_sha: &str,
        mutated_since_read: bool,
    ) -> bool {
        if !self.evidence_index.has_read_evidence() {
            return false;
        }

        match self
            .evidence_index
            .observed_intervals_for(canon_rel, current_sha, mutated_since_read)
        {
            None => {
                let blocked = self.provenance_severity == ViolationSeverity::Error;
                if blocked {
                    self.flags.provenance_passed = false;
                }
                self.violations.push(ValidationViolation::new(
                    ViolationCode::UnreadFile,
                    self.provenance_severity,
                    Some(c_idx),
                    Some(canon_rel.to_string()),
                    format!(
                        "Cited '{canon_rel}' was never observed via Read/Grep in this session."
                    ),
                ));
                blocked
            }
            Some(intervals) => {
                let covered = intervals
                    .iter()
                    .any(|&(s, e)| s <= citation.start_line && citation.end_line <= e);
                if covered {
                    return false;
                }
                let blocked = self.provenance_severity == ViolationSeverity::Error;
                if blocked {
                    self.flags.provenance_passed = false;
                }
                self.violations.push(ValidationViolation::new(
                    ViolationCode::UnreadLineSpan,
                    self.provenance_severity,
                    Some(c_idx),
                    Some(canon_rel.to_string()),
                    format!(
                        "Cited span L{}-L{} of '{canon_rel}' is outside observed read intervals {:?}.",
                        citation.start_line, citation.end_line, intervals
                    ),
                ));
                blocked
            }
        }
    }

    fn check_citation_anchor(
        &mut self,
        c_idx: usize,
        citation: &Citation,
        canon_rel: &str,
        norm_quote: &str,
        mutated_since_read: bool,
    ) -> bool {
        if mutated_since_read {
            self.flags.anchor_passed = false;
            let self_edit_note = if self.evidence_index.was_self_mutated(canon_rel) {
                " (edited in this session after read)"
            } else {
                ""
            };
            self.violations.push(ValidationViolation::new(
                ViolationCode::SourceFileMutatedSinceRead,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.to_string()),
                format!(
                    "File '{canon_rel}' mutated on disk since read{self_edit_note} (SHA-256 mismatch); re-read the file to refresh line anchors."
                ),
            ));
            return false;
        }

        let lines = &self.source_cache.by_canon_rel[canon_rel].lines;
        if (citation.end_line as usize) > lines.len() {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::LineRangeOutOfBounds,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.to_string()),
                format!(
                    "Cited end_line={} exceeds total lines ({}) in '{canon_rel}'.",
                    citation.end_line,
                    lines.len()
                ),
            ));
            return false;
        }

        let start_idx = (citation.start_line - 1) as usize;
        let end_idx = citation.end_line as usize;
        let span_text = lines[start_idx..end_idx].join("\n");
        let norm_span = normalize_quote(&span_text);

        if (norm_quote.contains("...") && !norm_span.contains("..."))
            || (norm_quote.contains('\u{2026}') && !norm_span.contains('\u{2026}'))
        {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::EllipsisStitchingForbidden,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.to_string()),
                "Non-contiguous ellipsis ('...' or '…') stitching is forbidden; split non-adjacent excerpts into separate citations.",
            ));
            return false;
        }

        if !norm_span.contains(norm_quote) {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::QuoteNotFoundInSpan,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.to_string()),
                format!(
                    "quote_excerpt does not match verbatim text in '{canon_rel}' L{}-L{}.",
                    citation.start_line, citation.end_line
                ),
            ));
            return false;
        }

        true
    }

    fn verify_plain_refs(&mut self, plain_refs: &[PlainRef]) -> usize {
        let mut checked = 0usize;
        for pref in plain_refs {
            checked += 1;
            let resolved = match self.sandbox.resolve_relative_path(&pref.source_path) {
                Ok(p) if p.is_file() => p,
                _ => {
                    self.violations.push(ValidationViolation::new(
                        ViolationCode::PlainRefFileMissing,
                        ViolationSeverity::Warning,
                        None,
                        Some(pref.source_path.clone()),
                        format!(
                            "Plain reference '{}' points to a missing or out-of-workspace file.",
                            pref.raw
                        ),
                    ));
                    continue;
                }
            };
            let canon_rel = self
                .sandbox
                .to_relative_posix(&resolved)
                .unwrap_or_else(|_| pref.source_path.clone());
            let Some(source) = self.source_cache.get_or_load(&resolved, &canon_rel) else {
                continue;
            };
            let line_count = source.lines.len();

            if pref.start_line < 1
                || pref.end_line < pref.start_line
                || (pref.end_line as usize) > line_count
            {
                self.violations.push(ValidationViolation::new(
                    ViolationCode::PlainRefOutOfBounds,
                    ViolationSeverity::Warning,
                    None,
                    Some(canon_rel),
                    format!(
                        "Plain reference '{}' line range L{}-L{} is out of bounds (file has {line_count} lines).",
                        pref.raw, pref.start_line, pref.end_line
                    ),
                ));
            }
        }
        checked
    }
}

impl CitationVerifier {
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

    #[must_use]
    pub fn verify_parsed(
        &self,
        parsed: &ParsedDocument,
        evidence: &[EvidenceRecord],
        sandbox: &WorkspaceSandbox,
        policy: VerifyPolicy,
    ) -> ValidationVerdict {
        let mut run = VerifyRun::new(parsed, evidence, sandbox, policy);
        let mut passed_citations = 0usize;
        for (c_idx, citation) in parsed.citations.iter().enumerate() {
            if run.verify_citation(c_idx, citation) {
                passed_citations += 1;
            }
        }
        let plain_refs_checked = if policy.warn_on_broken_plain_refs {
            run.verify_plain_refs(&parsed.plain_refs)
        } else {
            0
        };
        let has_evidence = run.evidence_index.has_read_evidence();

        ValidationVerdict {
            total_citations: parsed.citations.len(),
            passed_citations,
            malformed_citations: parsed.malformed.len(),
            plain_refs_checked,
            syntax_passed: run.flags.syntax_passed,
            provenance_passed: run.flags.provenance_passed,
            anchor_passed: run.flags.anchor_passed,
            has_evidence,
            violations: run.violations,
        }
    }

    #[must_use]
    pub fn format_repair_feedback(verdict: &ValidationVerdict) -> String {
        let mut lines = vec![
            format!("{REPAIR_FEEDBACK_PREFIX} 3-layer deterministic verifier)."),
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

        let short = r#"[[app.py#L1 | "alpha value"]]"#;
        let v_short =
            CitationVerifier.verify_markdown(short, &evidence, &sandbox, VerifyPolicy::default());
        assert!(!v_short.passed());
        assert_eq!(v_short.violations[0].code, ViolationCode::QuoteTooShort);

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

        let evidence = vec![mk_evidence("a.rs", 1, 1, &sha_a)];
        let md = r#"See [[b.rs#L1 | "pub fn beta_function_example() {}"]] and plain b.rs:99."#;

        let v_warn =
            CitationVerifier.verify_markdown(md, &evidence, &sandbox, VerifyPolicy::default());
        assert!(v_warn.passed());
        assert!(v_warn.violations.iter().any(|v| {
            v.code == ViolationCode::UnreadFile && v.severity == ViolationSeverity::Warning
        }));
        assert!(v_warn.violations.iter().any(|v| {
            v.code == ViolationCode::PlainRefOutOfBounds && v.severity == ViolationSeverity::Warning
        }));

        let strict = VerifyPolicy {
            provenance_mode: ProvenanceMode::EnforceWhenEvidencePresent,
            ..VerifyPolicy::default()
        };
        let v_strict = CitationVerifier.verify_markdown(md, &evidence, &sandbox, strict);
        assert!(!v_strict.passed());
        assert!(v_strict.violations.iter().any(|v| {
            v.code == ViolationCode::UnreadFile && v.severity == ViolationSeverity::Error
        }));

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

        let strict = VerifyPolicy {
            provenance_mode: ProvenanceMode::EnforceWhenEvidencePresent,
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
