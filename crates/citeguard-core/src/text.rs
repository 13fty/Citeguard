use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

/// Split UTF-8 text into 1-indexed lines matching Claude Code `Read` numbering:
/// - Strips a leading UTF-8 BOM (`\u{feff}`) if present.
/// - Handles both LF (`\n`) and CRLF (`\r\n`) line endings.
/// - Does not create a phantom trailing empty line when the file ends with `\n`.
#[must_use]
pub fn split_lines(text: &str) -> Vec<String> {
    let without_bom = strip_leading_bom(text);
    without_bom.lines().map(ToString::to_string).collect()
}

/// Count lines with exact parity to `split_lines(text).len()` without per-line heap allocation.
#[must_use]
pub fn count_lines(text: &str) -> usize {
    strip_leading_bom(text).lines().count()
}

#[must_use]
pub(crate) fn strip_leading_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Compute `(start, end)` byte ranges inside `text_without_bom` matching `str::lines()`.
#[must_use]
pub(crate) fn line_byte_ranges(text_without_bom: &str) -> Vec<(usize, usize)> {
    let bytes = text_without_bom.as_bytes();
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let end = if idx > start && bytes[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            ranges.push((start, end));
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        ranges.push((start, bytes.len()));
    }
    ranges
}

#[inline]
const fn is_unicode_ascii_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0B' | b'\x0C' | b'\r')
}

/// Canonicalize quote or source span text for Layer-3 verbatim comparison:
/// strip UTF-8 BOM -> Unicode NFC -> smart-quote ASCII normalization -> whitespace collapse -> trim.
#[must_use]
pub fn normalize_quote(text: &str) -> String {
    if text.is_ascii() {
        let mut out = String::with_capacity(text.len());
        let mut pending_space = false;
        for &b in text.as_bytes() {
            if is_unicode_ascii_whitespace(b) {
                if !out.is_empty() {
                    pending_space = true;
                }
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(b as char);
            }
        }
        return out;
    }

    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.nfc() {
        if ch == '\u{feff}' {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(match ch {
                '\u{201c}' | '\u{201d}' => '"',
                '\u{2018}' | '\u{2019}' => '\'',
                other => other,
            });
        }
    }
    out
}

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_matches_claude_read_numbering_fixtures() {
        assert_eq!(split_lines("alpha\nbeta\n"), vec!["alpha", "beta"]);
        assert_eq!(split_lines("alpha\nbeta"), vec!["alpha", "beta"]);
        assert_eq!(split_lines("alpha\r\nbeta\r\n"), vec!["alpha", "beta"]);
        assert_eq!(split_lines("alpha\r\nbeta"), vec!["alpha", "beta"]);
        assert_eq!(
            split_lines("\u{feff}first line\r\nsecond line\n"),
            vec!["first line", "second line"]
        );
        assert_eq!(split_lines("a\n\nb\n"), vec!["a", "", "b"]);
        assert!(split_lines("").is_empty());
        assert_eq!(split_lines("\n"), vec![""]);
        assert_eq!(split_lines("\r\n"), vec![""]);
    }

    #[test]
    fn normalize_quote_handles_nfc_smart_quotes_and_whitespace() {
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

        fn reference_normalize_quote(text: &str) -> String {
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

        #[test]
        fn ascii_whitespace_predicate_matches_char_is_whitespace_for_all_128_ascii_bytes() {
            for b in 0u8..=127u8 {
                assert_eq!(
                    is_unicode_ascii_whitespace(b),
                    (b as char).is_whitespace(),
                    "mismatch at ASCII byte 0x{b:02x}"
                );
            }
        }

        proptest! {
            #[test]
            fn normalize_quote_is_idempotent_clean_and_matches_reference(s in ".*") {
                let n1 = normalize_quote(&s);
                let n2 = normalize_quote(&n1);
                let ref_n = reference_normalize_quote(&s);
                let has_bom = n1.contains('\u{feff}');
                prop_assert_eq!(&n1, &ref_n);
                prop_assert_eq!(&n1, &n2);
                prop_assert!(!has_bom);
                prop_assert!(!n1.contains("  "));
                prop_assert_eq!(n1.trim(), n1.as_str());
            }

            #[test]
            fn count_lines_and_line_byte_ranges_match_split_lines_exactly(s in ".*") {
                let lines = split_lines(&s);
                prop_assert_eq!(count_lines(&s), lines.len());

                let no_bom = strip_leading_bom(&s);
                let ranges = line_byte_ranges(no_bom);
                prop_assert_eq!(ranges.len(), lines.len());
                for ((start, end), expected_line) in ranges.iter().zip(lines.iter()) {
                    prop_assert_eq!(&no_bom[*start..*end], expected_line.as_str());
                }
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
