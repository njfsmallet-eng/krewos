//! Pure-Rust structured diff engine for KrewOS workspace edit cards and the full-screen diff modal.
//!
//! Computes Myers O(ND) minimal line diffs, collapses unchanged regions into expandable gaps with
//! 3-line hunk context, highlights intraline word/token edits on modified line pairs, and builds
//! row-aligned split view records.

use serde::Serialize;

/// Context lines retained around each changed region in hunk mode.
pub const DEFAULT_CONTEXT_LINES: usize = 3;

/// Default inline SSR diff line budget before showing the "Open full diff" footer.
pub const INLINE_DIFF_MAX_LINES: usize = 18;

/// Maximum Myers edit distance before falling back to a bounded diff strategy.
const MAX_MYERS_D: usize = 1_000;

/// Maximum product of middle-slice lengths for exact LCS fallback.
const MAX_LCS_CELLS: usize = 250_000;

/// Maximum tokens per line for intraline word-level diffing.
const MAX_INTRALINE_TOKENS: usize = 256;

/// Maximum modified line pairs evaluated for intraline diffing per hunk.
const MAX_INTRALINE_PAIRS: usize = 64;

/// Maximum total unchanged gap lines embedded in the full-file modal payload.
const MAX_FULL_GAP_LINES: usize = 4_000;

/// High-level state of a structured diff snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    /// Normal textual modification with one or more hunks.
    #[default]
    Diff,
    /// Newly created file (all lines added).
    Created,
    /// File contents before and after are textually identical.
    NoChanges,
    /// Snapshot omitted because the file exceeded the 256 KiB cap or is non-UTF-8/binary.
    UnavailableOversizedOrBinary,
}

/// One visual pip in the 5-block GitHub-style proportional stat bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PipKind {
    Added,
    Removed,
    Neutral,
}

/// Kind of a single diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// A run of text within a diff line, optionally emphasized by intraline word diffing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffSpan {
    pub text: String,
    pub emphasized: bool,
}

/// One rendered line of a diff hunk or gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub spans: Vec<DiffSpan>,
}

/// One paired row in Split (side-by-side) view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SplitRow {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
}

/// A collapsed stretch of unchanged lines between (or before/after) hunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffGap {
    pub id: usize,
    pub hidden_count: usize,
    pub old_start: usize,
    pub new_start: usize,
    /// Full unchanged lines (populated for the modal; empty for inline SSR previews).
    pub lines: Vec<DiffLine>,
}

/// One contiguous diff hunk with unified lines and aligned split rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<DiffLine>,
    pub split_rows: Vec<SplitRow>,
}

/// Ordered section in a structured diff: either an unchanged gap or a diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DiffSection {
    Gap(DiffGap),
    Hunk(DiffHunk),
}

/// Complete structured diff ready for SSR rendering or JSON serialization.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct StructuredDiff {
    pub status: DiffStatus,
    pub sections: Vec<DiffSection>,
    pub total_diff_lines: usize,
    pub truncated_lines: usize,
}

/// Split a workspace-relative path into `(dimmed_dir_with_slash, emphasized_filename)`.
#[must_use]
pub fn split_display_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(idx) if idx + 1 < path.len() => (&path[..=idx], &path[idx + 1..]),
        _ => ("", path),
    }
}

/// Return the parent directory of a workspace-relative path (empty for root files).
#[must_use]
pub fn parent_workspace_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) => &path[..idx],
        None => "",
    }
}

