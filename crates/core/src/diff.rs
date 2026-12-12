//! Turning a unified diff into rows a split review pane can paint.
//!
//! The review view shows the two copies of one file side by side, so it needs
//! the two sides on the same row grid: a row is either a line both copies have,
//! a line only one of them has, or a run of unchanged lines the diff left out.
//! `aligned` expands that into one row per PAINTED line, and a side that has no
//! line at this point of the comparison gets a void — which is what lets a
//! changed line keep facing the line it changed into after earlier hunks moved
//! the numbering. Computing this here (rather than in the panel) keeps the
//! alignment a piece of testable logic with no git and no egui in it.
//!
//! Only git's own diff is parsed — this crate never invents a diff algorithm,
//! because a review tool that disagrees with `git diff` about what changed is
//! worse than one that shows the hunks as git wrote them.

/// One row of the split view. Line numbers are 0-based indexes into the old
/// (`left`) and new (`right`) copy of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The same text on both sides. The two numbers differ whenever an earlier
    /// hunk inserted or removed lines.
    Context { left: usize, right: usize },
    /// A line replaced: the block had a line on each side, so they are shown
    /// facing each other instead of stacked (red left, green right).
    Changed { left: usize, right: usize },
    /// Only in the old copy (red, right cell empty).
    Removed { left: usize },
    /// Only in the new copy (green, left cell empty).
    Added { right: usize },
    /// Unchanged lines the diff omitted: both sides jump by this many.
    Gap { lines: usize },
}

/// Rows for a file that exists on one side only — the case `git diff` reports
/// with `new file mode` / `deleted file mode`, and the case an untracked file
/// has when the review compares against a revision.
pub fn rows_of_one_sided(lines: usize, added: bool) -> Vec<Row> {
    if added {
        (0..lines).map(|right| Row::Added { right }).collect()
    } else {
        (0..lines).map(|left| Row::Removed { left }).collect()
    }
}

/// Parse one file's unified diff into split-view rows.
///
/// Everything before the first `@@` is header (`diff --git`, `index`, `---`,
/// `+++`, mode lines) and is skipped; a second `diff --git` ends the input, so
/// passing a whole-repo diff does not silently merge two files. Within a hunk a
/// run of `-` followed by a run of `+` is paired row by row: that is what makes
/// a modified line read as one red-against-green row rather than two rows.
pub fn rows_from_unified(diff: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    // Next line's index in each copy; None until the first hunk header.
    let (mut left, mut right) = (None, None);
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            if in_hunk {
                break;
            }
            continue;
        }
        if let Some(h) = line.strip_prefix("@@ ") {
            // "-a,b +c,d" is what anchors both counters; whatever follows the
            // closing @@ is the hunk's context label, not data.
            let Some(range) = h.split_once("@@").map(|(r, _)| r) else {
                continue;
            };
            let Some((l, r)) = parse_hunk_range(range) else {
                continue;
            };
            // A jump past the previous hunk means unchanged lines git left out;
            // the panel shows them as a gap so the visible line numbers cannot
            // look like a mistake.
            let jumped = match (left, right) {
                (Some(pl), Some(pr)) if l > pl && r > pr => Some((l - pl).min(r - pr)),
                _ => None,
            };
            if let Some(lines) = jumped.filter(|n| *n > 0) {
                rows.push(Row::Gap { lines });
            }
            left = Some(l);
            right = Some(r);
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        match line.as_bytes().first() {
            // "\ No newline at end of file" and anything else not a body line.
            Some(b' ') | Some(b'\t') => {
                rows.push(Row::Context {
                    left: next(&mut left),
                    right: next(&mut right),
                });
            }
            Some(b'-') => rows.push(Row::Removed {
                left: next(&mut left),
            }),
            Some(b'+') => rows.push(Row::Added {
                right: next(&mut right),
            }),
            _ => {}
        }
    }
    pair_changes(&mut rows);
    rows
}

