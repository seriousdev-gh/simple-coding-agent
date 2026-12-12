use super::*;

#[test]
fn a_modified_line_becomes_one_facing_row() {
    let diff = "\
diff --git a/f.txt b/f.txt
index 1234567..89abcde 100644
--- a/f.txt
+++ b/f.txt
@@ -1,4 +1,4 @@
 one
-two
+TWO
 three
 four
";
    let rows = rows_from_unified(diff);
    assert_eq!(
        rows,
        vec![
            Row::Context { left: 0, right: 0 },
            Row::Changed { left: 1, right: 1 },
            Row::Context { left: 2, right: 2 },
            Row::Context { left: 3, right: 3 },
        ]
    );
}

#[test]
fn unequal_blocks_keep_the_extra_lines_one_sided() {
    let diff = "\
@@ -1,3 +1,4 @@
 a
-b
-B2
+B
 c
";
    let rows = rows_from_unified(diff);
    assert_eq!(
        rows,
        vec![
            Row::Context { left: 0, right: 0 },
            Row::Changed { left: 1, right: 1 },
            Row::Removed { left: 2 },
            Row::Context { left: 3, right: 2 },
        ]
    );
}

#[test]
fn insertions_and_deletions_do_not_desynchronize_the_two_sides() {
    // Two hunks after a net +2/-1: the second hunk's numbers differ per side.
    let diff = "\
@@ -1,1 +1,3 @@
 a
+b
+c
@@ -10,1 +12,1 @@
-old
+new
";
    let rows = rows_from_unified(diff);
    assert_eq!(rows[0], Row::Context { left: 0, right: 0 });
    assert_eq!(rows[1], Row::Added { right: 1 });
    assert_eq!(rows[2], Row::Added { right: 2 });
    // The 8 unchanged lines between the hunks are reported, not hidden:
    // without them the jump 0 → 9 would look like a broken row.
    assert_eq!(rows[3], Row::Gap { lines: 8 });
    assert_eq!(rows[4], Row::Changed { left: 9, right: 11 });
}

#[test]
fn a_new_file_and_a_second_file_header_are_handled() {
    let new_file = "\
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+hello
+world
";
    assert_eq!(
        rows_from_unified(new_file),
        vec![Row::Added { right: 0 }, Row::Added { right: 1 }]
    );
    // A whole-repo diff stops at the next file rather than merging it in.
    let two = format!("{new_file}diff --git a/x b/x\n@@ -1,1 +1,1 @@\n-a\n+b\n");
    assert_eq!(
        rows_from_unified(&two),
        vec![Row::Added { right: 0 }, Row::Added { right: 1 }]
    );
}

#[test]
fn header_noise_and_missing_newline_do_not_become_rows() {
    let diff = "\
diff --git a/f b/f
index 1..2
--- a/f
+++ b/f
@@ -1,1 +1,1 @@
-a
\\ No newline at end of file
+b
\\ No newline at end of file
";
    assert_eq!(
        rows_from_unified(diff),
        vec![Row::Changed { left: 0, right: 0 }]
    );
}

#[test]
fn one_sided_files_are_all_additions_or_all_removals() {
    assert_eq!(
        rows_of_one_sided(2, true),
        vec![Row::Added { right: 0 }, Row::Added { right: 1 }]
    );
    assert_eq!(rows_of_one_sided(1, false), vec![Row::Removed { left: 0 }]);
    assert!(rows_of_one_sided(0, true).is_empty());
}