/// Compute 5 proportional visual pips (`Added` / `Removed` / `Neutral`) like GitHub's diffstat bar.
#[must_use]
pub fn proportional_stat_pips(added: u32, removed: u32) -> [PipKind; 5] {
    let total = u64::from(added) + u64::from(removed);
    if total == 0 {
        return [PipKind::Neutral; 5];
    }
    let (add_pips, del_pips) = if added == 0 {
        (0usize, 5usize)
    } else if removed == 0 {
        (5usize, 0usize)
    } else {
        // Reserve at least 1 pip for each non-zero side so neither change direction vanishes.
        let mut a = ((u64::from(added) * 5 + total / 2) / total) as usize;
        a = a.clamp(1, 4);
        (a, 5 - a)
    };
    let mut pips = [PipKind::Neutral; 5];
    for pip in pips.iter_mut().take(add_pips) {
        *pip = PipKind::Added;
    }
    for pip in pips.iter_mut().skip(add_pips).take(del_pips) {
        *pip = PipKind::Removed;
    }
    pips
}

/// Compute an inline-bounded structured diff (gap payloads omitted to keep SSR stream lean).
#[must_use]
pub fn compute_inline_diff(
    before: Option<&str>,
    after: Option<&str>,
    existed_before: bool,
    max_lines: usize,
) -> StructuredDiff {
    compute_structured_diff_inner(before, after, existed_before, Some(max_lines), false)
}

/// Compute a full structured diff including expandable gap lines (for the full-screen modal and API).
#[must_use]
pub fn compute_full_diff(
    before: Option<&str>,
    after: Option<&str>,
    existed_before: bool,
) -> StructuredDiff {
    compute_structured_diff_inner(before, after, existed_before, None, true)
}

/// Format a real hunked unified text preview (for JSON list endpoints and plain-text tooling).
#[must_use]
pub fn format_unified_text(
    before: Option<&str>,
    after: Option<&str>,
    existed_before: bool,
    max_lines: usize,
) -> String {
    let diff = compute_inline_diff(before, after, existed_before, max_lines);
    match diff.status {
        DiffStatus::NoChanges | DiffStatus::UnavailableOversizedOrBinary => return String::new(),
        DiffStatus::Diff | DiffStatus::Created => {}
    }
    let mut out = Vec::new();
    for section in &diff.sections {
        if let DiffSection::Hunk(hunk) = section {
            if out.len() >= max_lines {
                out.push("…".to_string());
                return out.join("\n");
            }
            out.push(hunk.header.clone());
            for line in &hunk.lines {
                if out.len() >= max_lines {
                    out.push("…".to_string());
                    return out.join("\n");
                }
                let prefix = match line.kind {
                    DiffLineKind::Context => " ",
                    DiffLineKind::Added => "+",
                    DiffLineKind::Removed => "-",
                };
                let mut text = String::from(prefix);
                for span in &line.spans {
                    text.push_str(&span.text);
                }
                out.push(text);
            }
        }
    }
    if diff.truncated_lines > 0 {
        out.push(format!("… ({} more lines)", diff.truncated_lines));
    }
    out.join("\n")
}