/// Fold each `-…- +…+` block into `Changed` rows where both sides have a line.
fn pair_changes(rows: &mut Vec<Row>) {
    let mut out: Vec<Row> = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        match rows[i] {
            Row::Removed { .. } => {
                let mut removed = Vec::new();
                while i < rows.len() {
                    if let Row::Removed { left } = rows[i] {
                        removed.push(left);
                        i += 1;
                    } else {
                        break;
                    }
                }
                let mut added = Vec::new();
                while i < rows.len() {
                    if let Row::Added { right } = rows[i] {
                        added.push(right);
                        i += 1;
                    } else {
                        break;
                    }
                }
                for n in 0..removed.len().max(added.len()) {
                    match (removed.get(n), added.get(n)) {
                        (Some(&l), Some(&r)) => out.push(Row::Changed { left: l, right: r }),
                        (Some(&l), None) => out.push(Row::Removed { left: l }),
                        (None, Some(&r)) => out.push(Row::Added { right: r }),
                        (None, None) => {}
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    *rows = out;
}

fn next(counter: &mut Option<usize>) -> usize {
    let v = counter.unwrap_or(0);
    *counter = Some(v + 1);
    v
}

/// One painted line of the split view: which line of each copy sits here, or
/// nothing on the side that has no line at this point of the comparison.
///
/// `Row` is what git's diff says; `aligned` expands it into EVERY line of both
/// copies in order, so a changed line faces the line it changed into even after
/// an earlier hunk moved the numbering. Where one copy has more lines than the
/// other at some point — an insertion, a deletion — the shorter side gets a row
/// with `None`: a void band. The voids are not padding to hide, they are what
/// keeps the rows below still facing each other; without them a pane can only
/// align bare line numbers, which is not a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlignedRow {
    pub left: Option<usize>,
    pub right: Option<usize>,
    /// Tint this row: git wrote it as a change. A void band is not tinted.
    pub changed: bool,
}

/// Expand the diff's rows into one aligned row per painted line, covering both
/// copies end to end (`left_lines`, `right_lines` — the real line counts, which
/// the diff alone does not know because it omits unchanged text).
pub fn aligned(rows: &[Row], left_lines: usize, right_lines: usize) -> Vec<AlignedRow> {
    let mut out = Vec::with_capacity(left_lines.max(right_lines) + rows.len());
    // The next unpainted line of each copy. `fill` brings both up to wherever the
    // diff says the next event is, so lines git never printed are still painted.
    let (mut l, mut r) = (0usize, 0usize);
    for row in rows {
        match *row {
            // Lines git left out: identical text, so they pair up line for line.
            Row::Gap { lines } => {
                fill(&mut out, l, r, l + lines, r + lines);
                (l, r) = (l + lines, r + lines);
            }
            // The row's own numbers are the authority on where the counters go:
            // `fill` only paints what comes before them.
            Row::Context { left, right } => {
                fill(&mut out, l, r, left, right);
                out.push(AlignedRow {
                    left: Some(left),
                    right: Some(right),
                    changed: false,
                });
                (l, r) = (left + 1, right + 1);
            }
            Row::Changed { left, right } => {
                fill(&mut out, l, r, left, right);
                out.push(AlignedRow {
                    left: Some(left),
                    right: Some(right),
                    changed: true,
                });
                (l, r) = (left + 1, right + 1);
            }
            // git has no line to face these, so the other side stands still and
            // the row painted for it is a void on that side.
            Row::Removed { left } => {
                fill(&mut out, l, r, left, r);
                out.push(AlignedRow {
                    left: Some(left),
                    right: None,
                    changed: true,
                });
                l = left + 1;
            }
            Row::Added { right } => {
                fill(&mut out, l, r, l, right);
                out.push(AlignedRow {
                    left: None,
                    right: Some(right),
                    changed: true,
                });
                r = right + 1;
            }
        }
    }
    fill(&mut out, l, r, left_lines, right_lines);
    out
}

/// Paint the unchanged run each side has before its target index, pairing the
/// two sides line for line; whatever one side has past that point is a row with
/// the other side empty.
fn fill(out: &mut Vec<AlignedRow>, mut l: usize, mut r: usize, to_l: usize, to_r: usize) {
    let both = to_l.saturating_sub(l).min(to_r.saturating_sub(r));
    for _ in 0..both {
        out.push(AlignedRow {
            left: Some(l),
            right: Some(r),
            changed: false,
        });
        l += 1;
        r += 1;
    }
    while l < to_l {
        out.push(AlignedRow {
            left: Some(l),
            right: None,
            changed: false,
        });
        l += 1;
    }
    while r < to_r {
        out.push(AlignedRow {
            left: None,
            right: Some(r),
            changed: false,
        });
        r += 1;
    }
}

/// `-a,b` / `+c,d` → the 0-based line each side starts at. The count is not
/// needed: body lines drive the counters, the header only anchors them.
fn parse_hunk_range(range: &str) -> Option<(usize, usize)> {
    let mut sides = range.split_whitespace();
    let a = sides.next()?.trim_start_matches(['-', '+']);
    let b = sides.next()?.trim_start_matches(['-', '+']);
    let start = |s: &str| -> Option<usize> {
        let n: i64 = s.split(',').next()?.trim().parse().ok()?;
        // A hunk that starts at 0 means "before the first line" (a new file).
        Some(n.max(1) as usize - 1)
    };
    Some((start(a)?, start(b)?))
}

// ---------------------------------------------------------------------------
// Hunks, not files: what of the aligned grid is worth painting
// ---------------------------------------------------------------------------

/// Unchanged lines left visible on each side of a change when the view opens.
/// Five is what `git diff` itself prints, so the panel opens looking like the
/// patch its author wrote, and the file's other three thousand lines stay out of
/// the way until somebody asks for them.
pub const HUNK_CONTEXT: usize = 5;

/// Lines one click of "load more" reveals. Ten, as GitLab does it: enough to
/// see which function the change sits in, few enough that nobody regrets it.
pub const LOAD_STEP: usize = 10;

/// A run of aligned rows where at least one side changed (`end` exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
}

/// The changed runs of an aligned grid. A void counts as changed when git marked
/// it so — an insertion is a change even though half its rows are empty.
pub fn changed_blocks(rows: &[AlignedRow]) -> Vec<Block> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, row) in rows.iter().enumerate() {
        match (row.changed, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push(Block { start: s, end: i });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(Block {
            start: s,
            end: rows.len(),
        });
    }
    out
}

/// A stretch of the grid: painted, or hidden behind a fold the reader can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    /// Rows `start..end` to paint.
    Rows { start: usize, end: usize },
    /// Rows `start..end` of unchanged text, left out until asked for.
    Fold { start: usize, end: usize },
}