/// The case worth arguing about: one left line against three right ones, AND a
/// second change further down. The voids under the expansion are what let the
/// lower change still face itself instead of sliding out of step.
#[test]
fn an_expansion_gets_voids_and_the_change_below_still_faces_itself() {
    let diff = "\
@@ -1,5 +1,7 @@
-one
+ONE
+alpha
+beta
 two
 three
-four
+FOUR
 five
";
    let (left_lines, right_lines) = (5, 7);
    let rows = aligned(&rows_from_unified(diff), left_lines, right_lines);
    assert_eq!(
        rows,
        vec![
            AlignedRow {
                left: Some(0),
                right: Some(0),
                changed: true
            },
            AlignedRow {
                left: None,
                right: Some(1),
                changed: true
            },
            AlignedRow {
                left: None,
                right: Some(2),
                changed: true
            },
            AlignedRow {
                left: Some(1),
                right: Some(3),
                changed: false
            },
            AlignedRow {
                left: Some(2),
                right: Some(4),
                changed: false
            },
            // still facing, three rows after an expansion of +2
            AlignedRow {
                left: Some(3),
                right: Some(5),
                changed: true
            },
            AlignedRow {
                left: Some(4),
                right: Some(6),
                changed: false
            },
        ]
    );
    // And no line of either copy is painted twice or skipped.
    let l: Vec<usize> = rows.iter().filter_map(|r| r.left).collect();
    let r: Vec<usize> = rows.iter().filter_map(|r| r.right).collect();
    assert_eq!(l, (0..left_lines).collect::<Vec<_>>());
    assert_eq!(r, (0..right_lines).collect::<Vec<_>>());
}

/// Lines git never printed (the gap between two hunks) still have to be
/// painted on both sides, and a deletion voids only the copy that lost it.
#[test]
fn omitted_lines_and_a_deletion_become_rows_on_both_sides() {
    let diff = "\
@@ -1,1 +1,3 @@
 a
+b
+c
@@ -9,2 +11,1 @@
-x
 y
";
    let rows = aligned(&rows_from_unified(diff), 10, 12);
    assert_eq!(
        rows[0],
        AlignedRow {
            left: Some(0),
            right: Some(0),
            changed: false
        }
    );
    assert_eq!(
        rows[1],
        AlignedRow {
            left: None,
            right: Some(1),
            changed: true
        }
    );
    assert_eq!(
        rows[3],
        AlignedRow {
            left: Some(1),
            right: Some(3),
            changed: false
        },
        "the omitted run pairs the unchanged text, it is not a blank in one pane"
    );
    assert_eq!(
        rows[10],
        AlignedRow {
            left: Some(8),
            right: None,
            changed: true
        }
    );
    assert_eq!(
        rows[11],
        AlignedRow {
            left: Some(9),
            right: Some(10),
            changed: false
        }
    );
    let l: Vec<usize> = rows.iter().filter_map(|r| r.left).collect();
    let r: Vec<usize> = rows.iter().filter_map(|r| r.right).collect();
    assert_eq!(l, (0..10).collect::<Vec<_>>());
    assert_eq!(r, (0..12).collect::<Vec<_>>());
}

/// A file the other copy does not have at all — new, deleted, untracked: one
/// side is a void for every row, which is the honest picture of it.
#[test]
fn a_one_sided_file_is_all_void_on_the_side_that_has_no_lines() {
    let new = aligned(&rows_of_one_sided(3, true), 0, 3);
    assert_eq!(
        new,
        vec![
            AlignedRow {
                left: None,
                right: Some(0),
                changed: true
            },
            AlignedRow {
                left: None,
                right: Some(1),
                changed: true
            },
            AlignedRow {
                left: None,
                right: Some(2),
                changed: true
            },
        ]
    );
    let gone = aligned(&rows_of_one_sided(2, false), 2, 0);
    assert!(gone.iter().all(|r| r.right.is_none() && r.left.is_some()));
}

/// Clicks arrive in the order the reader pressed them, not in the order of
/// the lines; the revealed set has to come out sorted and joined anyway,
/// because `bands` merges on that assumption.
#[test]
fn revealed_ranges_stay_sorted_and_joined_whatever_the_click_order() {
    let mut open: Vec<(usize, usize)> = Vec::new();
    open_range(&mut open, (100, 110));
    open_range(&mut open, (40, 50));
    open_range(&mut open, (50, 60));
    open_range(&mut open, (7, 7));
    assert_eq!(open, vec![(40, 60), (100, 110)], "{open:?}");
}

fn grid(rows: &[(Option<usize>, Option<usize>, bool)]) -> Vec<AlignedRow> {
    rows.iter()
        .map(|(l, r, c)| AlignedRow {
            left: *l,
            right: *r,
            changed: *c,
        })
        .collect()
}