/// Fallback converter from a plain unified diff string (`diff_preview`) when full snapshots are absent.
#[must_use]
pub fn parse_unified_fallback(diff_preview: &str, existed_before: bool) -> StructuredDiff {
    let trimmed = diff_preview.trim();
    if trimmed.is_empty() {
        return StructuredDiff {
            status: DiffStatus::UnavailableOversizedOrBinary,
            sections: Vec::new(),
            total_diff_lines: 0,
            truncated_lines: 0,
        };
    }

    let mut sections = Vec::new();
    let mut current_lines: Vec<DiffLine> = Vec::new();
    let mut current_header = String::from("@@ -1 +1 @@");
    let mut old_ln = 1usize;
    let mut new_ln = 1usize;
    let mut total_diff_lines = 0usize;

    let flush_hunk = |sections: &mut Vec<DiffSection>, header: &str, lines: &mut Vec<DiffLine>| {
        if lines.is_empty() {
            return;
        }
        let taken = std::mem::take(lines);
        let split_rows = build_split_rows(&taken);
        sections.push(DiffSection::Hunk(DiffHunk {
            header: header.to_string(),
            old_start: taken.iter().find_map(|l| l.old_line).unwrap_or(1),
            old_count: taken.iter().filter(|l| l.old_line.is_some()).count(),
            new_start: taken.iter().find_map(|l| l.new_line).unwrap_or(1),
            new_count: taken.iter().filter(|l| l.new_line.is_some()).count(),
            lines: taken,
            split_rows,
        }));
    };

    for raw in diff_preview.lines() {
        if raw.starts_with("@@") {
            flush_hunk(&mut sections, &current_header, &mut current_lines);
            current_header = raw.to_string();
            if let Some((o, n)) = parse_hunk_header_starts(raw) {
                old_ln = o;
                new_ln = n;
            }
            continue;
        }
        if raw == "…" || raw.starts_with("… ") {
            continue;
        }
        total_diff_lines += 1;
        if let Some(rest) = raw.strip_prefix("+ ").or_else(|| raw.strip_prefix('+')) {
            current_lines.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(new_ln),
                spans: vec![DiffSpan {
                    text: rest.to_string(),
                    emphasized: false,
                }],
            });
            new_ln += 1;
        } else if let Some(rest) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix('-')) {
            current_lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(old_ln),
                new_line: None,
                spans: vec![DiffSpan {
                    text: rest.to_string(),
                    emphasized: false,
                }],
            });
            old_ln += 1;
        } else {
            let rest = raw
                .strip_prefix("  ")
                .or_else(|| raw.strip_prefix(' '))
                .unwrap_or(raw);
            current_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(old_ln),
                new_line: Some(new_ln),
                spans: vec![DiffSpan {
                    text: rest.to_string(),
                    emphasized: false,
                }],
            });
            old_ln += 1;
            new_ln += 1;
        }
    }
    flush_hunk(&mut sections, &current_header, &mut current_lines);

    StructuredDiff {
        status: if existed_before {
            DiffStatus::Diff
        } else {
            DiffStatus::Created
        },
        sections,
        total_diff_lines,
        truncated_lines: 0,
    }
}

fn parse_hunk_header_starts(header: &str) -> Option<(usize, usize)> {
    let minus = header.find('-')?;
    let after_minus = &header[minus + 1..];
    let old_digits: String = after_minus
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let plus = after_minus.find('+')?;
    let after_plus = &after_minus[plus + 1..];
    let new_digits: String = after_plus
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    Some((old_digits.parse().ok()?, new_digits.parse().ok()?))
}

#[derive(Debug, Clone, Copy)]
enum RawOp<'a> {
    Equal {
        old_ln: usize,
        new_ln: usize,
        text: &'a str,
    },
    Delete {
        old_ln: usize,
        text: &'a str,
    },
    Insert {
        new_ln: usize,
        text: &'a str,
    },
}

