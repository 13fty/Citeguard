//! Deterministic text line-splitting, Unicode normalization, and SHA-256 helpers.
//!
//! `split_lines` is locked to match Claude Code's 1-indexed `Read` tool numbering
//! across LF, CRLF, missing trailing newline, empty lines, and UTF-8 BOM inputs.

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

/// Split UTF-8 text into 1-indexed lines matching Claude Code `Read` numbering:
/// - Strips a leading UTF-8 BOM (`\u{feff}`) if present.
/// - Handles both LF (`\n`) and CRLF (`\r\n`) line endings.
/// - Does not create a phantom trailing empty line when the file ends with `\n`.
#[must_use]
pub fn split_lines(text: &str) -> Vec<String> {
    let without_bom = text.strip_prefix('\u{feff}').unwrap_or(text);
    without_bom.lines().map(ToString::to_string).collect()
}

/// Canonicalize quote or source span text for Layer-3 verbatim comparison:
/// strip UTF-8 BOM -> Unicode NFC -> smart-quote ASCII normalization -> whitespace collapse -> trim.
#[must_use]
pub fn normalize_quote(text: &str) -> String {
    let translated: String = text
        .nfc()
        .filter(|&ch| ch != '\u{feff}')
        .map(|ch| match ch {
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            other => other,
        })
        .collect();
    translated.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercase hexadecimal SHA-256 digest of raw file bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_matches_claude_read_numbering_fixtures() {
        // Standard LF with trailing newline
        assert_eq!(split_lines("alpha\nbeta\n"), vec!["alpha", "beta"]);
        // LF without trailing newline
        assert_eq!(split_lines("alpha\nbeta"), vec!["alpha", "beta"]);
        // CRLF with and without trailing newline
        assert_eq!(split_lines("alpha\r\nbeta\r\n"), vec!["alpha", "beta"]);
        assert_eq!(split_lines("alpha\r\nbeta"), vec!["alpha", "beta"]);
        // UTF-8 BOM stripped on line 1
        assert_eq!(
            split_lines("\u{feff}first line\r\nsecond line\n"),
            vec!["first line", "second line"]
        );
        // Preserves internal blank lines
        assert_eq!(split_lines("a\n\nb\n"), vec!["a", "", "b"]);
        // Empty file vs single newline
        assert!(split_lines("").is_empty());
        assert_eq!(split_lines("\n"), vec![""]);
        assert_eq!(split_lines("\r\n"), vec![""]);
    }

    #[test]
    fn normalize_quote_handles_nfc_smart_quotes_and_whitespace() {
        // Decomposed "cafe\u{0301}" matches composed "caf\u{00e9}"
        let decomposed = "  \u{feff}\u{201c}cafe\u{0301}\u{201d}\n\t \u{2018}ok\u{2019}  ";
        let composed = "\"caf\u{00e9}\" 'ok'";
        assert_eq!(normalize_quote(decomposed), normalize_quote(composed));
        assert_eq!(normalize_quote(decomposed), "\"caf\u{00e9}\" 'ok'");
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn normalize_quote_is_idempotent_and_clean(s in ".*") {
                let n1 = normalize_quote(&s);
                let n2 = normalize_quote(&n1);
                let has_bom = n1.contains('\u{feff}');
                prop_assert_eq!(&n1, &n2);
                prop_assert!(!has_bom);
                prop_assert!(!n1.contains("  "));
                prop_assert_eq!(n1.trim(), n1.as_str());
            }

            #[test]
            fn split_lines_crlf_matches_lf_and_ignores_single_trailing_newline(
                lines in prop::collection::vec("[^\r\n]+", 1..20)
            ) {
                let lf = lines.join("\n");
                let crlf = lines.join("\r\n");
                let lf_nl = format!("{lf}\n");
                let crlf_nl = format!("{crlf}\r\n");
                let bom_crlf = format!("\u{feff}{crlf_nl}");

                let expected = split_lines(&lf);
                prop_assert_eq!(split_lines(&crlf), expected.clone());
                prop_assert_eq!(split_lines(&lf_nl), expected.clone());
                prop_assert_eq!(split_lines(&crlf_nl), expected.clone());
                if !lines[0].starts_with('\u{feff}') {
                    prop_assert_eq!(split_lines(&bom_crlf), expected);
                }
            }
        }
    }
}
