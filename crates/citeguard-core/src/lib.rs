//! Pure deterministic 3-layer Citation Integrity Verification core.
//!
//! Compile-time layering invariant: zero async runtime (`tokio`), zero MCP/network
//! (`rmcp`, `reqwest`), zero CLI (`clap`), and zero LLM dependencies.

pub mod evidence;
pub mod model;
pub mod parse;
pub mod sandbox;
pub mod text;
pub mod verify;

pub use evidence::{
    LoadedEvidence, append_evidence, coalesce_intervals, find_latest_session_evidence,
    load_session_evidence, sanitize_session_id, session_evidence_path,
};
pub use model::{
    Citation, DEFAULT_MIN_NORMALIZED_QUOTE_CHARS, EvidenceKind, EvidenceRecord, MalformedCitation,
    ParsedDocument, PlainRef, ProvenanceMode, ValidationVerdict, ValidationViolation, VerifyPolicy,
    ViolationCode, ViolationLayer, ViolationSeverity,
};
pub use parse::parse_markdown;
pub use sandbox::{CoreError, WorkspaceSandbox};
pub use text::{count_lines, normalize_quote, sha256_hex, split_lines};
pub use verify::{CitationVerifier, REPAIR_FEEDBACK_PREFIX};