fn compute_structured_diff_inner(
    before: Option<&str>,
    after: Option<&str>,
    existed_before: bool,
    max_lines: Option<usize>,
    include_gap_lines: bool,
) -> StructuredDiff {
    // Missing snapshots (oversized > 256 KiB or non-UTF-8/binary).
    if existed_before && (before.is_none() || after.is_none()) {
        return StructuredDiff {
            status: DiffStatus::UnavailableOversizedOrBinary,
            sections: Vec::new(),
            total_diff_lines: 0,
            truncated_lines: 0,
        };
    }
    if !existed_before && after.is_none() {
        return StructuredDiff {
            status: DiffStatus::UnavailableOversizedOrBinary,
            sections: Vec::new(),
            total_diff_lines: 0,
            truncated_lines: 0,
        };
    }

    let b_text = if existed_before {
        before.unwrap_or("")
    } else {
        ""
    };
    let a_text = after.unwrap_or("");

    if existed_before && b_text == a_text {
        return StructuredDiff {
            status: DiffStatus::NoChanges,
            sections: Vec::new(),
            total_diff_lines: 0,
            truncated_lines: 0,
        };
    }

    let b_lines: Vec<&str> = split_lines_clean(b_text);
    let a_lines: Vec<&str> = split_lines_clean(a_text);

    if !existed_before {
        let total = a_lines.len();
        let limit = max_lines.unwrap_or(total).min(total);
        let lines: Vec<DiffLine> = a_lines
            .iter()
            .take(limit)
            .enumerate()
            .map(|(i, &text)| DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(i + 1),
                spans: vec![DiffSpan {
                    text: text.to_string(),
                    emphasized: false,
                }],
            })
            .collect();
        let split_rows = if include_gap_lines {
            build_split_rows(&lines)
        } else {
            Vec::new()
        };
        let sections = if lines.is_empty() {
            Vec::new()
        } else {
            vec![DiffSection::Hunk(DiffHunk {
                header: format!("@@ -0,0 +1,{total} @@"),
                old_start: 0,
                old_count: 0,
                new_start: 1,
                new_count: total,
                lines,
                split_rows,
            })]
        };
        return StructuredDiff {
            status: DiffStatus::Created,
            sections,
            total_diff_lines: total,
            truncated_lines: total.saturating_sub(limit),
        };
    }

    let ops = diff_lines_ops(&b_lines, &a_lines);
    let has_any_change = ops.iter().any(|op| !matches!(op, RawOp::Equal { .. }));
    if !has_any_change {
        return StructuredDiff {
            status: DiffStatus::NoChanges,
            sections: Vec::new(),
            total_diff_lines: 0,
            truncated_lines: 0,
        };
    }

    // Identify changed op indices and expand each by DEFAULT_CONTEXT_LINES.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        if !matches!(op, RawOp::Equal { .. }) {
            let start = idx.saturating_sub(DEFAULT_CONTEXT_LINES);
            let end = (idx + DEFAULT_CONTEXT_LINES + 1).min(ops.len());
            if let Some(last) = ranges.last_mut()
                // Merge overlapping hunks or gaps of <= 2 unchanged lines (separator costs more space).
                && start <= last.1 + 2
            {
                last.1 = last.1.max(end);
            } else {
                ranges.push((start, end));
            }
        }
    }

    let total_diff_lines: usize = ranges.iter().map(|(s, e)| e - s).sum();
    let mut sections: Vec<DiffSection> = Vec::new();
    let mut emitted_diff_lines = 0usize;
    let mut emitted_gap_lines = 0usize;
    let mut gap_id = 0usize;
    let mut cursor = 0usize;
    let mut hit_limit = false;

    for (hunk_start, hunk_end) in ranges {
        if hunk_start > cursor {
            let gap_slice = &ops[cursor..hunk_start];
            let gap = build_gap(
                gap_id,
                gap_slice,
                include_gap_lines && !hit_limit,
                &mut emitted_gap_lines,
            );
            gap_id += 1;
            sections.push(DiffSection::Gap(gap));
        }

        let hunk_slice = &ops[hunk_start..hunk_end];
        let remaining = max_lines.map(|lim| lim.saturating_sub(emitted_diff_lines));
        if remaining == Some(0) {
            hit_limit = true;
            cursor = hunk_end;
            break;
        }
        let full_hunk_lines = build_hunk_lines_with_intraline(hunk_slice);
        let (old_start, old_count, new_start, new_count) = hunk_bounds(hunk_slice);
        let header = format_hunk_header(old_start, old_count, new_start, new_count);

        let lines = match remaining {
            Some(rem) if full_hunk_lines.len() > rem => {
                hit_limit = true;
                truncate_hunk_balanced(full_hunk_lines, rem)
            }
            _ => full_hunk_lines,
        };
        emitted_diff_lines += lines.len();
        let split_rows = if include_gap_lines {
            build_split_rows(&lines)
        } else {
            Vec::new()
        };
        sections.push(DiffSection::Hunk(DiffHunk {
            header,
            old_start,
            old_count,
            new_start,
            new_count,
            lines,
            split_rows,
        }));
        cursor = hunk_end;
        if hit_limit {
            break;
        }
    }

    if !hit_limit && cursor < ops.len() {
        let gap = build_gap(
            gap_id,
            &ops[cursor..],
            include_gap_lines,
            &mut emitted_gap_lines,
        );
        sections.push(DiffSection::Gap(gap));
    }

    StructuredDiff {
        status: DiffStatus::Diff,
        sections,
        total_diff_lines,
        truncated_lines: total_diff_lines.saturating_sub(emitted_diff_lines),
    }
}

