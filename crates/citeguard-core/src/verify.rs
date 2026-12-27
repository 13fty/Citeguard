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
use crate::text::{line_byte_ranges, normalize_quote, sha256_hex};

pub const REPAIR_FEEDBACK_PREFIX: &str = "Citation verification FAILED (citeguard";

#[derive(Debug, Default, Clone, Copy)]
pub struct CitationVerifier;

struct EvidenceIndex {
    all_intervals_by_path: HashMap<String, Vec<(i64, i64)>>,
    intervals_by_path_sha: HashMap<String, HashMap<String, Vec<(i64, i64)>>>,
    any_sha_intervals_by_path: HashMap<String, Vec<(i64, i64)>>,
    read_hashes_after_last_mutate: HashMap<String, HashSet<String>>,
    ever_hashed_read_paths: HashSet<String>,
    mutated_after_read_paths: HashSet<String>,
    mutated_paths: HashSet<String>,
}

impl EvidenceIndex {
    fn from_records(evidence: &[EvidenceRecord]) -> Self {
        let mut raw_all_by_path: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
        let mut raw_by_path_sha: HashMap<(String, String), Vec<(i64, i64)>> = HashMap::new();
        let mut raw_empty_sha_by_path: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
        let mut read_hashes_after_last_mutate: HashMap<String, HashSet<String>> = HashMap::new();
        let mut ever_hashed_read_paths: HashSet<String> = HashSet::new();
        let mut mutated_after_read_paths: HashSet<String> = HashSet::new();
        let mut mutated_paths: HashSet<String> = HashSet::new();

        for ev in evidence {
            match ev.kind {
                EvidenceKind::Read => {
                    let span = (ev.start_line, ev.end_line);
                    raw_all_by_path
                        .entry(ev.source_path.clone())
                        .or_default()
                        .push(span);
                    if ev.file_sha256.is_empty() {
                        raw_empty_sha_by_path
                            .entry(ev.source_path.clone())
                            .or_default()
                            .push(span);
                    } else {
                        raw_by_path_sha
                            .entry((ev.source_path.clone(), ev.file_sha256.clone()))
                            .or_default()
                            .push(span);
                        ever_hashed_read_paths.insert(ev.source_path.clone());
                        read_hashes_after_last_mutate
                            .entry(ev.source_path.clone())
                            .or_default()
                            .insert(ev.file_sha256.clone());
                        mutated_after_read_paths.remove(&ev.source_path);
                    }
                }
                EvidenceKind::Mutate => {
                    mutated_paths.insert(ev.source_path.clone());
                    if raw_all_by_path.contains_key(&ev.source_path) {
                        mutated_after_read_paths.insert(ev.source_path.clone());
                        if let Some(shas) = read_hashes_after_last_mutate.get_mut(&ev.source_path) {
                            shas.clear();
                        }
                    }
                }
            }
        }

        let all_intervals_by_path: HashMap<String, Vec<(i64, i64)>> = raw_all_by_path
            .into_iter()
            .map(|(p, spans)| (p, coalesce_intervals(&spans)))
            .collect();

        let mut intervals_by_path_sha: HashMap<String, HashMap<String, Vec<(i64, i64)>>> =
            HashMap::new();
        for ((p, sha), mut spans) in raw_by_path_sha {
            if let Some(empty_spans) = raw_empty_sha_by_path.get(&p) {
                spans.extend_from_slice(empty_spans);
            }
            intervals_by_path_sha
                .entry(p)
                .or_default()
                .insert(sha, coalesce_intervals(&spans));
        }

        let any_sha_intervals_by_path: HashMap<String, Vec<(i64, i64)>> = raw_empty_sha_by_path
            .into_iter()
            .map(|(p, spans)| (p, coalesce_intervals(&spans)))
            .collect();

        Self {
            all_intervals_by_path,
            intervals_by_path_sha,
            any_sha_intervals_by_path,
            read_hashes_after_last_mutate,
            ever_hashed_read_paths,
            mutated_after_read_paths,
            mutated_paths,
        }
    }

    fn has_read_evidence(&self) -> bool {
        !self.all_intervals_by_path.is_empty()
    }

    fn needs_sha256(&self, canon_rel: &str) -> bool {
        self.ever_hashed_read_paths.contains(canon_rel)
            || self.mutated_after_read_paths.contains(canon_rel)
    }

    fn is_mutated_since_read(&self, canon_rel: &str, current_sha: &str) -> bool {
        if self.mutated_after_read_paths.contains(canon_rel) {
            return true;
        }
        self.read_hashes_after_last_mutate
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
    ) -> Option<&[(i64, i64)]> {
        if !self.all_intervals_by_path.contains_key(canon_rel) {
            return None;
        }
        if mutated_since_read {
            return self.all_intervals_by_path.get(canon_rel).map(Vec::as_slice);
        }
        if let Some(exact) = self
            .intervals_by_path_sha
            .get(canon_rel)
            .and_then(|by_sha| by_sha.get(current_sha))
        {
            return Some(exact.as_slice());
        }
        if let Some(empty_sha) = self.any_sha_intervals_by_path.get(canon_rel) {
            return Some(empty_sha.as_slice());
        }
        Some(&[])
    }
}

