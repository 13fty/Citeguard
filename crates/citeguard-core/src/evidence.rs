use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::model::EvidenceRecord;
use crate::sandbox::CoreError;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedEvidence {
    pub records: Vec<EvidenceRecord>,
    pub skipped_corrupt_lines: usize,
}

/// Merge overlapping or adjacent 1-based inclusive line intervals (`[10,40] + [35,70] -> [10,70]`).
/// Ignores inverted spans (`start > end`) so output intervals are always valid, sorted, and disjoint.
#[must_use]
pub fn coalesce_intervals(spans: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut ordered: Vec<(i64, i64)> = spans.iter().copied().filter(|&(s, e)| s <= e).collect();
    if ordered.is_empty() {
        return Vec::new();
    }
    ordered.sort_unstable();
    let mut merged = vec![ordered[0]];
    for &(start, end) in &ordered[1..] {
        let last = merged.last_mut().expect("non-empty merged vec");
        if start <= last.1.saturating_add(1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Sanitize an arbitrary session ID into a safe single filename component.
#[must_use]
pub fn sanitize_session_id(session_id: &str) -> String {
    let sanitized: String = session_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if sanitized.is_empty() || sanitized.chars().all(|c| c == '_') {
        "default".to_string()
    } else {
        sanitized
    }
}

#[must_use]
pub fn session_evidence_path(root: &Path, session_id: &str) -> PathBuf {
    let safe = sanitize_session_id(session_id);
    root.join(".citeguard")
        .join("evidence")
        .join(format!("{safe}.jsonl"))
}

pub fn append_evidence(path: &Path, records: &[EvidenceRecord]) -> Result<(), CoreError> {
    if records.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CoreError::Io(format!("create evidence dir '{}': {e}", parent.display()))
        })?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| CoreError::Io(format!("open evidence '{}': {e}", path.display())))?;

    let mut buf = String::new();
    for rec in records {
        let line = serde_json::to_string(rec)
            .map_err(|e| CoreError::Io(format!("serialize evidence record: {e}")))?;
        buf.push_str(&line);
        buf.push('\n');
    }
    file.write_all(buf.as_bytes())
        .map_err(|e| CoreError::Io(format!("write evidence '{}': {e}", path.display())))?;
    Ok(())
}

/// Load evidence records from a JSONL file. Returns an empty `LoadedEvidence` if
/// the file does not exist; skips blank or corrupted lines gracefully.
pub fn load_session_evidence(path: &Path) -> Result<LoadedEvidence, CoreError> {
    if !path.is_file() {
        return Ok(LoadedEvidence::default());
    }
    let content = fs::read_to_string(path)
        .map_err(|e| CoreError::Io(format!("read evidence '{}': {e}", path.display())))?;
    let mut loaded = LoadedEvidence::default();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<EvidenceRecord>(trimmed) {
            Ok(rec) => loaded.records.push(rec),
            Err(_) => loaded.skipped_corrupt_lines += 1,
        }
    }
    Ok(loaded)
}

