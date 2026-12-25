use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub source_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub quote_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalformedCitation {
    pub raw: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlainRef {
    pub source_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub raw: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub citations: Vec<Citation>,
    pub malformed: Vec<MalformedCitation>,
    pub plain_refs: Vec<PlainRef>,
}

impl ParsedDocument {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.citations.is_empty() && self.malformed.is_empty() && self.plain_refs.is_empty()
    }

    #[must_use]
    pub fn has_only_plain_refs(&self) -> bool {
        self.citations.is_empty() && self.malformed.is_empty() && !self.plain_refs.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceKind {
    #[default]
    Read,
    Mutate,
}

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
    SyntaxInvalid,
    QuoteTooShort,
    NoEvidenceSession,
    UnreadFile,
    UnreadLineSpan,
    SourceFileMissing,
    SourceFileMutatedSinceRead,
    LineRangeOutOfBounds,
    EllipsisStitchingForbidden,
    QuoteNotFoundInSpan,
    PlainRefFileMissing,
    PlainRefOutOfBounds,
}

impl ViolationCode {
    #[must_use]
    pub const fn layer(self) -> ViolationLayer {
        match self {
            Self::SyntaxInvalid | Self::QuoteTooShort => ViolationLayer::Syntax,
            Self::NoEvidenceSession | Self::UnreadFile | Self::UnreadLineSpan => {
                ViolationLayer::Provenance
            }
            Self::SourceFileMissing
            | Self::SourceFileMutatedSinceRead
            | Self::LineRangeOutOfBounds
            | Self::EllipsisStitchingForbidden
            | Self::QuoteNotFoundInSpan
            | Self::PlainRefFileMissing
            | Self::PlainRefOutOfBounds => ViolationLayer::Anchor,
        }
    }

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

impl ValidationViolation {
    #[must_use]
    pub fn new(
        code: ViolationCode,
        severity: ViolationSeverity,
        citation_index: Option<usize>,
        source_path: Option<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            layer: code.layer(),
            severity,
            code,
            citation_index,
            source_path,
            message: message.into(),
        }
    }
}

pub const DEFAULT_MIN_NORMALIZED_QUOTE_CHARS: usize = 15;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceMode {
    #[default]
    WarnOnly,
    EnforceWhenEvidencePresent,
}

impl ProvenanceMode {
    #[must_use]
    pub const fn from_enforce_flag(enforce: bool) -> Self {
        if enforce {
            Self::EnforceWhenEvidencePresent
        } else {
            Self::WarnOnly
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyPolicy {
    pub provenance_mode: ProvenanceMode,
    pub warn_on_broken_plain_refs: bool,
    pub min_normalized_quote_chars: usize,
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self {
            provenance_mode: ProvenanceMode::WarnOnly,
            warn_on_broken_plain_refs: true,
            min_normalized_quote_chars: DEFAULT_MIN_NORMALIZED_QUOTE_CHARS,
        }
    }
}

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