fn split_lines_clean(text: &str) -> Vec<&str> {
    text.lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn build_gap(
    id: usize,
    ops: &[RawOp<'_>],
    include_lines: bool,
    emitted_gap_lines: &mut usize,
) -> DiffGap {
    let hidden_count = ops.len();
    let (old_start, new_start) = ops.first().map_or((1, 1), |op| match *op {
        RawOp::Equal { old_ln, new_ln, .. } => (old_ln, new_ln),
        RawOp::Delete { old_ln, .. } => (old_ln, 1),
        RawOp::Insert { new_ln, .. } => (1, new_ln),
    });
    let lines = if include_lines && *emitted_gap_lines + hidden_count <= MAX_FULL_GAP_LINES {
        *emitted_gap_lines += hidden_count;
        ops.iter()
            .filter_map(|op| match *op {
                RawOp::Equal {
                    old_ln,
                    new_ln,
                    text,
                } => Some(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    spans: vec![DiffSpan {
                        text: text.to_string(),
                        emphasized: false,
                    }],
                }),
                RawOp::Delete { .. } | RawOp::Insert { .. } => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    DiffGap {
        id,
        hidden_count,
        old_start,
        new_start,
        lines,
    }
}

fn hunk_bounds(ops: &[RawOp<'_>]) -> (usize, usize, usize, usize) {
    let mut old_start: Option<usize> = None;
    let mut new_start: Option<usize> = None;
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for op in ops {
        match *op {
            RawOp::Equal { old_ln, new_ln, .. } => {
                if old_start.is_none() {
                    old_start = Some(old_ln);
                }
                if new_start.is_none() {
                    new_start = Some(new_ln);
                }
                old_count += 1;
                new_count += 1;
            }
            RawOp::Delete { old_ln, .. } => {
                if old_start.is_none() {
                    old_start = Some(old_ln);
                }
                old_count += 1;
            }
            RawOp::Insert { new_ln, .. } => {
                if new_start.is_none() {
                    new_start = Some(new_ln);
                }
                new_count += 1;
            }
        }
    }
    (
        old_start.unwrap_or(0),
        old_count,
        new_start.unwrap_or(0),
        new_count,
    )
}

fn format_hunk_header(
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
) -> String {
    format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@")
}

/// Truncate an oversized hunk to `budget` lines while ensuring a large pure-deletion prefix never
/// crowds out the replacement additions that follow it in the same hunk.
fn truncate_hunk_balanced(lines: Vec<DiffLine>, budget: usize) -> Vec<DiffLine> {
    if lines.len() <= budget || budget == 0 {
        return lines.into_iter().take(budget).collect();
    }
    let has_add_in_prefix = lines
        .iter()
        .take(budget)
        .any(|l| l.kind == DiffLineKind::Added);
    let first_add_idx = lines.iter().position(|l| l.kind == DiffLineKind::Added);
    if !has_add_in_prefix
        && let Some(add_start) = first_add_idx
        && budget >= 4
    {
        let head_budget = budget / 2;
        let tail_budget = budget - head_budget;
        let mut out = Vec::with_capacity(budget);
        out.extend(lines.iter().take(head_budget).cloned());
        out.extend(lines.iter().skip(add_start).take(tail_budget).cloned());
        return out;
    }
    lines.into_iter().take(budget).collect()
}

/// Convert raw ops within one hunk into [`DiffLine`]s, adding intraline word-diff spans on paired
/// `Delete` / `Insert` runs.
fn build_hunk_lines_with_intraline(ops: &[RawOp<'_>]) -> Vec<DiffLine> {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0usize;
    while i < ops.len() {
        match ops[i] {
            RawOp::Equal {
                old_ln,
                new_ln,
                text,
            } => {
                out.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    spans: vec![DiffSpan {
                        text: text.to_string(),
                        emphasized: false,
                    }],
                });
                i += 1;
            }
            RawOp::Delete { .. } | RawOp::Insert { .. } => {
                let mut dels: Vec<(usize, &str)> = Vec::new();
                let mut adds: Vec<(usize, &str)> = Vec::new();
                while i < ops.len() {
                    match ops[i] {
                        RawOp::Delete { old_ln, text } => {
                            dels.push((old_ln, text));
                            i += 1;
                        }
                        RawOp::Insert { new_ln, text } => {
                            adds.push((new_ln, text));
                            i += 1;
                        }
                        RawOp::Equal { .. } => break,
                    }
                }
                let pair_count = dels.len().min(adds.len()).min(MAX_INTRALINE_PAIRS);
                let mut del_spans: Vec<Vec<DiffSpan>> = dels
                    .iter()
                    .map(|(_, t)| {
                        vec![DiffSpan {
                            text: (*t).to_string(),
                            emphasized: false,
                        }]
                    })
                    .collect();
                let mut add_spans: Vec<Vec<DiffSpan>> = adds
                    .iter()
                    .map(|(_, t)| {
                        vec![DiffSpan {
                            text: (*t).to_string(),
                            emphasized: false,
                        }]
                    })
                    .collect();

                for p in 0..pair_count {
                    if let Some((d_sp, a_sp)) = compute_intraline_spans(dels[p].1, adds[p].1) {
                        del_spans[p] = d_sp;
                        add_spans[p] = a_sp;
                    }
                }

                for ((old_ln, _), spans) in dels.into_iter().zip(del_spans) {
                    out.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(old_ln),
                        new_line: None,
                        spans,
                    });
                }
                for ((new_ln, _), spans) in adds.into_iter().zip(add_spans) {
                    out.push(DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(new_ln),
                        spans,
                    });
                }
            }
        }
    }
    out
}

/// Pair consecutive Removed + Added runs into horizontal split rows.
fn build_split_rows(lines: &[DiffLine]) -> Vec<SplitRow> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::Context => {
                rows.push(SplitRow {
                    left: Some(lines[i].clone()),
                    right: Some(lines[i].clone()),
                });
                i += 1;
            }
            DiffLineKind::Removed | DiffLineKind::Added => {
                let mut dels = Vec::new();
                let mut adds = Vec::new();
                while i < lines.len() && lines[i].kind != DiffLineKind::Context {
                    match lines[i].kind {
                        DiffLineKind::Removed => dels.push(lines[i].clone()),
                        DiffLineKind::Added => adds.push(lines[i].clone()),
                        DiffLineKind::Context => {}
                    }
                    i += 1;
                }
                let max_len = dels.len().max(adds.len());
                for k in 0..max_len {
                    rows.push(SplitRow {
                        left: dels.get(k).cloned(),
                        right: adds.get(k).cloned(),
                    });
                }
            }
        }
    }
    rows
}