fn intervals_cover_span(intervals: &[(i64, i64)], start: i64, end: i64) -> bool {
    let idx = intervals.partition_point(|&(s, _)| s <= start);
    idx > 0 && intervals[idx - 1].1 >= end
}

struct CachedSourceFile {
    sha256: Option<String>,
    text: String,
    bom_offset: usize,
    line_ranges: Vec<(usize, usize)>,
}

impl CachedSourceFile {
    fn line_count(&self) -> usize {
        self.line_ranges.len()
    }

    fn text_no_bom(&self) -> &str {
        &self.text[self.bom_offset..]
    }

    fn span_slice(&self, start_line: i64, end_line: i64) -> &str {
        let start_byte = self.line_ranges[(start_line - 1) as usize].0;
        let end_byte = self.line_ranges[(end_line - 1) as usize].1;
        &self.text_no_bom()[start_byte..end_byte]
    }
}

#[derive(Default)]
struct SourceFileCache {
    by_canon_rel: HashMap<String, CachedSourceFile>,
    resolved_rel_by_raw: HashMap<String, Result<String, String>>,
}

impl SourceFileCache {
    fn resolve_and_load(
        &mut self,
        sandbox: &WorkspaceSandbox,
        raw_path: &str,
        evidence_index: &EvidenceIndex,
    ) -> Result<String, String> {
        if let Some(cached) = self.resolved_rel_by_raw.get(raw_path) {
            return cached.clone();
        }

        let outcome = (|| -> Result<String, String> {
            let resolved = sandbox
                .resolve_relative_path(raw_path)
                .map_err(|e| e.to_string())?;
            if !resolved.is_file() {
                return Err(format!("Source file '{raw_path}' does not exist."));
            }
            let canon_rel = sandbox
                .to_relative_posix(&resolved)
                .unwrap_or_else(|_| raw_path.to_string());
            let need_sha256 = evidence_index.needs_sha256(&canon_rel);
            self.get_or_load(&resolved, &canon_rel, need_sha256)
                .ok_or_else(|| format!("Unable to read source file '{canon_rel}'."))?;
            Ok(canon_rel)
        })();

        self.resolved_rel_by_raw
            .insert(raw_path.to_string(), outcome.clone());
        outcome
    }

