# Citation Syntax & Violation Code Reference

## 1. Inline Verbatim Citations (`[[...]]`)

`citeguard` validates every inline citation matching:

```text
[[relative/path.ext#L<start> | "exact verbatim excerpt"]]
[[relative/path.ext#L<start>-L<end> | "exact verbatim excerpt"]]
```

### Examples

```markdown
Fenced writes live in [[crates/citeguard-core/src/verify.rs#L40-L52 | "CitationVerifier.verify_parsed"]].
The CLI entrypoint is documented at [[README.md#L3 | "Deterministic, zero-LLM, millisecond-latency citation integrity verification"]].
Internal double quotes are escaped: [[app.py#L1 | "token == \"expected-secret-token\""]].
```

### Rules
1. **Workspace-relative paths**: Paths must be relative to the repository root (`src/lib.rs` or `./src/lib.rs`). Absolute paths and `../` escapes fail with `SOURCE_FILE_MISSING`.
2. **1-indexed line numbers**: Line numbering matches Claude Code's `Read` tool:
   - Leading UTF-8 BOM (`\u{feff}`) is stripped from line 1.
   - Both LF (`\n`) and CRLF (`\r\n`) endings are normalized identically.
   - A trailing newline at EOF does not add a phantom extra line.
3. **Escaping**: Escape literal `"` inside the excerpt as `\"`. Other backslashes (such as `\n` or `\d` in regex literals) are kept verbatim.
4. **Contiguous verbatim match**: Normalization applies Unicode NFC, smart-quote ASCII folding (`“`/`”` → `"`, `‘`/`’` → `'`), and whitespace collapse. Stitching non-adjacent lines with `...` or `…` is rejected (`ELLIPSIS_STITCHING_FORBIDDEN`) unless the ellipsis literally appears in the cited source lines.
5. **Minimum quote length**: Normalized `quote_excerpt` must contain at least `15` characters (configurable via `--min-quote-chars`).
6. **Fenced code blocks**: Triple-backtick (```` ``` ````) and tilde (`~~~`) fenced code blocks are ignored so examples inside code blocks do not trigger false positives. Inline backticks around a citation (`` `[[...]]` ``) **are** verified.

---

## 2. Plain File-Line References (Warning-Only)

Unquoted references outside `[[...]]` and fenced code blocks — such as `src/foo.rs:42`, `src/foo.rs:42-50`, `src/foo.rs#L42`, or `src/foo.rs#L42-L50` — are checked for file existence and valid line bounds. Failures emit non-blocking warnings (`PLAIN_REF_FILE_MISSING`, `PLAIN_REF_OUT_OF_BOUNDS`). URLs (`https://...`) and host:port domains (`api.example.com:8080`) are ignored.

---

## 3. Violation Codes

| Layer | Code | Default Severity | Meaning & Fix |
| :--- | :--- | :---: | :--- |
| Syntax | `SYNTAX_INVALID` | Error | Malformed `[[...]]` tag, empty path, missing `#L`, or `end < start`. |
| Syntax | `QUOTE_TOO_SHORT` | Error | Normalized quote shorter than 15 characters; quote a fuller contiguous phrase. |
| Provenance | `NO_EVIDENCE_SESSION` | Warning | No `.citeguard/evidence/<session>.jsonl` exists; Layer 2 degraded to warning. |
| Provenance | `UNREAD_FILE` | Warning (Error with `--enforce-provenance`) | Cited file was never observed via `Read`/`Grep` in the session. |
| Provenance | `UNREAD_LINE_SPAN` | Warning (Error with `--enforce-provenance`) | Cited span falls outside coalesced observed read intervals for the current file SHA-256. |
| Anchor | `SOURCE_FILE_MISSING` | Error | File does not exist on disk or escapes workspace sandbox. |
| Anchor | `SOURCE_FILE_MUTATED_SINCE_READ` | Error | Current disk SHA-256 does not match any recorded read SHA-256; re-read file to refresh line anchors. |
| Anchor | `LINE_RANGE_OUT_OF_BOUNDS` | Error | `end_line` exceeds the file's actual line count. |
| Anchor | `ELLIPSIS_STITCHING_FORBIDDEN` | Error | Quote contains `...` or `…` not present in the source span; split into separate citations. |
| Anchor | `QUOTE_NOT_FOUND_IN_SPAN` | Error | Normalized quote is not a substring of normalized text in `L<start>-L<end>`. |
| Anchor | `PLAIN_REF_FILE_MISSING` | Warning | Plain `path:line` reference points to a missing file. |
| Anchor | `PLAIN_REF_OUT_OF_BOUNDS` | Warning | Plain `path:line` reference exceeds file length. |