/// Myers O(ND) exact line diff with common prefix/suffix trimming and bounded fallbacks.
fn diff_lines_ops<'a>(before: &[&'a str], after: &[&'a str]) -> Vec<RawOp<'a>> {
    let mut prefix = 0usize;
    while prefix < before.len() && prefix < after.len() && before[prefix] == after[prefix] {
        prefix += 1;
    }
    let mut b_end = before.len();
    let mut a_end = after.len();
    while b_end > prefix && a_end > prefix && before[b_end - 1] == after[a_end - 1] {
        b_end -= 1;
        a_end -= 1;
    }

    let mut ops = Vec::with_capacity(before.len().max(after.len()));
    for (idx, &text) in before.iter().take(prefix).enumerate() {
        ops.push(RawOp::Equal {
            old_ln: idx + 1,
            new_ln: idx + 1,
            text,
        });
    }

    let b_mid = &before[prefix..b_end];
    let a_mid = &after[prefix..a_end];
    if !b_mid.is_empty() || !a_mid.is_empty() {
        let mid_ops = if b_mid.is_empty() {
            a_mid
                .iter()
                .enumerate()
                .map(|(j, &text)| RawOp::Insert {
                    new_ln: prefix + j + 1,
                    text,
                })
                .collect()
        } else if a_mid.is_empty() {
            b_mid
                .iter()
                .enumerate()
                .map(|(i, &text)| RawOp::Delete {
                    old_ln: prefix + i + 1,
                    text,
                })
                .collect()
        } else if let Some(myers) = myers_diff_middle(b_mid, a_mid, prefix, prefix) {
            myers
        } else if b_mid.len().saturating_mul(a_mid.len()) <= MAX_LCS_CELLS {
            lcs_diff_middle(b_mid, a_mid, prefix, prefix)
        } else {
            // Bounded fallback for massive completely-rewritten files.
            let mut fallback = Vec::with_capacity(b_mid.len() + a_mid.len());
            for (i, &text) in b_mid.iter().enumerate() {
                fallback.push(RawOp::Delete {
                    old_ln: prefix + i + 1,
                    text,
                });
            }
            for (j, &text) in a_mid.iter().enumerate() {
                fallback.push(RawOp::Insert {
                    new_ln: prefix + j + 1,
                    text,
                });
            }
            fallback
        };
        ops.extend(mid_ops);
    }

    let suffix_len = before.len() - b_end;
    for s in 0..suffix_len {
        let b_idx = b_end + s;
        let a_idx = a_end + s;
        ops.push(RawOp::Equal {
            old_ln: b_idx + 1,
            new_ln: a_idx + 1,
            text: before[b_idx],
        });
    }

    ops
}

fn myers_diff_middle<'a>(
    a: &[&'a str],
    b: &[&'a str],
    old_offset: usize,
    new_offset: usize,
) -> Option<Vec<RawOp<'a>>> {
    let n = a.len();
    let m = b.len();
    let max_d = (n + m).min(MAX_MYERS_D);
    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();

    let mut found_d: Option<usize> = None;
    'outer: for d in 0..=max_d {
        // Store compact slice of v for diagonals -d..=d.
        let lo = (offset - d as isize) as usize;
        let hi = (offset + d as isize) as usize;
        trace.push(v[lo..=hi].to_vec());

        let d_isize = d as isize;
        let mut k = -d_isize;
        while k <= d_isize {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_isize || (k != d_isize && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let final_d = found_d?;
    let mut rev_ops: Vec<RawOp<'a>> = Vec::with_capacity(n + m);
    let mut x = n;
    let mut y = m;

    for d in (1..=final_d).rev() {
        let prev_v = trace.get(d)?;
        let d_isize = d as isize;
        let k = x as isize - y as isize;
        let prev_k = if k == -d_isize
            || (k != d_isize
                && prev_v[(k - 1 + d_isize) as usize] < prev_v[(k + 1 + d_isize) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + d_isize) as usize];
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            rev_ops.push(RawOp::Equal {
                old_ln: old_offset + x + 1,
                new_ln: new_offset + y + 1,
                text: a[x],
            });
        }

        if x == prev_x {
            y -= 1;
            rev_ops.push(RawOp::Insert {
                new_ln: new_offset + y + 1,
                text: b[y],
            });
        } else {
            x -= 1;
            rev_ops.push(RawOp::Delete {
                old_ln: old_offset + x + 1,
                text: a[x],
            });
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        rev_ops.push(RawOp::Equal {
            old_ln: old_offset + x + 1,
            new_ln: new_offset + y + 1,
            text: a[x],
        });
    }

    rev_ops.reverse();
    Some(rev_ops)
}

fn lcs_diff_middle<'a>(
    a: &[&'a str],
    b: &[&'a str],
    old_offset: usize,
    new_offset: usize,
) -> Vec<RawOp<'a>> {
    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + j + 1] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(RawOp::Equal {
                old_ln: old_offset + i + 1,
                new_ln: new_offset + j + 1,
                text: a[i],
            });
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
            ops.push(RawOp::Delete {
                old_ln: old_offset + i + 1,
                text: a[i],
            });
            i += 1;
        } else {
            ops.push(RawOp::Insert {
                new_ln: new_offset + j + 1,
                text: b[j],
            });
            j += 1;
        }
    }
    while i < n {
        ops.push(RawOp::Delete {
            old_ln: old_offset + i + 1,
            text: a[i],
        });
        i += 1;
    }
    while j < m {
        ops.push(RawOp::Insert {
            new_ln: new_offset + j + 1,
            text: b[j],
        });
        j += 1;
    }
    ops
}

