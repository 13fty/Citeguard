//! High-precision line-level diff engine built on `similar`.

use similar::{ChangeTag, TextDiff};

use crate::models::{DiffHunk, DiffLine, DiffLineKind};

/// Cap emitted diff lines per event so massive generated files stay responsive in the UI.
const MAX_EMITTED_DIFF_LINES: usize = 1_500;

/// Structured output of a line-level comparison between `before` and `after`.
#[derive(Debug, Clone)]
pub struct LineDiffResult {
    pub hunks: Vec<DiffHunk>,
    pub focus_start_line: i64,
    pub focus_end_line: i64,
    pub lines_added: usize,
    pub lines_removed: usize,
    pub preview_line: String,
    pub truncated: bool,
}

/// Compute unified structured hunks and exact spotlight focus lines between two text snapshots.
#[must_use]
pub fn compute_line_diff(before: &str, after: &str, context_radius: usize) -> LineDiffResult {
    let diff = TextDiff::from_lines(before, after);
    let mut hunks = Vec::new();
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    let mut emitted_lines = 0usize;
    let mut truncated = false;
    let mut first_focus_start: Option<i64> = None;
    let mut first_focus_end: Option<i64> = None;
    let mut preview_line = String::new();

    for group in diff.grouped_ops(context_radius) {
        if emitted_lines >= MAX_EMITTED_DIFF_LINES {
            truncated = true;
            break;
        }
        let Some(first_op) = group.first() else {
            continue;
        };
        let Some(last_op) = group.last() else {
            continue;
        };

        let old_start = first_op.old_range().start as i64 + 1;
        let old_lines = (last_op.old_range().end - first_op.old_range().start) as i64;
        let new_start = first_op.new_range().start as i64 + 1;
        let new_lines = (last_op.new_range().end - first_op.new_range().start) as i64;

        let mut hunk_lines = Vec::new();
        for op in &group {
            for change in diff.iter_changes(op) {
                let text = change.value().trim_end_matches(['\r', '\n']).to_string();
                let old_ln = change.old_index().map(|i| i as i64 + 1);
                let new_ln = change.new_index().map(|i| i as i64 + 1);

                let kind = match change.tag() {
                    ChangeTag::Equal => DiffLineKind::Context,
                    ChangeTag::Insert => {
                        lines_added += 1;
                        if let Some(ln) = new_ln {
                            if first_focus_start.is_none() {
                                first_focus_start = Some(ln);
                                first_focus_end = Some(ln);
                            } else if let Some(cur_end) = first_focus_end
                                && hunks.is_empty()
                            {
                                first_focus_end = Some(cur_end.max(ln));
                            }
                        }
                        if preview_line.is_empty() && !text.trim().is_empty() {
                            preview_line = format!("+ {}", truncate_preview(&text));
                        }
                        DiffLineKind::Added
                    }
                    ChangeTag::Delete => {
                        lines_removed += 1;
                        if first_focus_start.is_none()
                            && let Some(ln) = old_ln
                        {
                            first_focus_start = Some(ln);
                            first_focus_end = Some(ln);
                        }
                        if preview_line.is_empty() && !text.trim().is_empty() {
                            preview_line = format!("- {}", truncate_preview(&text));
                        }
                        DiffLineKind::Removed
                    }
                };

                if emitted_lines < MAX_EMITTED_DIFF_LINES {
                    hunk_lines.push(DiffLine {
                        kind,
                        old_line_no: old_ln,
                        new_line_no: new_ln,
                        text,
                    });
                    emitted_lines += 1;
                } else {
                    truncated = true;
                }
            }
        }

        if !hunk_lines.is_empty() {
            hunks.push(DiffHunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines: hunk_lines,
            });
        }
    }

    let focus_start_line = first_focus_start.unwrap_or(1).max(1);
    let focus_end_line = first_focus_end
        .unwrap_or(focus_start_line)
        .max(focus_start_line);

    LineDiffResult {
        hunks,
        focus_start_line,
        focus_end_line,
        lines_added,
        lines_removed,
        preview_line,
        truncated,
    }
}

fn truncate_preview(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= 120 {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(117).collect();
        s.push_str("...");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_exact_focus_lines_and_counts() {
        let before = "line 1\nline 2\nline 3\nline 4\nline 5\n";
        let after = "line 1\nline 2\nline 3 modified\nline 3b added\nline 4\nline 5\n";
        let res = compute_line_diff(before, after, 2);
        assert_eq!(res.lines_added, 2);
        assert_eq!(res.lines_removed, 1);
        assert_eq!(res.focus_start_line, 3);
        assert_eq!(res.focus_end_line, 4);
        assert_eq!(res.hunks.len(), 1);
        assert!(!res.truncated);
    }

    #[test]
    fn handles_pure_file_creation_and_deletion() {
        let created = compute_line_diff("", "alpha\nbeta\ngamma\n", 3);
        assert_eq!(created.lines_added, 3);
        assert_eq!(created.lines_removed, 0);
        assert_eq!(created.focus_start_line, 1);
        assert_eq!(created.focus_end_line, 3);

        let deleted = compute_line_diff("alpha\nbeta\n", "", 3);
        assert_eq!(deleted.lines_added, 0);
        assert_eq!(deleted.lines_removed, 2);
        assert_eq!(deleted.focus_start_line, 1);
    }
}
