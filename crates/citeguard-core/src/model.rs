//! Core data models for citations, read evidence, policies, and verification verdicts.

use serde::{Deserialize, Serialize};

/// A parsed inline Markdown citation: `[[path#Lstart(-Lend)? | "quote_excerpt"]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub source_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub quote_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// A malformed `[[...]]` citation attempt captured during Markdown parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalformedCitation {
    pub raw: String,
    pub reason: String,
}

/// A plain file-and-line reference without a verbatim quote (`path:42`, `path#L42-L50`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlainRef {
    pub source_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub raw: String,
}

/// Structured result of parsing a Markdown report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub citations: Vec<Citation>,
    pub malformed: Vec<MalformedCitation>,
    pub plain_refs: Vec<PlainRef>,
}

/// Type of tool observation stored in `.citeguard/evidence/<session>.jsonl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceKind {
    #[default]
    Read,
    Mutate,
}

/// Single provenance event recorded by a PostToolUse hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub ts: String,
    pub tool: String,
    #[serde(default)]
    pub kind: EvidenceKind,
    pub source_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub file_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViolationLayer {
    Syntax,
    Provenance,
    Anchor,
}

impl ViolationLayer {
    #[must_use]
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::Syntax => "SYNTAX",
            Self::Provenance => "PROVENANCE",
            Self::Anchor => "ANCHOR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViolationSeverity {
    Error,
    Warning,
}

impl ViolationSeverity {
    #[must_use]
    pub const fn as_upper(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViolationCode {
    // Layer 1: Syntax
    SyntaxInvalid,
    QuoteTooShort,
    // Layer 2: Provenance
    NoEvidenceSession,
    UnreadFile,
    UnreadLineSpan,
    // Layer 3: Anchor
    SourceFileMissing,
    SourceFileMutatedSinceRead,
    LineRangeOutOfBounds,
    EllipsisStitchingForbidden,
    QuoteNotFoundInSpan,
    // Plain reference warnings (no quote)
    PlainRefFileMissing,
    PlainRefOutOfBounds,
}

impl ViolationCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SyntaxInvalid => "SYNTAX_INVALID",
            Self::QuoteTooShort => "QUOTE_TOO_SHORT",
            Self::NoEvidenceSession => "NO_EVIDENCE_SESSION",
            Self::UnreadFile => "UNREAD_FILE",
            Self::UnreadLineSpan => "UNREAD_LINE_SPAN",
            Self::SourceFileMissing => "SOURCE_FILE_MISSING",
            Self::SourceFileMutatedSinceRead => "SOURCE_FILE_MUTATED_SINCE_READ",
            Self::LineRangeOutOfBounds => "LINE_RANGE_OUT_OF_BOUNDS",
            Self::EllipsisStitchingForbidden => "ELLIPSIS_STITCHING_FORBIDDEN",
            Self::QuoteNotFoundInSpan => "QUOTE_NOT_FOUND_IN_SPAN",
            Self::PlainRefFileMissing => "PLAIN_REF_FILE_MISSING",
            Self::PlainRefOutOfBounds => "PLAIN_REF_OUT_OF_BOUNDS",
        }
    }
}

/// Structured violation or warning emitted by `CitationVerifier`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationViolation {
    pub layer: ViolationLayer,
    pub severity: ViolationSeverity,
    pub code: ViolationCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    pub message: String,
}

/// Runtime policy knobs for 3-layer verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyPolicy {
    /// When `false` (Phase 1 default), Layer-2 misses produce `Warning` instead of `Error`.
    /// Even when `true`, missing session evidence degrades gracefully to `Warning`.
    pub enforce_provenance: bool,
    /// When `true`, plain `path:line` / `path#Lline` references are checked for existence & bounds (Warning only).
    pub check_plain_refs: bool,
    /// Minimum normalized character count for `quote_excerpt` (default: 15).
    pub min_quote_chars: usize,
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self {
            enforce_provenance: false,
            check_plain_refs: true,
            min_quote_chars: 15,
        }
    }
}

/// Aggregated outcome of a 3-layer verification run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationVerdict {
    pub total_citations: usize,
    pub passed_citations: usize,
    pub malformed_citations: usize,
    pub plain_refs_checked: usize,
    pub syntax_passed: bool,
    pub provenance_passed: bool,
    pub anchor_passed: bool,
    pub has_evidence: bool,
    #[serde(default)]
    pub violations: Vec<ValidationViolation>,
}

impl ValidationVerdict {
    /// Returns `true` when there are no `Error`-severity violations.
    #[must_use]
    pub fn passed(&self) -> bool {
        !self
            .violations
            .iter()
            .any(|v| v.severity == ViolationSeverity::Error)
    }

    /// Returns `true` when there are neither errors nor warnings.
    #[must_use]
    pub fn all_clean(&self) -> bool {
        self.violations.is_empty()
    }

    #[must_use]
    pub fn error_count(&self) -> usize {
        self.violations
            .iter()
            .filter(|v| v.severity == ViolationSeverity::Error)
            .count()
    }

    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.violations
            .iter()
            .filter(|v| v.severity == ViolationSeverity::Warning)
            .count()
    }
}