/// Tokenize a line into words, whitespace runs, and single punctuation characters for crisp
/// intraline diff highlights.
fn tokenize_intraline(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = match s[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            i += ch.len_utf8();
            while let Some(next) = s[i..].chars().next() {
                if next.is_alphanumeric() || next == '_' {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(&s[start..i]);
        } else if ch.is_whitespace() {
            let start = i;
            i += ch.len_utf8();
            while let Some(next) = s[i..].chars().next() {
                if next.is_whitespace() {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(&s[start..i]);
        } else {
            let end = i + ch.len_utf8();
            tokens.push(&s[i..end]);
            i = end;
        }
    }
    tokens
}

/// Compute intraline emphasized spans for a modified `(before_line, after_line)` pair.
/// Returns `None` if the two lines are too dissimilar (< 35% shared chars) or too long.
fn compute_intraline_spans(before: &str, after: &str) -> Option<(Vec<DiffSpan>, Vec<DiffSpan>)> {
    if before.is_empty() || after.is_empty() || before == after {
        return None;
    }
    let a = tokenize_intraline(before);
    let b = tokenize_intraline(after);
    if a.len() > MAX_INTRALINE_TOKENS || b.len() > MAX_INTRALINE_TOKENS {
        return None;
    }

    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u16; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + j + 1].saturating_add(1)
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
            };
        }
    }

    let mut del_raw: Vec<(&str, bool)> = Vec::with_capacity(n);
    let mut add_raw: Vec<(&str, bool)> = Vec::with_capacity(m);
    let mut shared_chars = 0usize;
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            shared_chars += a[i].chars().count();
            del_raw.push((a[i], false));
            add_raw.push((b[j], false));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
            del_raw.push((a[i], true));
            i += 1;
        } else {
            add_raw.push((b[j], true));
            j += 1;
        }
    }
    while i < n {
        del_raw.push((a[i], true));
        i += 1;
    }
    while j < m {
        add_raw.push((b[j], true));
        j += 1;
    }

    let max_chars = before.chars().count().max(after.chars().count());
    if max_chars == 0 || shared_chars * 100 < max_chars * 35 {
        return None;
    }

    Some((coalesce_spans(del_raw), coalesce_spans(add_raw)))
}

fn coalesce_spans(raw: Vec<(&str, bool)>) -> Vec<DiffSpan> {
    let mut out: Vec<DiffSpan> = Vec::new();
    for (text, emphasized) in raw {
        if let Some(last) = out.last_mut()
            && last.emphasized == emphasized
        {
            last.text.push_str(text);
        } else {
            out.push(DiffSpan {
                text: text.to_string(),
                emphasized,
            });
        }
    }
    out
}
