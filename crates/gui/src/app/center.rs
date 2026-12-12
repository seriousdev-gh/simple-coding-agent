// What the center of the window paints for a document tab: one file, or the two
// copies of a file facing each other.
//
// Both shapes share the tab strip's state (which tab, which comparison) and both
// ask for their content with the same command, so their loading and refusal
// sentences sit here together.

use super::*;

impl App {
    pub(super) fn file_tab_view(ui: &mut Ui, a: &mut Active, ix: usize) {
        let CenterTab::File(f) = &a.tabs[ix] else {
            return;
        };
        ui.label(RichText::new(&f.path).weak().small());
        if f.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("loading…").weak().italics());
            });
            return;
        }
        if let Some(status) = &f.status {
            ui.label(RichText::new(status.clone()).weak().italics());
            return;
        }
        let rows = f.lines.len();
        let line_height = 20.0;
        ScrollArea::both()
            .id_salt(("filetab", f.path.clone()))
            .auto_shrink([false, false])
            .show_rows(ui, line_height, rows, |ui, range| {
                let font = FontId::monospace(13.5);
                let start = range.start;
                for (n, line) in f.lines[range].iter().enumerate() {
                    let mut job = LayoutJob::default();
                    let num = format!("{:>5}  ", start + n + 1);
                    job.append(
                        &num,
                        0.0,
                        egui::TextFormat {
                            font_id: font.clone(),
                            color: Color32::from_gray(100),
                            ..Default::default()
                        },
                    );
                    for span in line {
                        job.append(
                            &span.text,
                            0.0,
                            egui::TextFormat {
                                font_id: font.clone(),
                                color: span.color,
                                ..Default::default()
                            },
                        );
                    }
                    ui.add(egui::Label::new(job).selectable(true));
                }
            });
    }

    /// One file, two panes: the base copy on the left, the new copy on the right.
    /// Each half is a viewer in its own right — its own line numbers, its own
    /// scrollbars — and each gets exactly half the width, so both copies are on
    /// screen together.
    ///
    /// Only the hunks are painted: each change brings [`HUNK_CONTEXT`] lines of
    /// its own, and everything else is one fold strip that opens from either edge
    /// on request. A 4 000-line file with a two-line change shows ten lines, not
    /// four thousand.
    ///
    /// A line wider than its half is NOT wrapped: a wrapped line is a different
    /// shape than the line opposite it, and comparing the two is the entire
    /// point. It is clipped and reached with THAT half's horizontal scrollbar, so
    /// reading the left copy's tail leaves the right copy where it was. Vertical
    /// scroll IS shared — a diff is read across, and two copies drifting apart
    /// vertically stop being a comparison — with the half under the pointer
    /// leading, so either half's scrollbar works.
    ///
    /// Syntax highlighting is syntect's, per copy; on top of it a changed line
    /// gets a tinted band and a `-` / `+` in its gutter, red left, green right.
    pub(super) fn changes_view(ui: &mut Ui, a: &mut Active, ix: usize) {
        let CenterTab::Changes(r) = &mut a.tabs[ix] else {
            return;
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} · {}", r.path, r.cmp.label()))
                    .weak()
                    .small(),
            );
            if let Some(note) = &r.note {
                ui.label(RichText::new(note.clone()).weak().italics().small());
            }
        });
        if r.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("reading both copies…").weak().italics());
            });
            return;
        }
        // …and nothing to paint. Both halves empty means no copy reached the tab
        // at all — a file over the cap, or binary content whose diff still
        // produced rows — and painting the grid anyway leaves line numbers and
        // change marks facing an empty page. The header note already names the
        // reason whenever the worker knows it; this line is only for the case
        // where nobody does.
        if !r.has_text() {
            if r.note.is_none() {
                ui.label(
                    RichText::new(format!(
                        "nothing to show — neither copy came back (a file over {} is not \
                         painted, and binary content never is)",
                        changes_max_label()
                    ))
                    .weak()
                    .italics(),
                );
            }
            return;
        }
        if r.rows.is_empty() {
            ui.label(
                RichText::new(
                    "nothing to show — the diff came back empty, and no side had lines of its own",
                )
                .weak()
                .italics(),
            );
            return;
        }
        // What to paint, decided ONCE for both halves: the item list IS the
        // alignment. Rows and fold strips share one sequence, so row k sits at the
        // same height in each half and a fold opens identically in both.
        let items = changes_items(&r.rows, &r.open);
        let path = r.path.clone();
        let (left, right, rows) = (&r.left, &r.right, &r.rows);
        // A reveal is COLLECTED, not applied on the spot: both halves have to
        // paint from the same item list this frame, and the one under the pointer
        // would otherwise be one click ahead of its sibling for a frame.
        let mut reveal: Vec<(usize, usize)> = Vec::new();
        // One builder for both halves: they differ only in which side they are and
        // whose vertical offset they follow, and building both from one place is
        // what keeps that the ONLY difference between them.
        let pane = |side: PaneSide, follow_y: Option<f32>| Pane {
            side,
            path: &path,
            items: &items,
            rows,
            lines: if side == PaneSide::Right { right } else { left },
            follow_y,
        };
        ui.columns(2, |cols| {
            // Where the halves meet. Their rects exist only here, and the line is
            // painted before either half is built.
            let (lrect, rrect) = (cols[0].max_rect(), cols[1].max_rect());
            let stroke = cols[0].style().noninteractive().bg_stroke;
            let x = (lrect.max.x + rrect.min.x) * 0.5;
            cols[0].painter().vline(x, lrect.y_range(), stroke);
            // Both halves paint the SAME sequence, so one shared vertical offset is
            // the alignment — including the voids, which is what lets a change at
            // the bottom of the file still face its counterpart after an expansion
            // at the top. Whichever half the pointer is over owns that offset this
            // frame; the follower has to be TOLD it while it is being built, so the
            // order is settled before either half exists.
            let lead_right = cols[1].rect_contains_pointer(cols[1].max_rect());
            if lead_right {
                let y = paint_pane(&mut cols[1], pane(PaneSide::Right, None), &mut reveal);
                paint_pane(&mut cols[0], pane(PaneSide::Left, Some(y)), &mut reveal);
            } else {
                let y = paint_pane(&mut cols[0], pane(PaneSide::Left, None), &mut reveal);
                paint_pane(&mut cols[1], pane(PaneSide::Right, Some(y)), &mut reveal);
            }
        });
        for (start, end) in reveal {
            harness_core::diff::open_range(&mut r.open, (start, end));
        }
    }
}