/// Find the most recently modified evidence JSONL under `<root>/.citeguard/evidence/`.
#[must_use]
pub fn find_latest_session_evidence(root: &Path) -> Option<(String, PathBuf)> {
    let dir = root.join(".citeguard").join("evidence");
    let rd = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, String, PathBuf)> = None;
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("default")
            .to_string();
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(b_time, _, _)| mtime > *b_time) {
            best = Some((mtime, stem, path));
        }
    }
    best.map(|(_, id, path)| (id, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::EvidenceKind;

    #[test]
    fn coalesces_overlapping_and_adjacent_intervals() {
        assert_eq!(coalesce_intervals(&[(10, 40), (35, 70)]), vec![(10, 70)]);
        assert_eq!(
            coalesce_intervals(&[(1, 5), (6, 10), (15, 20)]),
            vec![(1, 10), (15, 20)]
        );
        assert!(coalesce_intervals(&[]).is_empty());
    }

    #[test]
    fn sanitizes_session_ids_against_path_traversal() {
        assert_eq!(sanitize_session_id("../../etc/passwd"), "______etc_passwd");
        assert_eq!(sanitize_session_id("abc-123_XYZ"), "abc-123_XYZ");
        assert_eq!(sanitize_session_id("   ///  "), "default");
    }

    #[test]
    fn appends_and_reloads_jsonl_tolerating_corrupt_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let path = session_evidence_path(tmp.path(), "sess-01");
        let rec = EvidenceRecord {
            ts: "2026-12-25T00:00:00Z".to_string(),
            tool: "Read".to_string(),
            kind: EvidenceKind::Read,
            source_path: "src/lib.rs".to_string(),
            start_line: 1,
            end_line: 50,
            file_sha256: "abc123".to_string(),
        };
        append_evidence(&path, std::slice::from_ref(&rec)).unwrap();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{{not valid json").unwrap();

        let loaded = load_session_evidence(&path).unwrap();
        assert_eq!(loaded.records, vec![rec]);
        assert_eq!(loaded.skipped_corrupt_lines, 1);

        let (latest_id, latest_path) = find_latest_session_evidence(tmp.path()).unwrap();
        assert_eq!(latest_id, "sess-01");
        assert_eq!(latest_path, path);
    }

    mod property_tests {
        use super::*;
        use proptest::prelude::*;
        use std::collections::BTreeSet;

        proptest! {
            #[test]
            fn coalesce_intervals_preserves_point_set_and_is_disjoint(
                raw in prop::collection::vec((1i64..200, 1i64..200), 0..30)
            ) {
                let spans: Vec<(i64, i64)> = raw.into_iter().map(|(a, b)| (a.min(b), a.max(b))).collect();
                let merged = coalesce_intervals(&spans);

                for w in merged.windows(2) {
                    prop_assert!(w[0].0 <= w[0].1);
                    prop_assert!(w[1].0 <= w[1].1);
                    prop_assert!(w[0].1 + 1 < w[1].0);
                }

                let mut before = BTreeSet::new();
                for (s, e) in spans {
                    for p in s..=e {
                        before.insert(p);
                    }
                }
                let mut after = BTreeSet::new();
                for (s, e) in merged {
                    for p in s..=e {
                        after.insert(p);
                    }
                }
                prop_assert_eq!(before, after);
            }

            #[test]
            fn coalesce_intervals_handles_extreme_i64_bounds_and_inverted_spans(
                spans in prop::collection::vec((any::<i64>(), any::<i64>()), 0..40)
            ) {
                let merged = coalesce_intervals(&spans);
                for &(s, e) in &merged {
                    prop_assert!(s <= e);
                }
                for w in merged.windows(2) {
                    prop_assert!(w[0].1 < i64::MAX);
                    prop_assert!(w[0].1.saturating_add(1) < w[1].0);
                }
            }

            #[test]
            fn sanitize_session_id_is_always_safe_single_path_component(raw in ".*") {
                let safe = sanitize_session_id(&raw);
                prop_assert!(!safe.is_empty());
                prop_assert!(safe.len() <= 128);
                prop_assert!(!safe.contains(".."));
                prop_assert!(
                    safe.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                );
            }

            #[test]
            fn load_session_evidence_recovers_all_valid_records_around_corrupt_lines(
                valid_count in 0usize..8,
                corrupt_lines in prop::collection::vec("[^{}\n]{1,30}", 0..8)
            ) {
                let tmp = tempfile::tempdir().unwrap();
                let path = session_evidence_path(tmp.path(), "prop-sess");
                let records: Vec<EvidenceRecord> = (0..valid_count)
                    .map(|i| EvidenceRecord {
                        ts: "2026-12-27T00:00:00Z".to_string(),
                        tool: "Read".to_string(),
                        kind: EvidenceKind::Read,
                        source_path: format!("src/f{i}.rs"),
                        start_line: 1,
                        end_line: (i as i64) + 1,
                        file_sha256: format!("sha{i}"),
                    })
                    .collect();
                append_evidence(&path, &records).unwrap();
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                let mut f = OpenOptions::new().create(true).append(true).open(&path).unwrap();
                let mut expected_corrupt = 0usize;
                for line in &corrupt_lines {
                    if !line.trim().is_empty() {
                        writeln!(f, "{line}").unwrap();
                        expected_corrupt += 1;
                    }
                }
                let loaded = load_session_evidence(&path).unwrap();
                prop_assert_eq!(loaded.records, records);
                prop_assert_eq!(loaded.skipped_corrupt_lines, expected_corrupt);
            }
        }
    }
}