/// What to paint: every changed run plus [`HUNK_CONTEXT`] lines around it, and a
/// [`Band::Fold`] wherever that leaves unchanged text out.
///
/// `extra` is what the reader has opened since — the ranges a "load 10 lines
/// above/below" click revealed — merged into the same visible set, so clicking
/// again grows the hunk instead of leaving a stray fragment of lines.
pub fn bands(rows: &[AlignedRow], extra: &[(usize, usize)]) -> Vec<Band> {
    let total = rows.len();
    // Every line the reader is shown, from two sorts of reason: a change wants
    // its surroundings, and a click wants the stretch it asked for.
    let mut want: Vec<(usize, usize)> = changed_blocks(rows)
        .into_iter()
        .map(|b| {
            (
                b.start.saturating_sub(HUNK_CONTEXT),
                (b.end + HUNK_CONTEXT).min(total),
            )
        })
        .collect();
    want.extend(extra.iter().map(|&(s, e)| (s.min(total), e.min(total))));
    // One ascending pass, whatever order the clicks came in: `merge_range` joins
    // a range only with the one before it.
    want.sort_unstable();
    let mut keep: Vec<(usize, usize)> = Vec::new();
    for (start, end) in want {
        merge_range(&mut keep, start, end);
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    for (start, end) in keep {
        if start > at {
            out.push(Band::Fold {
                start: at,
                end: start,
            });
        }
        out.push(Band::Rows { start, end });
        at = end;
    }
    if at < total {
        out.push(Band::Fold {
            start: at,
            end: total,
        });
    }
    out
}

/// The lines one click reveals at the TOP of a fold — the ones just below
/// whatever is painted above it. Its twin, [`reveal_bottom`], opens the fold at
/// its lower edge instead. A fold shorter than the step is opened whole.
pub fn reveal_top(fold: (usize, usize)) -> (usize, usize) {
    (fold.0, (fold.0 + LOAD_STEP).min(fold.1))
}

pub fn reveal_bottom(fold: (usize, usize)) -> (usize, usize) {
    (fold.1.saturating_sub(LOAD_STEP), fold.1)
}

/// Record that the reader revealed `start..end`, keeping the set ascending and
/// non-overlapping — `bands` merges on the assumption that it stays that way, and
/// clicks arrive in whatever order the reader felt like pressing them.
pub fn open_range(open: &mut Vec<(usize, usize)>, range: (usize, usize)) {
    if range.0 >= range.1 {
        return;
    }
    open.push(range);
    open.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(open.len());
    for (start, end) in open.drain(..) {
        merge_range(&mut merged, start, end);
    }
    *open = merged;
}

/// Add `start..end` to a set of ascending, non-overlapping ranges, joining with
/// the range before it whenever they touch: repeated clicks then extend one
/// visible hunk instead of leaving it in splinters.
fn merge_range(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    match ranges.last_mut() {
        Some(last) if start <= last.1 => last.1 = last.1.max(end),
        _ => ranges.push((start, end)),
    }
}

#[cfg(test)]
mod tests;