    fn get_or_load(
        &mut self,
        resolved: &Path,
        canon_rel: &str,
        need_sha256: bool,
    ) -> Option<&CachedSourceFile> {
        if !self.by_canon_rel.contains_key(canon_rel) {
            let raw_bytes = fs::read(resolved).ok()?;
            let sha256 = need_sha256.then(|| sha256_hex(&raw_bytes));
            let text = match String::from_utf8(raw_bytes) {
                Ok(s) => s,
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
            };
            let bom_offset = if text.starts_with('\u{feff}') {
                '\u{feff}'.len_utf8()
            } else {
                0
            };
            let line_ranges = line_byte_ranges(&text[bom_offset..]);
            self.by_canon_rel.insert(
                canon_rel.to_string(),
                CachedSourceFile {
                    sha256,
                    text,
                    bom_offset,
                    line_ranges,
                },
            );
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

        let current_sha = self.source_cache.by_canon_rel[&canon_rel]
            .sha256
            .clone()
            .unwrap_or_default();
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
        match self.source_cache.resolve_and_load(
            self.sandbox,
            &citation.source_path,
            &self.evidence_index,
        ) {
            Ok(canon_rel) => Some(canon_rel),
            Err(msg) => {
                self.flags.anchor_passed = false;
                self.violations.push(ValidationViolation::new(
                    ViolationCode::SourceFileMissing,
                    ViolationSeverity::Error,
                    Some(c_idx),
                    Some(citation.source_path.clone()),
                    msg,
                ));
                None
            }
        }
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
                if intervals_cover_span(intervals, citation.start_line, citation.end_line) {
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

        let source = &self.source_cache.by_canon_rel[canon_rel];
        let line_count = source.line_count();
        if (citation.end_line as usize) > line_count {
            self.flags.anchor_passed = false;
            self.violations.push(ValidationViolation::new(
                ViolationCode::LineRangeOutOfBounds,
                ViolationSeverity::Error,
                Some(c_idx),
                Some(canon_rel.to_string()),
                format!(
                    "Cited end_line={} exceeds total lines ({line_count}) in '{canon_rel}'.",
                    citation.end_line
                ),
            ));
            return false;
        }

        let span_text = source.span_slice(citation.start_line, citation.end_line);
        let norm_span = normalize_quote(span_text);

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
            let Ok(canon_rel) = self.source_cache.resolve_and_load(
                self.sandbox,
                &pref.source_path,
                &self.evidence_index,
            ) else {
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
            };
            let line_count = self.source_cache.by_canon_rel[&canon_rel].line_count();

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

    #[test]
    fn detects_aba_revert_mutation_after_read() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("aba.rs");
        let v1 = "pub fn original_implementation() -> u32 { 1 }\n";
        fs::write(&file, v1).unwrap();
        let sha1 = sha256_hex(v1.as_bytes());
        let sha2 = sha256_hex(b"pub fn intermediate_edit() -> u32 { 2 }\n");
        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();

        let evidence = vec![
            mk_evidence("aba.rs", 1, 1, &sha1),
            EvidenceRecord {
                ts: "2026-12-27T00:01:00Z".to_string(),
                tool: "Edit".to_string(),
                kind: EvidenceKind::Mutate,
                source_path: "aba.rs".to_string(),
                start_line: 1,
                end_line: 1,
                file_sha256: sha2,
            },
            EvidenceRecord {
                ts: "2026-12-27T00:02:00Z".to_string(),
                tool: "Edit".to_string(),
                kind: EvidenceKind::Mutate,
                source_path: "aba.rs".to_string(),
                start_line: 1,
                end_line: 1,
                file_sha256: sha1,
            },
        ];

        let md = r#"[[aba.rs#L1 | "pub fn original_implementation() -> u32 { 1 }"]]"#;
        let verdict =
            CitationVerifier.verify_markdown(md, &evidence, &sandbox, VerifyPolicy::default());
        assert!(!verdict.passed());
        assert!(
            verdict
                .violations
                .iter()
                .any(|v| v.code == ViolationCode::SourceFileMutatedSinceRead)
        );
    }

    mod property_tests {
        use super::*;
        use crate::text::split_lines;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn verdict_algebra_determinism_and_provenance_monotonicity(
                lines in prop::collection::vec("[A-Za-z0-9 _()=;]{16,32}", 1..8),
                use_crlf in any::<bool>(),
                with_bom in any::<bool>(),
                cite_start in 1usize..=8,
                cite_end in 1usize..=8,
                read_start in 1usize..=8,
                read_end in 1usize..=8,
                corrupt_quote in any::<bool>()
            ) {
                let tmp = tempfile::tempdir().unwrap();
                let sep = if use_crlf { "\r\n" } else { "\n" };
                let mut content = lines.join(sep);
                content.push_str(sep);
                if with_bom {
                    content.insert(0, '\u{feff}');
                }
                let file = tmp.path().join("mod.rs");
                fs::write(&file, &content).unwrap();
                let sha = sha256_hex(content.as_bytes());
                let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();

                let n_lines = lines.len();
                let s = cite_start.min(n_lines);
                let e = cite_end.min(n_lines).max(s);
                let quote = if corrupt_quote {
                    "totally fabricated non matching excerpt".to_string()
                } else {
                    lines[s - 1..e].join(" ")
                };
                let md = format!("[[mod.rs#L{s}-L{e} | \"{quote}\"]]");
                let rs = read_start.min(n_lines) as i64;
                let re = (read_end.min(n_lines) as i64).max(rs);
                let evidence = vec![mk_evidence("mod.rs", rs, re, &sha)];

                let warn_policy = VerifyPolicy::default();
                let strict_policy = VerifyPolicy {
                    provenance_mode: ProvenanceMode::EnforceWhenEvidencePresent,
                    ..VerifyPolicy::default()
                };

                let v_warn = CitationVerifier.verify_markdown(&md, &evidence, &sandbox, warn_policy);
                let v_warn_2 = CitationVerifier.verify_markdown(&md, &evidence, &sandbox, warn_policy);
                let v_strict = CitationVerifier.verify_markdown(&md, &evidence, &sandbox, strict_policy);

                prop_assert_eq!(&v_warn, &v_warn_2);
                for v in [&v_warn, &v_strict] {
                    prop_assert_eq!(v.passed(), v.error_count() == 0);
                    prop_assert_eq!(v.all_clean(), v.error_count() == 0 && v.warning_count() == 0);
                    prop_assert!(v.passed_citations <= v.total_citations);
                    for vio in &v.violations {
                        prop_assert_eq!(vio.layer, vio.code.layer());
                    }
                }
                if v_strict.passed() {
                    prop_assert!(v_warn.passed());
                }
                if !corrupt_quote
                    && normalize_quote(&quote).chars().count()
                        >= warn_policy.min_normalized_quote_chars
                {
                    prop_assert!(
                        v_warn.passed(),
                        "expected valid verbatim quote to pass warn policy: {:?}",
                        v_warn.violations
                    );
                    let ref_lines = split_lines(&content);
                    let ref_norm = normalize_quote(&ref_lines[s - 1..e].join("\n"));
                    prop_assert!(ref_norm.contains(&normalize_quote(&quote)));
                }
            }
        }
    }
}