/// The point of the whole fold model: a long unchanged run must NOT be
/// painted, and the five lines either side of the change must be.
#[test]
fn a_long_file_opens_as_a_hunk_not_as_a_file() {
    // 100 unchanged rows, a change at row 50, 100 more unchanged rows.
    let rows: Vec<AlignedRow> = (0..201)
        .map(|i| AlignedRow {
            left: Some(i),
            right: Some(i),
            changed: i == 50,
        })
        .collect();
    assert_eq!(changed_blocks(&rows), vec![Block { start: 50, end: 51 }]);
    assert_eq!(
        bands(&rows, &[]),
        vec![
            Band::Fold { start: 0, end: 45 },
            Band::Rows { start: 45, end: 56 },
            Band::Fold {
                start: 56,
                end: 201
            },
        ]
    );
}

/// Two changes far apart stay two hunks; two changes within twice the context
/// of each other are one hunk, because a fold of four lines helps nobody.
#[test]
fn nearby_changes_share_one_band_and_distant_ones_do_not() {
    let mark = |jumps: &[usize]| -> Vec<AlignedRow> {
        (0..60)
            .map(|i| AlignedRow {
                left: Some(i),
                right: Some(i),
                changed: jumps.contains(&i),
            })
            .collect()
    };
    let near = bands(&mark(&[10, 16]), &[]);
    assert_eq!(
        near,
        vec![
            Band::Fold { start: 0, end: 5 },
            Band::Rows { start: 5, end: 22 },
            Band::Fold { start: 22, end: 60 },
        ],
        "one band for both changes: {near:?}"
    );
    let far = bands(&mark(&[10, 40]), &[]);
    assert_eq!(
        far,
        vec![
            Band::Fold { start: 0, end: 5 },
            Band::Rows { start: 5, end: 16 },
            Band::Fold { start: 16, end: 35 },
            Band::Rows { start: 35, end: 46 },
            Band::Fold { start: 46, end: 60 },
        ]
    );
}

/// What the load-more buttons ask for, and what the band model then does with
/// it: the hunk grows, the fold shrinks, nothing is painted twice.
#[test]
fn loading_more_lines_grows_the_hunk_and_shrinks_the_fold() {
    let rows: Vec<AlignedRow> = (0..201)
        .map(|i| AlignedRow {
            left: Some(i),
            right: Some(i),
            changed: i == 50,
        })
        .collect();
    // The hunk git's patch implies, before anyone clicks: 45..56.
    assert_eq!(bands(&rows, &[])[1], Band::Rows { start: 45, end: 56 });
    let below = (56usize, 201);
    assert_eq!(reveal_top(below), (56, 66));
    assert_eq!(reveal_bottom(below), (191, 201));
    // Two clicks at the fold's top edge — the second one on the fold the
    // first click left behind — and one at the bottom of the fold above.
    let opened = vec![
        reveal_top(below),
        reveal_top((66, 201)),
        reveal_bottom((0, 45)),
    ];
    let after = bands(&rows, &opened);
    assert_eq!(
        after,
        vec![
            Band::Fold { start: 0, end: 35 },
            // 10 lines loaded above, the hunk's own 11, 20 loaded below.
            Band::Rows { start: 35, end: 76 },
            Band::Fold {
                start: 76,
                end: 201
            },
        ],
        "{after:?}"
    );
}

/// A file whose diff holds no change at all (a mode-only entry, or both
/// copies identical) shows one fold and no rows — the panel says "nothing
/// changed" instead of painting 3 000 lines nobody asked for.
#[test]
fn a_file_with_nothing_changed_folds_entirely() {
    let rows: Vec<AlignedRow> = (0..30)
        .map(|i| AlignedRow {
            left: Some(i),
            right: Some(i),
            changed: false,
        })
        .collect();
    assert_eq!(bands(&rows, &[]), vec![Band::Fold { start: 0, end: 30 }]);
    assert!(
        bands(&grid(&[]), &[]).is_empty(),
        "an empty file paints nothing"
    );
    // A change touching the very first line has no fold above it.
    let top: Vec<AlignedRow> = (0..30)
        .map(|i| AlignedRow {
            left: Some(i),
            right: Some(i),
            changed: i < 2,
        })
        .collect();
    assert_eq!(
        bands(&top, &[]),
        vec![
            Band::Rows { start: 0, end: 7 },
            Band::Fold { start: 7, end: 30 }
        ]
    );
}
